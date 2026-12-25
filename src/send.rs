use anyhow::{anyhow, Context, Result};
use lettre::{
    address::Envelope,
    message::{
        header::{ContentTransferEncoding, ContentType},
        Attachment, Body, Mailbox, MultiPart, SinglePart,
    },
    transport::smtp::authentication::Credentials,
    AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
};
use log::{debug, error, info, warn};
use pulldown_cmark::{html, Event, Options, Parser as MdParser};
use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::{EmailSettings, SmtpConfig};
use crate::types::{EmailDraft, EmailStatus};

#[cfg(test)]
mod deadline_tests;
pub mod draft_change;
pub mod graph_submit;

/// The SMTP server the daemon suites use too (PERSO-199, PERSO-210).
#[cfg(test)]
#[path = "../tests/support/fake_smtp.rs"]
pub(crate) mod fake_smtp;
#[cfg(test)]
mod wire_tests;
mod words;

// The RFC 5322 address-string half of this module, which needs no transport and
// which `draft` reads without wanting one, lives in `mp-core` since #0126
// (P5-U10b). Re-exported so `crate::send::split_addresses` and the two
// formatters resolve here as they always did.
pub use mp_core::addresses::{format_recipient, normalize_address_for_smtp, split_addresses};

// ---------------------------------------------------------------------------
// Per-recipient sending types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RecipientRole {
    To,
    Cc,
    Bcc,
}

impl std::fmt::Display for RecipientRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RecipientRole::To => write!(f, "To"),
            RecipientRole::Cc => write!(f, "Cc"),
            RecipientRole::Bcc => write!(f, "Bcc"),
        }
    }
}

/// What the transport said about one recipient (#0063).
///
/// SMTP is one conversation per recipient here, so this is a verdict about
/// that recipient and not about the message: the four values are what the
/// outbox needs to decide whether that recipient may be attempted again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecipientVerdict {
    /// 250. The recipient has the message and is never attempted again.
    Delivered,
    /// A 5xx, or an address no envelope can be built from. Refused for good.
    Rejected,
    /// A 4xx, no credentials: nothing was accepted and the next pass may well
    /// succeed.
    Retryable,
    /// No verdict came back, so the recipient may or may not hold the message.
    Unknown,
    /// The connection was never set up (the lookup, the connect or the TLS
    /// handshake failed), so nothing was sent. Nothing reached the server,
    /// so a re-send cannot deliver twice: beside no
    /// [`RecipientVerdict::Unknown`] the outbox keeps the row queued and the
    /// drains send it again on their own, for a day after it was queued,
    /// then park it ([`crate::outbox::UNREACHED_RETRY_SECS`], PERSO-330).
    Unreached,
}

#[derive(Debug)]
pub struct RecipientResult {
    pub address: String,
    pub role: RecipientRole,
    pub success: bool,
    pub error: Option<String>,
    /// What the transport said about this recipient, which is what the outbox
    /// records durably; see [`SendResult::submit_outcome`].
    pub verdict: RecipientVerdict,
}

#[derive(Debug)]
pub struct SendResult {
    pub results: Vec<RecipientResult>,
}

impl SendResult {
    pub fn all_succeeded(&self) -> bool {
        self.results.iter().all(|r| r.success)
    }

    pub fn any_succeeded(&self) -> bool {
        self.results.iter().any(|r| r.success)
    }

    pub fn succeeded(&self) -> Vec<&RecipientResult> {
        self.results.iter().filter(|r| r.success).collect()
    }

    pub fn failed(&self) -> Vec<&RecipientResult> {
        self.results.iter().filter(|r| !r.success).collect()
    }

    /// How the durable outbox must read this result (#0037 item 5, #0063).
    ///
    /// One verdict per recipient, because that is what the per-recipient loop
    /// in [`submit`] actually produced: the same bytes go out in separate
    /// envelopes, so "the message was accepted" is not a fact about the
    /// message but about each recipient in turn. The outbox folds the set into
    /// a row state and, more to the point, remembers who took it, so a retry
    /// never delivers twice.
    pub fn submit_outcome(&self) -> crate::outbox::SubmitOutcome {
        let mut verdicts = crate::outbox::RecipientVerdicts::default();
        for r in &self.results {
            let reason = r
                .error
                .clone()
                .unwrap_or_else(|| "unknown error".to_string());
            match r.verdict {
                RecipientVerdict::Delivered => verdicts.delivered.push(r.address.clone()),
                RecipientVerdict::Rejected => verdicts.rejected.push((r.address.clone(), reason)),
                RecipientVerdict::Retryable => verdicts.retryable.push((r.address.clone(), reason)),
                RecipientVerdict::Unknown => verdicts.ambiguous.push((r.address.clone(), reason)),
                RecipientVerdict::Unreached => verdicts.unsent.push((r.address.clone(), reason)),
            }
        }
        crate::outbox::SubmitOutcome::PerRecipient(verdicts)
    }
}

/// What one recipient's SMTP failure means for that recipient (#0063).
///
/// The question is never "did it work" but "may this recipient be attempted
/// again", and SMTP answers it in three ways:
///
/// - a 5xx is the server refusing in words, and it will refuse again: the
///   recipient is rejected for good and the user has to be told;
/// - a 4xx, a client-side error (no credentials, no usable mechanism) or a TLS
///   failure all happen before any bytes could be accepted, and all of them
///   can be gone by the next attempt: retryable;
/// - anything else is a timeout or a connection that died somewhere in the
///   conversation, where the 250 may simply have been lost on the way back:
///   unknown, and never attempted again automatically.
///
/// A `554` reads as a refusal for good wherever it comes, the greeting
/// included: lettre does not say which step a reply answered, a `554` after
/// the message is the server refusing it, and a `554` greeting refuses the
/// session for good from where the client stands. The reason carries the
/// server's own words, which name the cause.
fn smtp_failure_verdict(err: &lettre::transport::smtp::Error) -> RecipientVerdict {
    if err.is_timeout() {
        return RecipientVerdict::Unknown;
    }
    if err.is_permanent() {
        return RecipientVerdict::Rejected;
    }
    if err.is_transient() || err.is_client() || err.is_tls() {
        return RecipientVerdict::Retryable;
    }
    RecipientVerdict::Unknown
}

pub fn markdown_to_html(
    markdown: &str,
    config: &EmailSettings,
    signature: Option<&str>,
    quoted_html: Option<&str>,
) -> String {
    // The signature is Markdown (#0099, resolved by
    // `config::resolve_signature_markdown`). Draft sends pass `None` because the
    // signature was already spliced into the draft body at reply/forward/compose
    // time; only the send-time paths that have no editable draft (invites,
    // direct sends) pass `Some`. Append it to the body Markdown before rendering
    // so it goes through the same converter as the body and inherits the body
    // font, instead of being injected as pre-styled HTML (which rendered the
    // signature at a different size, and double-injected it on replies).
    // Drop the signature sentinel comment lines (#0106) before rendering. They
    // wrap the spliced block in the draft body so a re-splice can find it;
    // CommonMark would otherwise pass them through as raw HTML comments into the
    // sent message. Stripping the lines keeps the signature content and its
    // surrounding blank lines intact.
    //
    // Rewrite the quote boundary to the one `QUOTE_MARKER` form (PERSO-114),
    // so a legacy `{{SIGNATURE}}` draft splits on the same token as a new one.
    // On its own line the marker is an HTML comment block, which CommonMark
    // passes through verbatim and which interrupts the paragraph above it, so
    // the split below lands between two closed blocks.
    let sanitized =
        crate::draft::normalize_quote_markers(&crate::draft::strip_signature_sentinels(markdown));
    let markdown = sanitized.as_str();

    let owned_body;
    let markdown = match signature {
        Some(sig) if !sig.trim().is_empty() => {
            owned_body = format!("{}\n\n{}", markdown.trim_end(), sig.trim());
            owned_body.as_str()
        }
        _ => markdown,
    };

    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);

    // Below the quote marker the draft holds the quoted original: its plain
    // text and the attribution or forward header built from its headers, all
    // text that was never meant as markup. Raw HTML there is tag-shaped text
    // (a subject `Q&A <draft>`, a display name `"Ops <team>"`) that clients
    // would drop as unknown tags, so it renders escaped (PERSO-169). The
    // `<addr@x>` form is an autolink, not raw HTML, and keeps its link; the
    // marker itself stays raw so the split below finds it.
    //
    // A newline typed in the body is a line break, as in a GitHub comment
    // (PERSO-391): CommonMark would render a soft break as a space and run
    // the lines together, which an editor trimming the two trailing spaces of
    // a hard break on save did to every signature. A code block holds its
    // newlines as text and is left alone; the plain part keeps the Markdown
    // as written.
    let mut in_quote = false;
    let parser = MdParser::new_ext(markdown, options).map(|event| match event {
        Event::SoftBreak => Event::HardBreak,
        Event::Html(raw) if raw.contains(crate::draft::QUOTE_MARKER) => {
            in_quote = true;
            Event::Html(raw)
        }
        Event::Html(raw) if in_quote => Event::Text(raw),
        other => other,
    });
    let mut html_output = String::new();
    html::push_html(&mut html_output, parser);

    // The inline style copy lands in a double-quoted `style="..."` attribute, so
    // any literal double quote in the font stack (e.g. `"Times New Roman", serif`)
    // would prematurely close the attribute. Escape it to `&quot;` for that
    // context; the <style> block is not an attribute and takes the value raw.
    let font_family_attr = config.font_family.replace('"', "&quot;");

    // The quote marker (reply/forward drafts, `draft::QUOTE_MARKER`) is the
    // boundary where the quoted section begins; it carries no signature.
    // Split there and wrap the quoted content in a styled <div> so email clients
    // (Apple Mail, Gmail) do not collapse the reply and signature behind "see
    // more". Replace <blockquote> with styled <div> in the quoted section for
    // the same reason. Regular drafts have no marker and render as-is.
    //
    // Each Markdown-derived fragment is then run through `inline_element_styles`
    // (#0118), which stamps the <style> block's declarations onto the individual
    // elements. The split happens first so the marker still matches the raw
    // comment pulldown-cmark emits, and so the quoted original HTML of a reply
    // passes through with its own styling untouched.
    let marker = crate::draft::QUOTE_MARKER;
    let body = if html_output.contains(marker) {
        let parts: Vec<&str> = html_output.splitn(2, marker).collect();
        let reply_part = inline_element_styles(parts[0], &font_family_attr, &config.font_size);

        if let Some(original_html) = quoted_html {
            // Use original HTML instead of Markdown-converted blockquotes
            format!(
                "{}\n<div style=\"padding-top:1em\">\n{}\n</div>",
                reply_part.trim_end(),
                original_html,
            )
        } else {
            // Fallback: convert Markdown blockquotes to styled divs. The
            // replacement runs before the stamping, or the rewritten
            // `<blockquote style="...">` would no longer match it.
            // A second marker line (a hand-edited draft) must not ride along
            // as a raw comment into the sent HTML.
            let quoted_part = if parts.len() > 1 { parts[1] } else { "" };
            let quoted_styled = quoted_part
                .replace(marker, "")
                .replace(
                    "<blockquote>",
                    "<div style=\"margin:0;padding:0 0 0 1em;border-left:2px solid #ccc\">",
                )
                .replace("</blockquote>", "</div>");
            let quoted_styled =
                inline_element_styles(&quoted_styled, &font_family_attr, &config.font_size);
            format!(
                "{}\n<div style=\"padding-top:1em\">\n{}\n</div>",
                reply_part.trim_end(),
                quoted_styled.trim_start()
            )
        }
    } else {
        inline_element_styles(&html_output, &font_family_attr, &config.font_size)
    };

    // Wrap in basic HTML structure with styling from config. The font is set in
    // three places: the head <style>, an inline style on the content wrapper,
    // and an inline style on every element inside it. Gmail and Outlook strip
    // <style> blocks, and Apple Mail drops the wrapper's inherited font for part
    // of the content (#0118), so only the per-element copy is load-bearing
    // everywhere. The other two stay for the clients that honour them and for
    // anything the stamping does not reach.
    format!(
        r#"<!DOCTYPE html>
<html>
<head>
<meta charset="UTF-8">
<style>
body {{ font-family: {font_family}; font-size: {font_size}; line-height: 1.6; color: #000; }}
a {{ color: #0066cc; }}
p {{ margin: 0 0 1em 0; }}
blockquote {{ margin: 0.5em 0; padding: 0 0 0 1em; border-left: 2px solid #ccc; }}
</style>
</head>
<body>
<div style="font-family: {font_family_attr}; font-size: {font_size}; line-height: 1.6; color: #000;">
{body}
</div>
</body>
</html>"#,
        font_family = config.font_family,
        font_family_attr = font_family_attr,
        font_size = config.font_size,
        body = body,
    )
}

/// Stamp the `<head><style>` declarations onto each element as an inline
/// `style` attribute (#0118).
///
/// A message used to carry its font once, on a wrapper `<div>`, and let it
/// inherit. Apple Mail's reading pane breaks that: in a message whose body mixed
/// paragraphs and a bullet list it kept the wrapper's `font-size` for the `<ul>`
/// and fell back to its own default for every `<p>`, and applied the wrapper's
/// `line-height` nowhere. The list came out a quarter larger than the prose
/// around it. Outlook rendered the same bytes uniformly, and so did WebKit given
/// the message on its own, in quirks mode, or under Mail's own
/// `MUIWebDocument.css` -- the mangling is not reproducible outside Mail, so the
/// fix is to stop depending on inheritance rather than to find the rule that
/// breaks it.
///
/// Applied only to the Markdown-derived fragments. The quoted original HTML of a
/// reply or forward carries the sender's own styling and is passed through
/// untouched.
///
/// Tag scanning is naive: a `>` inside an attribute value ends the tag early.
/// pulldown-cmark escapes its own output, so this only misfires on raw HTML
/// written by hand in a draft body, where the surrounding `<blockquote>` string
/// replacement is already just as naive.
fn inline_element_styles(html: &str, font_family_attr: &str, font_size: &str) -> String {
    let mut out = String::with_capacity(html.len() + html.len() / 4);
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        out.push_str(&rest[..lt]);
        let after_lt = &rest[lt..];
        let Some(gt) = after_lt.find('>') else {
            out.push_str(after_lt);
            return out;
        };
        out.push_str(&rewrite_start_tag(
            &after_lt[..=gt],
            font_family_attr,
            font_size,
        ));
        rest = &after_lt[gt + 1..];
    }
    out.push_str(rest);
    out
}

/// Rewrite one `<...>` tag, adding or extending its `style` attribute. Returns
/// the tag unchanged when it is a close tag, a comment, a doctype, or an element
/// the style block says nothing about.
fn rewrite_start_tag<'a>(tag: &'a str, font_family_attr: &str, font_size: &str) -> Cow<'a, str> {
    let inner = &tag[1..tag.len() - 1];
    if inner.starts_with('/') || inner.starts_with('!') || inner.starts_with('?') {
        return Cow::Borrowed(tag);
    }
    let name_end = inner
        .find(|c: char| c.is_whitespace() || c == '/')
        .unwrap_or(inner.len());
    let name = inner[..name_end].to_ascii_lowercase();
    let Some(decls) = element_declarations(&name, font_family_attr, font_size) else {
        return Cow::Borrowed(tag);
    };
    let attrs = &inner[name_end..];

    // pulldown-cmark emits `style="text-align: right"` on aligned table cells.
    // Prepend into the existing attribute so those declarations stay and, coming
    // later in the block, still win.
    if let Some(value_start) = find_style_value_start(attrs) {
        let mut merged = String::with_capacity(tag.len() + decls.len() + 2);
        merged.push('<');
        merged.push_str(&inner[..name_end + value_start]);
        merged.push_str(&decls);
        merged.push(' ');
        merged.push_str(&inner[name_end + value_start..]);
        merged.push('>');
        return Cow::Owned(merged);
    }
    Cow::Owned(format!(
        "<{name} style=\"{decls}\"{attrs}>",
        name = &inner[..name_end],
        decls = decls,
        attrs = attrs,
    ))
}

/// Byte offset just past the opening quote of a `style="` attribute, if the tag
/// has one. The attribute must start at a tag boundary so `data-style="..."`
/// does not match.
fn find_style_value_start(attrs: &str) -> Option<usize> {
    let lower = attrs.to_ascii_lowercase();
    let mut from = 0;
    while let Some(rel) = lower[from..].find("style=\"") {
        let at = from + rel;
        let preceded_by_boundary = attrs[..at]
            .chars()
            .next_back()
            .is_none_or(|c| c.is_whitespace());
        if preceded_by_boundary {
            return Some(at + "style=\"".len());
        }
        from = at + "style=\"".len();
    }
    None
}

/// The declarations the `<head><style>` block applies to one element, as they
/// belong in a `style` attribute. `None` means the block says nothing about it.
fn element_declarations(name: &str, font_family_attr: &str, font_size: &str) -> Option<String> {
    let font = format!(
        "font-family: {font_family_attr}; font-size: {font_size}; line-height: 1.6; color: #000;"
    );
    match name {
        "p" => Some(format!("{font} margin: 0 0 1em 0;")),
        // No `white-space: pre-wrap`: it kept a quote's line structure before
        // every newline became a `<br />` (PERSO-391), and beside one it
        // renders the newline after the `<br />` as a second break.
        "blockquote" => Some(format!(
            "{font} margin: 0.5em 0; padding: 0 0 0 1em; border-left: 2px solid #ccc;"
        )),
        "ul" | "ol" | "li" | "dl" | "dt" | "dd" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
        | "table" | "thead" | "tbody" | "tr" | "th" | "td" => Some(font),
        // Keep the monospace family the client picked; only carry the metrics.
        "pre" | "code" => Some(format!("font-size: {font_size}; line-height: 1.6;")),
        "a" => Some("color: #0066cc;".to_string()),
        _ => None,
    }
}

/// The plain-text body of a draft: the Markdown with the signature sentinel
/// comments (#0106) and the quote marker, new or legacy (#0102, PERSO-114),
/// removed, so a recipient reading the `text/plain` alternative sees neither.
/// The blank lines that padded the marker collapse to one paragraph break.
fn plain_text_body(body_markdown: &str) -> String {
    crate::draft::strip_quote_markers(&crate::draft::strip_signature_sentinels(body_markdown))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EmailSettings;
    use insta::assert_snapshot;

    fn default_settings() -> EmailSettings {
        EmailSettings::default()
    }

    /// A send that resolves its attachments on a blocking thread expands `~`
    /// to the test process's sandbox home, never to the real one (PERSO-410).
    #[tokio::test]
    async fn a_blocking_thread_expands_a_tilde_attachment_into_the_sandbox() {
        let (resolved, home) = tokio::task::spawn_blocking(|| {
            let anchor = Path::new("/data/drafts");
            (
                resolve_attachment_paths(&["~/report.pdf".to_string()], anchor),
                crate::config::test_env::sandbox_home().expect("a sandbox"),
            )
        })
        .await
        .expect("the blocking task");
        assert_eq!(resolved.expect("resolved"), vec![home.join("report.pdf")]);
    }

    #[test]
    fn test_markdown_to_html_basic_paragraph() {
        let html = markdown_to_html(
            "Hello **world**!\n\nSecond paragraph.",
            &default_settings(),
            None,
            None,
        );
        assert_snapshot!(html);
    }

    /// `mp draft forward --as-attachment` attaches the source as `<name>.eml`, and
    /// the extension is what labels the part `message/rfc822` (PERSO-174).
    #[test]
    fn an_eml_attachment_is_sent_as_message_rfc822() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("2026-10-21_Re DEAL.eml");
        fs::write(&path, b"Subject: x\r\n\r\nbody\r\n").unwrap();
        let (name, _bytes, content_type) = read_attachment(&path).unwrap();
        assert_eq!(name, "2026-10-21_Re DEAL.eml");
        assert_eq!(content_type, "message/rfc822");
    }

    /// A `message/rfc822` part's headers and body as they go on the wire.
    fn rfc822_part(bytes: &[u8]) -> String {
        let part = attachment_part("m.eml".to_string(), bytes.to_vec(), "message/rfc822");
        String::from_utf8(part.formatted()).unwrap()
    }

    /// RFC 2046 §5.2.1: a `message/rfc822` part is `7bit`, `8bit` or `binary`,
    /// never quoted-printable or base64, even with long 8-bit lines lettre
    /// would have re-encoded, and its bytes go unchanged (PERSO-174).
    #[test]
    fn an_eml_with_long_8bit_lines_goes_8bit_byte_for_byte() {
        let long = format!("Grüße, {}", "ä".repeat(300));
        let raw = format!(
            "Subject: Bericht\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{long}\r\n"
        );
        let wire = rfc822_part(raw.as_bytes());
        assert!(wire.contains("Content-Type: message/rfc822"), "{wire}");
        assert!(wire.contains("Content-Transfer-Encoding: 8bit"), "{wire}");
        assert!(
            wire.contains(&raw),
            "the message is carried unchanged: {wire}"
        );
    }

    #[test]
    fn an_ascii_eml_goes_7bit_and_bare_line_feeds_become_crlf() {
        let wire = rfc822_part(b"Subject: x\n\nbody\n");
        assert!(wire.contains("Content-Type: message/rfc822"), "{wire}");
        assert!(wire.contains("Content-Transfer-Encoding: 7bit"), "{wire}");
        assert!(wire.contains("Subject: x\r\n\r\nbody\r\n"), "{wire}");
    }

    /// A line over 998 octets fits neither `7bit` nor `8bit`: the part goes
    /// as `application/octet-stream` under its `.eml` name, encoded.
    #[test]
    fn an_eml_with_a_line_over_998_octets_goes_as_an_octet_stream() {
        let raw = format!("Subject: x\r\n\r\n{}\r\n", "a".repeat(MAX_LINE_OCTETS + 1));
        let wire = rfc822_part(raw.as_bytes());
        assert!(
            wire.contains("Content-Type: application/octet-stream"),
            "{wire}"
        );
        assert!(!wire.contains("message/rfc822"), "{wire}");
        assert!(wire.contains("filename=\"m.eml\""), "{wire}");
        assert!(
            wire.contains("Content-Transfer-Encoding: base64")
                || wire.contains("Content-Transfer-Encoding: quoted-printable"),
            "{wire}"
        );
        let exact = format!("Subject: x\r\n\r\n{}\r\n", "a".repeat(MAX_LINE_OCTETS));
        assert!(rfc822_part(exact.as_bytes()).contains("Content-Transfer-Encoding: 7bit"));
    }

    #[test]
    fn an_eml_with_a_nul_or_a_bare_cr_goes_as_an_octet_stream() {
        for raw in [
            &b"Subject: x\r\n\r\na\0b\r\n"[..],
            b"Subject: x\r\n\r\na\rb\r\n",
        ] {
            let wire = rfc822_part(raw);
            assert!(
                wire.contains("Content-Type: application/octet-stream"),
                "{wire}"
            );
        }
    }

    /// A sent message carrying `eml` as a `message/rfc822` attachment, built
    /// the way [`build_draft_message`] builds one.
    fn message_with_eml(eml: &[u8]) -> Vec<u8> {
        let mixed = MultiPart::mixed()
            .singlepart(SinglePart::plain("see attached".to_string()))
            .singlepart(attachment_part(
                "Bericht.eml".to_string(),
                eml.to_vec(),
                "message/rfc822",
            ));
        Message::builder()
            .from("me@example.com".parse().unwrap())
            .to("a@example.com".parse().unwrap())
            .subject("Fwd: Bericht")
            .message_id(None)
            .multipart(mixed)
            .unwrap()
            .formatted()
    }

    const UMLAUT_EML: &[u8] =
        "Subject: Bericht\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nGrüße\r\n".as_bytes();

    /// The bytes a server without 8BITMIME gets: the `.eml` as base64
    /// `application/octet-stream` under its name, decoding to the same
    /// message, and the rest of the message untouched (PERSO-174).
    #[test]
    fn the_seven_bit_fallback_carries_the_eml_as_a_base64_octet_stream() {
        let raw = message_with_eml(UMLAUT_EML);
        assert!(!raw.is_ascii());
        let fallback = seven_bit_fallback(&raw).expect("an 8bit message/rfc822 part");
        assert!(
            fallback.is_ascii(),
            "{}",
            String::from_utf8_lossy(&fallback)
        );
        let parsed = mailparse::parse_mail(&fallback).unwrap();
        assert_eq!(message_id_of(&fallback), message_id_of(&raw));
        assert_eq!(parsed.subparts.len(), 2);
        assert_eq!(
            parsed.subparts[0].get_body().unwrap().trim(),
            "see attached"
        );
        let eml = &parsed.subparts[1];
        assert_eq!(eml.ctype.mimetype, "application/octet-stream");
        assert_eq!(
            eml.get_content_disposition()
                .params
                .get("filename")
                .map(String::as_str),
            Some("Bericht.eml")
        );
        assert_eq!(eml.get_body_raw().unwrap(), UMLAUT_EML);
    }

    #[test]
    fn an_ascii_message_has_no_seven_bit_fallback() {
        assert!(seven_bit_fallback(&message_with_eml(b"Subject: x\r\n\r\nbody\r\n")).is_none());
    }

    /// What a fake SMTP server saw: every command line, and every message
    /// body it took after DATA.
    #[derive(Default)]
    struct SmtpLog {
        commands: Vec<String>,
        messages: Vec<Vec<u8>>,
    }

    /// A plain-TCP SMTP server on localhost that offers `8BITMIME` in its
    /// EHLO only when told to, accepts every sender and recipient, and logs.
    async fn fake_smtp(eight_bit_mime: bool) -> (u16, std::sync::Arc<std::sync::Mutex<SmtpLog>>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log = std::sync::Arc::new(std::sync::Mutex::new(SmtpLog::default()));
        let shared = log.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let log = shared.clone();
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut lines = BufReader::new(read);
                    write.write_all(b"220 fake ESMTP\r\n").await.unwrap();
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if lines.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let command = line.trim_end().to_string();
                        log.lock().unwrap().commands.push(command.clone());
                        let verb = command.split(' ').next().unwrap_or("").to_ascii_uppercase();
                        let reply: &[u8] = match verb.as_str() {
                            "EHLO" if eight_bit_mime => b"250-fake\r\n250 8BITMIME\r\n",
                            "EHLO" | "HELO" => b"250 fake\r\n",
                            "DATA" => {
                                write.write_all(b"354 go ahead\r\n").await.unwrap();
                                let mut message = Vec::new();
                                loop {
                                    let mut data = Vec::new();
                                    lines.read_until(b'\n', &mut data).await.unwrap();
                                    if data == b".\r\n" || data.is_empty() {
                                        break;
                                    }
                                    message.extend_from_slice(&data);
                                }
                                log.lock().unwrap().messages.push(message);
                                b"250 queued\r\n"
                            }
                            "QUIT" => {
                                let _ = write.write_all(b"221 bye\r\n").await;
                                return;
                            }
                            _ => b"250 OK\r\n",
                        };
                        write.write_all(reply).await.unwrap();
                    }
                });
            }
        });
        (port, log)
    }

    fn built_with_eml(eml: &[u8]) -> BuiltMessage {
        let raw = message_with_eml(eml);
        BuiltMessage {
            message_id: message_id_of(&raw),
            raw,
            recipients: vec![
                ("a@example.com".to_string(), RecipientRole::To),
                ("b@example.com".to_string(), RecipientRole::Cc),
            ],
            from: "me@example.com".to_string(),
            draft_key: None,
            draft_hash: None,
            server_copy: None,
        }
    }

    async fn submit_to_fake(eight_bit_mime: bool, built: &BuiltMessage) -> (SendResult, SmtpLog) {
        let (port, log) = fake_smtp(eight_bit_mime).await;
        let mailer = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous("127.0.0.1")
            .port(port)
            .build();
        let from: lettre::Address = built.from.parse().unwrap();
        let watch = LoginWatch::new(None, crate::login_gate::LOGIN_DEADLINE);
        let result = submit_through(
            built,
            &from,
            ("127.0.0.1", port),
            &mailer,
            watch,
            SubmissionBudget::STANDARD,
        )
        .await
        .result;
        drop(mailer);
        let log = std::mem::take(&mut *log.lock().unwrap());
        (result, log)
    }

    /// lettre refuses 8bit bytes to a server without 8BITMIME before
    /// `MAIL FROM`: the send goes again as 7bit, and each recipient still
    /// sees exactly one `MAIL FROM` and one message (PERSO-174).
    #[tokio::test]
    async fn a_server_without_8bitmime_gets_the_eml_as_7bit_exactly_once() {
        let built = built_with_eml(UMLAUT_EML);
        let (result, log) = submit_to_fake(false, &built).await;
        assert!(
            result.results.iter().all(|r| r.success),
            "{:?}",
            result.results
        );
        let mails = log
            .commands
            .iter()
            .filter(|c| c.to_ascii_uppercase().starts_with("MAIL FROM"))
            .count();
        assert_eq!(mails, 2, "one MAIL FROM per recipient: {:?}", log.commands);
        assert_eq!(log.messages.len(), 2);
        for message in &log.messages {
            assert!(message.is_ascii());
            let text = String::from_utf8_lossy(message);
            assert!(text.contains("application/octet-stream"), "{text}");
            assert!(text.contains("Bericht.eml"), "{text}");
            assert_eq!(message_id_of(message), built.message_id);
        }
    }

    #[tokio::test]
    async fn a_server_with_8bitmime_gets_the_eml_8bit_unchanged() {
        let built = built_with_eml(UMLAUT_EML);
        let (result, log) = submit_to_fake(true, &built).await;
        assert!(result.results.iter().all(|r| r.success));
        assert_eq!(log.messages.len(), 2);
        for message in &log.messages {
            // lettre ends DATA with CRLF . CRLF, adding the CRLF the bytes
            // may already end with.
            assert_eq!(&message[..built.raw.len()], &built.raw[..]);
            assert!(message[built.raw.len()..]
                .iter()
                .all(|b| b"\r\n".contains(b)));
        }
        assert!(log
            .commands
            .iter()
            .any(|c| c.to_ascii_uppercase().contains("BODY=8BITMIME")));
    }

    #[test]
    fn test_resolve_attachment_paths_expands_folder() {
        let dir = tempfile::tempdir().unwrap();
        // Files land out of order and include a dotfile that must be skipped.
        fs::write(dir.path().join("b.pdf"), b"b").unwrap();
        fs::write(dir.path().join("a.pdf"), b"a").unwrap();
        fs::write(dir.path().join(".hidden"), b"x").unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();

        let entries = vec![dir.path().to_string_lossy().to_string()];
        let resolved = resolve_attachment_paths(&entries, Path::new("/nowhere")).unwrap();

        let names: Vec<String> = resolved
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
            .collect();
        // Sorted, dotfile and subdirectory dropped.
        assert_eq!(names, vec!["a.pdf".to_string(), "b.pdf".to_string()]);
    }

    #[test]
    fn test_resolve_attachment_paths_passes_files_through() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("one.pdf");
        fs::write(&file, b"one").unwrap();
        // A file entry and a non-existent entry are both returned unchanged;
        // the missing one fails later at read time, not here.
        let entries = vec![
            file.to_string_lossy().to_string(),
            "/no/such/file.pdf".to_string(),
        ];
        let resolved = resolve_attachment_paths(&entries, Path::new("/nowhere")).unwrap();
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0], file);
        assert_eq!(resolved[1], PathBuf::from("/no/such/file.pdf"));
    }

    #[test]
    fn test_resolve_attachment_paths_anchors_relative_entries_to_the_draft_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("report.pdf");
        fs::write(&file, b"%PDF-1.4").unwrap();

        // A relative entry resolves next to the draft, not next to whichever
        // process happens to be running the send: the daemon's cwd is nobody's
        // choice, so the anchor is passed in rather than read from the
        // environment.
        let resolved = resolve_attachment_paths(&["report.pdf".to_string()], dir.path()).unwrap();
        assert_eq!(resolved, vec![file.clone()]);
        assert!(resolved.iter().all(|p| p.is_absolute()));

        // An absolute entry ignores the anchor entirely.
        let absolute =
            resolve_attachment_paths(&[file.display().to_string()], Path::new("/nowhere")).unwrap();
        assert_eq!(absolute, vec![file]);
    }

    /// `mp draft validate` and the send path read one entry through one resolver
    /// (PERSO-215): a quoted entry with a trailing space beside a real file is
    /// found by both, rather than passing validation and failing at send with
    /// "Failed to read attachment".
    #[test]
    fn validate_and_send_agree_on_an_entry_with_a_trailing_space() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("report.pdf"), b"%PDF-1.4").unwrap();
        let path = dir.path().join("draft.md");
        fs::write(
            &path,
            "---\nsubject: x\nstatus: draft\nto: a@example.com\nattachments:\n  - \"report.pdf \"\n---\nbody\n",
        )
        .unwrap();
        let draft = crate::draft::parse_email_draft(&path).unwrap();

        let warnings = crate::draft::validate_draft(&draft).unwrap();
        let validate_finds = !warnings
            .iter()
            .any(|w| w.starts_with("Attachment not found"));
        let entries = draft.frontmatter.attachments.clone().unwrap_or_default();
        assert_eq!(entries, vec!["report.pdf ".to_string()]);
        let resolved = resolve_attachment_paths(&entries, attachment_anchor(&draft)).unwrap();
        let send_finds = !resolved.is_empty() && resolved.iter().all(|p| p.is_file());

        assert_eq!(
            validate_finds, send_finds,
            "validate ({warnings:?}) and send ({resolved:?}) disagree"
        );
        assert!(
            send_finds,
            "the file beside the draft is found: {resolved:?}"
        );
    }

    #[test]
    fn test_attachment_anchor_is_the_drafts_own_directory() {
        let draft_at = |path: &str| EmailDraft {
            path: PathBuf::from(path),
            frontmatter: serde_yaml::from_str("subject: x\nstatus: draft\n").unwrap(),
            body_markdown: String::new(),
        };
        assert_eq!(
            attachment_anchor(&draft_at("/home/user/mail/alpha/drafts/note.md")),
            Path::new("/home/user/mail/alpha/drafts")
        );
        // A bare file name has no parent; `.` keeps the degenerate case where
        // it was rather than inventing a root.
        assert_eq!(attachment_anchor(&draft_at("note.md")), Path::new("."));
    }

    #[test]
    fn test_markdown_to_html_with_signature_placeholder() {
        // Reply drafts carry the (Markdown) signature spliced into the body at
        // creation time (#0099); the send-time signature arg is None and the
        // legacy `{{SIGNATURE}}` marker is only the quote boundary. The
        // snapshots keep the legacy marker: drafts on disk still carry it, and
        // `quote_marker_renders_like_the_legacy_one` pins the new marker to
        // the same output.
        let md = "My reply\n\n-- Best, Alice\n\n{{SIGNATURE}}\n\n> Original message";
        let html = markdown_to_html(md, &default_settings(), None, None);
        assert_snapshot!(html);
    }

    #[test]
    fn test_markdown_to_html_signature_with_quoted_html() {
        let md = "My reply\n\n-- Best, Alice\n\n{{SIGNATURE}}\n\n> Quoted text";
        let quoted = "<p>Original HTML content</p>";
        let html = markdown_to_html(md, &default_settings(), None, Some(quoted));
        assert_snapshot!(html);
    }

    #[test]
    fn test_markdown_to_html_signature_without_quoted_html() {
        let md = "My reply\n\n-- Best, Alice\n\n{{SIGNATURE}}\n\n> Quoted text";
        let html = markdown_to_html(md, &default_settings(), None, None);
        assert_snapshot!(html);
    }

    /// PERSO-114: the `<!-- mp:quote -->` boundary renders byte for byte like
    /// the legacy `{{SIGNATURE}}` one, with and without the rich-HTML quote, so
    /// the snapshots above pin both.
    #[test]
    fn quote_marker_renders_like_the_legacy_one() {
        let legacy = "My reply\n\n-- Best, Alice\n\n{{SIGNATURE}}\n\n> Quoted text";
        let new = legacy.replace("{{SIGNATURE}}", crate::draft::QUOTE_MARKER);
        for quoted in [None, Some("<p>Original HTML content</p>")] {
            let a = markdown_to_html(legacy, &default_settings(), None, quoted);
            let b = markdown_to_html(&new, &default_settings(), None, quoted);
            assert_eq!(a, b, "quoted html: {quoted:?}");
            assert!(!b.contains("mp:quote"), "marker in HTML: {b}");
        }
    }

    /// The layout a new reply draft is written in: the signature block's
    /// closing sentinel is directly followed by the quote marker, with no
    /// blank line. The marker must still split cleanly between two closed
    /// blocks, with the signature in the reply part and no raw comment left.
    #[test]
    fn a_signature_block_directly_above_the_quote_marker_renders_cleanly() {
        let md = "My reply\n\n<!-- mp:sig-start -->\nBest,  \nAlice\n<!-- mp:sig-end -->\n<!-- mp:quote -->\n\nOn Mon wrote:\n> Quoted";
        let html = markdown_to_html(md, &default_settings(), None, None);
        for leak in ["mp:quote", "mp:sig-start", "mp:sig-end", "{{SIGNATURE}}"] {
            assert!(!html.contains(leak), "{leak} leaked: {html}");
        }
        let alice = html
            .find("Alice</p>")
            .expect("the signature paragraph closes");
        let quote = html
            .find("<div style=\"padding-top:1em\">")
            .expect("the quoted section is wrapped");
        assert!(alice < quote, "signature below the quote: {html}");
        assert!(html[quote..].contains("Quoted"), "quote missing: {html}");
    }

    #[test]
    fn test_markdown_to_html_tables_and_links() {
        let md =
            "| A | B |\n|---|---|\n| 1 | 2 |\n\n[Link](https://example.com)\n\n~~strikethrough~~";
        let html = markdown_to_html(md, &default_settings(), None, None);
        assert_snapshot!(html);
    }

    #[test]
    fn test_markdown_to_html_empty_body() {
        let html = markdown_to_html("", &default_settings(), None, None);
        assert_snapshot!(html);
    }

    #[test]
    fn test_markdown_to_html_custom_font() {
        let settings = EmailSettings {
            font_family: "Georgia, serif".to_string(),
            font_size: "14px".to_string(),
            include_signature: true,
            send_hold_secs: 20,
        };
        let html = markdown_to_html("Hello", &settings, None, None);
        assert!(html.contains("Georgia, serif"));
        assert!(html.contains("14px"));
    }

    #[test]
    fn test_markdown_to_html_quoted_font_name_escapes_attribute() {
        let settings = EmailSettings {
            font_family: "\"Times New Roman\", serif".to_string(),
            font_size: "12px".to_string(),
            include_signature: true,
            send_hold_secs: 20,
        };
        let html = markdown_to_html("Hello", &settings, None, None);
        // The inline wrapper's style attribute must not be broken by the raw
        // double quotes in the font name; they are escaped to &quot;.
        assert!(
            html.contains("font-family: &quot;Times New Roman&quot;, serif;"),
            "attribute not escaped: {html}"
        );
        // The raw form survives in the <style> block (not an attribute context).
        assert!(html.contains("font-family: \"Times New Roman\", serif;"));
    }

    // -----------------------------------------------------------------------
    // SendResult methods
    // -----------------------------------------------------------------------

    fn make_result(successes: &[&str], failures: &[&str]) -> SendResult {
        let mut results = Vec::new();
        for addr in successes {
            results.push(RecipientResult {
                address: addr.to_string(),
                role: RecipientRole::To,
                success: true,
                error: None,
                verdict: RecipientVerdict::Delivered,
            });
        }
        for addr in failures {
            results.push(RecipientResult {
                address: addr.to_string(),
                role: RecipientRole::To,
                success: false,
                error: Some("SMTP error".to_string()),
                verdict: RecipientVerdict::Rejected,
            });
        }
        SendResult { results }
    }

    #[test]
    fn test_send_result_all_succeeded() {
        let r = make_result(&["a@example.com", "b@example.com"], &[]);
        assert!(r.all_succeeded());
        assert!(r.any_succeeded());
        assert_eq!(r.succeeded().len(), 2);
        assert!(r.failed().is_empty());
    }

    #[test]
    fn test_send_result_partial_failure() {
        let r = make_result(&["a@example.com"], &["b@example.com"]);
        assert!(!r.all_succeeded());
        assert!(r.any_succeeded());
        assert_eq!(r.succeeded().len(), 1);
        assert_eq!(r.failed().len(), 1);
    }

    #[test]
    fn test_send_result_all_failed() {
        let r = make_result(&[], &["a@example.com", "b@example.com"]);
        assert!(!r.all_succeeded());
        assert!(!r.any_succeeded());
        assert!(r.succeeded().is_empty());
        assert_eq!(r.failed().len(), 2);
    }

    #[test]
    fn test_send_result_empty() {
        let r = SendResult { results: vec![] };
        assert!(r.all_succeeded()); // vacuously true
        assert!(!r.any_succeeded());
    }

    // -----------------------------------------------------------------------
    // Per-recipient verdicts and the admission gate (#0063)
    // -----------------------------------------------------------------------

    fn recipient(address: &str, verdict: RecipientVerdict) -> RecipientResult {
        RecipientResult {
            address: address.to_string(),
            role: RecipientRole::To,
            success: verdict == RecipientVerdict::Delivered,
            error: (verdict != RecipientVerdict::Delivered).then(|| "why".to_string()),
            verdict,
        }
    }

    /// The outbox is handed one verdict per recipient, in the four buckets it
    /// acts on; nothing collapses a mixed result into "accepted".
    #[test]
    fn submit_outcome_hands_the_outbox_one_verdict_per_recipient() {
        let result = SendResult {
            results: vec![
                recipient("took-it@x.com", RecipientVerdict::Delivered),
                recipient("refused@x.com", RecipientVerdict::Rejected),
                recipient("later@x.com", RecipientVerdict::Retryable),
                recipient("silent@x.com", RecipientVerdict::Unknown),
                recipient("offline@x.com", RecipientVerdict::Unreached),
            ],
        };
        let crate::outbox::SubmitOutcome::PerRecipient(verdicts) = result.submit_outcome() else {
            panic!("an SMTP result is always per recipient");
        };
        assert_eq!(verdicts.delivered, vec!["took-it@x.com".to_string()]);
        assert_eq!(verdicts.rejected[0].0, "refused@x.com");
        assert_eq!(verdicts.retryable[0].0, "later@x.com");
        assert_eq!(verdicts.ambiguous[0].0, "silent@x.com");
        assert_eq!(verdicts.unsent[0].0, "offline@x.com");
    }

    /// The status line of a send that reached some recipients says so, rather
    /// than reporting the outbox row's state as an unqualified success.
    #[test]
    fn a_partial_send_says_so_in_its_status_line() {
        let report = SendReport {
            send_result: SendResult {
                results: vec![
                    recipient("took-it@x.com", RecipientVerdict::Delivered),
                    recipient("refused@x.com", RecipientVerdict::Rejected),
                ],
            },
            state: Some(crate::outbox::OutboxState::Done),
            row_id: Some(1),
        };
        assert_eq!(
            report.status_line(),
            "partly delivered, see `mp outbox list`"
        );
    }

    /// A send that never reached the server waits in the outbox, which
    /// sends it again on its own (PERSO-330): its status line says so, not
    /// that it is queued and was never sent.
    #[test]
    fn a_send_that_never_reached_the_server_says_the_outbox_retries_it() {
        let report = SendReport {
            send_result: SendResult {
                results: vec![recipient("offline@x.com", RecipientVerdict::Unreached)],
            },
            state: Some(crate::outbox::OutboxState::PendingSend),
            row_id: Some(1),
        };
        assert_eq!(
            report.status_line(),
            "not sent yet, the outbox retries it (see `mp outbox list`)"
        );
    }

    pub(super) fn draft_with(id: Option<&str>, path: &str) -> EmailDraft {
        EmailDraft {
            path: std::path::PathBuf::from(path),
            frontmatter: crate::types::EmailFrontmatter {
                id: id.map(|s| s.to_string()),
                date: None,
                to: Some("bob@example.com".to_string()),
                cc: None,
                bcc: None,
                subject: "Hello".to_string(),
                status: EmailStatus::Approved,
                from: None,
                reply_to: None,
                attachments: None,
                sent_at: None,
                sent_via: None,
                message_id: None,
                in_reply_to: None,
                forwarded_from: None,
                signature: None,
                event: None,
                server_message_id: None,
                conflict_of: None,
                replaces: None,
            },
            body_markdown: String::new(),
        }
    }

    /// The second status axis is written from the draft that caused it: a
    /// reply names its source in `in_reply_to:`, a forward in
    /// `forwarded_from:`, and an ordinary draft names nothing (#TKT-0051).
    #[test]
    fn only_a_reply_or_a_forward_has_a_source_to_flag() {
        let mut reply = draft_with(None, "/drafts/r.md");
        reply.frontmatter.in_reply_to = Some("<src@example.com>".to_string());
        assert_eq!(source_to_flag(&reply), Some(("<src@example.com>", true)));

        let mut forward = draft_with(None, "/drafts/f.md");
        forward.frontmatter.forwarded_from = Some(" <src@example.com> ".to_string());
        assert_eq!(source_to_flag(&forward), Some(("<src@example.com>", false)));

        assert_eq!(source_to_flag(&draft_with(None, "/drafts/plain.md")), None);

        let mut blank = draft_with(None, "/drafts/blank.md");
        blank.frontmatter.in_reply_to = Some("   ".to_string());
        assert_eq!(source_to_flag(&blank), None);
    }

    /// One addressee is a reply, more than one across To and Cc a reply to
    /// all: the verb a Graph account records on the source (PERSO-171).
    #[test]
    fn a_reply_to_several_people_reads_as_a_reply_to_all() {
        let mut reply = draft_with(None, "/drafts/r.md");
        assert!(!answers_all(&reply), "one To, no Cc");
        reply.frontmatter.cc = Some("carol@example.com".to_string());
        assert!(answers_all(&reply), "a Cc beside the To");
        reply.frontmatter.cc = None;
        reply.frontmatter.to = Some("Bob <bob@example.com>, dave@example.com".to_string());
        assert!(answers_all(&reply), "two To");
    }

    /// The `In-Reply-To` and `References` values a built message carries,
    /// unfolded the way a reading client sees them.
    fn threading_of(raw: &[u8]) -> (Option<String>, Option<String>) {
        use mailparse::MailHeaderMap;
        let parsed = mailparse::parse_mail(raw).expect("the built message parses");
        (
            parsed.headers.get_first_value("In-Reply-To"),
            parsed.headers.get_first_value("References"),
        )
    }

    pub(super) fn build_with_ancestry(draft: &EmailDraft, ancestry: Option<&str>) -> BuiltMessage {
        build_draft_message(
            draft,
            "me@example.com",
            &EmailSettings::default(),
            None,
            None,
            ancestry,
        )
        .expect("the draft builds")
    }

    /// A reply names its parent in `In-Reply-To` and appends it to the
    /// parent's own `References`, each id once (PERSO-137, RFC 5322 3.6.4).
    #[test]
    fn a_reply_carries_in_reply_to_and_the_parents_references() {
        let mut reply = draft_with(None, "/drafts/r.md");
        reply.frontmatter.in_reply_to = Some("  <parent@example.com> ".to_string());

        let built = build_with_ancestry(&reply, Some("<root@example.com> <mid@example.com>"));
        assert_eq!(
            threading_of(&built.raw),
            (
                Some("<parent@example.com>".to_string()),
                Some("<root@example.com> <mid@example.com> <parent@example.com>".to_string()),
            )
        );

        // A repeated ancestor, and the parent already listed in its own
        // ancestry, are written once, the parent last.
        let built = build_with_ancestry(
            &reply,
            Some("<root@example.com> <parent@example.com>\r\n <root@example.com>"),
        );
        assert_eq!(
            threading_of(&built.raw).1.as_deref(),
            Some("<root@example.com> <parent@example.com>")
        );

        // A bare id from a hand-edited draft is bracketed.
        reply.frontmatter.in_reply_to = Some("parent@example.com".to_string());
        let built = build_with_ancestry(&reply, None);
        assert_eq!(
            threading_of(&built.raw).0.as_deref(),
            Some("<parent@example.com>")
        );
    }

    /// A parent the store does not hold leaves `References` as the parent
    /// alone, which still threads the reply (PERSO-137).
    #[test]
    fn a_reply_to_an_unknown_parent_references_the_parent_alone() {
        let mut reply = draft_with(None, "/drafts/r.md");
        reply.frontmatter.in_reply_to = Some("<parent@example.com>".to_string());
        let built = build_with_ancestry(&reply, None);
        assert_eq!(
            threading_of(&built.raw),
            (
                Some("<parent@example.com>".to_string()),
                Some("<parent@example.com>".to_string()),
            )
        );
    }

    /// A forward, a blank `in_reply_to:` and a fresh draft carry neither
    /// header, whatever ancestry the caller hands in (PERSO-137).
    #[test]
    fn a_forward_or_a_blank_reply_id_carries_no_threading_headers() {
        let mut forward = draft_with(None, "/drafts/f.md");
        forward.frontmatter.forwarded_from = Some("<src@example.com>".to_string());
        let mut blank = draft_with(None, "/drafts/b.md");
        blank.frontmatter.in_reply_to = Some("   ".to_string());
        let mut blank_brackets = draft_with(None, "/drafts/bb.md");
        blank_brackets.frontmatter.in_reply_to = Some(" <> ".to_string());
        let fresh = draft_with(None, "/drafts/n.md");
        for draft in [&forward, &blank, &blank_brackets, &fresh] {
            let built = build_with_ancestry(draft, Some("<root@example.com>"));
            assert_eq!(
                threading_of(&built.raw),
                (None, None),
                "{}",
                draft.path.display()
            );
        }
    }

    /// The parent's ancestry is its `References`, else a single-id
    /// `In-Reply-To`, else nothing (RFC 5322 3.6.4).
    #[test]
    fn the_parents_ancestry_falls_back_to_a_single_in_reply_to() {
        let s = |v: &str| Some(v.to_string());
        assert_eq!(
            parent_ancestry(s("<a@x>"), s("<r@x> <a@x>")),
            s("<r@x> <a@x>")
        );
        assert_eq!(parent_ancestry(s("<a@x>"), None), s("<a@x>"));
        assert_eq!(parent_ancestry(s("<a@x>"), s("   ")), s("<a@x>"));
        assert_eq!(parent_ancestry(s("<a@x> <b@x>"), None), None);
        assert_eq!(parent_ancestry(None, None), None);
    }

    /// End to end through the store: the reply is built from the ancestry the
    /// store holds for its parent, and ingesting the built bytes (what the
    /// outbox APPENDs and files locally as the Sent copy) lands the reply in
    /// the parent's thread instead of a thread of its own (PERSO-137).
    #[test]
    fn an_ingested_reply_joins_its_parents_thread() {
        use crate::ingest::{ingest_message, IngestInput};
        use crate::parse::parse_rfc822_to_fetched_email;
        use crate::store::{BlobStore, Store};

        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(tmp.path().join("blobs"));
        let ingest = |mailbox: &str, uid: i64, raw: &[u8]| {
            let email = parse_rfc822_to_fetched_email(raw).expect("the message parses");
            ingest_message(
                &store,
                &blobs,
                &IngestInput {
                    account: "acct",
                    mailbox,
                    uid,
                    email: &email,
                    raw: Some(raw),
                },
            )
            .unwrap()
        };

        let root = ingest(
            "inbox",
            1,
            b"From: a@example.com\r\nTo: me@example.com\r\nSubject: Plan\r\n\
              Message-ID: <root@example.com>\r\n\r\nroot\r\n",
        );
        let parent = ingest(
            "inbox",
            2,
            b"From: b@example.com\r\nTo: me@example.com\r\nSubject: Re: Plan\r\n\
              Message-ID: <parent@example.com>\r\nIn-Reply-To: <root@example.com>\r\n\
              References: <root@example.com>\r\n\r\nparent\r\n",
        );
        assert_eq!(parent.thread_id, root.message_id);

        let (irt, refs) =
            crate::store::read::threading_headers_of(&store, "acct", "<parent@example.com>")
                .unwrap()
                .expect("the parent is in the store");
        let ancestry = parent_ancestry(irt, refs);
        assert_eq!(ancestry.as_deref(), Some("<root@example.com>"));
        assert_eq!(
            crate::store::read::threading_headers_of(&store, "acct", "<absent@example.com>")
                .unwrap(),
            None
        );

        let mut reply = draft_with(None, "/drafts/r.md");
        reply.frontmatter.subject = "Re: Plan".to_string();
        reply.frontmatter.in_reply_to = Some("<parent@example.com>".to_string());
        let built = build_with_ancestry(&reply, ancestry.as_deref());
        assert_eq!(
            threading_of(&built.raw).1.as_deref(),
            Some("<root@example.com> <parent@example.com>")
        );

        let sent = ingest("sent", 1, &built.raw);
        assert_eq!(sent.message_id, built.message_id);
        assert_eq!(
            sent.thread_id, root.message_id,
            "the Sent copy joins the conversation it answers"
        );
    }

    /// The message a Graph MIME send submits, decoded back from the request
    /// body [`graph_submit::plan`] produced.
    fn graph_request_mime(built: &BuiltMessage) -> Vec<u8> {
        use base64::Engine;
        match graph_submit::plan(built).expect("the route is decided") {
            graph_submit::GraphPlan::Mime(body) => base64::engine::general_purpose::STANDARD
                .decode(body)
                .expect("the request body is standard base64"),
            other => panic!("a small message goes as one MIME sendMail, not {other:?}"),
        }
    }

    /// A Graph reply goes as the same MIME the SMTP path builds: threading
    /// headers, our `Message-ID`, the account's From, the plain/html
    /// alternative, and the Bcc recipients as a header, since Graph has no
    /// envelope to carry them (PERSO-144).
    #[test]
    fn a_graph_reply_is_sent_as_mime_with_threading_and_bcc() {
        use mailparse::MailHeaderMap;
        let mut reply = draft_with(None, "/drafts/r.md");
        reply.frontmatter.subject = "Re: Plan".to_string();
        reply.frontmatter.in_reply_to = Some("<parent@example.com>".to_string());
        reply.frontmatter.cc = Some("carol@example.com".to_string());
        reply.frontmatter.bcc = Some("Dan Hidden <dan@example.com>, eve@example.com".to_string());
        reply.body_markdown = "Sounds **good**.".to_string();
        let built = build_with_ancestry(&reply, Some("<root@example.com>"));

        let mime = graph_request_mime(&built);
        let parsed = mailparse::parse_mail(&mime).expect("the Graph MIME parses");
        let header = |name: &str| parsed.headers.get_first_value(name);
        assert_eq!(header("Message-ID"), Some(built.message_id.clone()));
        assert_eq!(
            header("In-Reply-To").as_deref(),
            Some("<parent@example.com>")
        );
        assert_eq!(
            header("References").as_deref(),
            Some("<root@example.com> <parent@example.com>")
        );
        assert_eq!(header("From").as_deref(), Some("me@example.com"));
        assert_eq!(header("To").as_deref(), Some("bob@example.com"));
        assert_eq!(header("Cc").as_deref(), Some("carol@example.com"));
        assert_eq!(header("Subject").as_deref(), Some("Re: Plan"));
        let bcc = mailparse::addrparse_header(
            parsed
                .headers
                .get_first_header("Bcc")
                .expect("the Graph MIME names the Bcc recipients"),
        )
        .expect("the Bcc header parses");
        assert_eq!(
            bcc.to_string(),
            "\"Dan Hidden\" <dan@example.com>, eve@example.com"
        );
        assert_eq!(
            parsed.headers.get_all_values("Bcc").len(),
            1,
            "one Bcc header"
        );

        assert_eq!(parsed.ctype.mimetype, "multipart/alternative");
        let types: Vec<&str> = parsed
            .subparts
            .iter()
            .map(|p| p.ctype.mimetype.as_str())
            .collect();
        assert_eq!(types, ["text/plain", "text/html"]);
        let html = parsed.subparts[1].get_body().unwrap();
        assert!(html.contains("<strong>good</strong>"), "{html}");
    }

    /// The Bcc header is added for Graph alone: the built bytes, which go to
    /// SMTP, the outbox and the local sent copy, still carry none, and the
    /// Graph MIME is those bytes with the one header in front (PERSO-144).
    #[test]
    fn the_bcc_header_is_added_for_graph_only() {
        use mailparse::MailHeaderMap;
        let mut draft = draft_with(None, "/drafts/b.md");
        draft.frontmatter.bcc = Some("dan@example.com".to_string());
        let built = build_with_ancestry(&draft, None);

        let (smtp_headers, _) = mailparse::parse_headers(&built.raw).unwrap();
        assert!(
            smtp_headers.get_first_value("Bcc").is_none(),
            "lettre keeps Bcc off the SMTP bytes"
        );
        assert!(built
            .recipients
            .contains(&("dan@example.com".to_string(), RecipientRole::Bcc)));

        let mime = graph_mime(&built).unwrap();
        assert_eq!(
            &mime[..mime.len() - built.raw.len()],
            b"Bcc: dan@example.com\r\n"
        );
        assert_eq!(&mime[mime.len() - built.raw.len()..], &built.raw[..]);

        // No Bcc recipient, no header: the Graph MIME is the built bytes.
        let plain = build_with_ancestry(&draft_with(None, "/drafts/p.md"), None);
        assert_eq!(graph_mime(&plain).unwrap(), plain.raw);
    }

    /// Attachments travel inside the Graph MIME exactly as the SMTP builder
    /// lays them out (PERSO-144).
    #[test]
    fn a_graph_mime_send_carries_the_attachments() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("notes.txt"), b"attached text").unwrap();
        let mut draft = draft_with(None, tmp.path().join("d.md").to_str().unwrap());
        draft.frontmatter.attachments = Some(vec!["notes.txt".to_string()]);
        let built = build_with_ancestry(&draft, None);

        let mime = graph_request_mime(&built);
        let parsed = mailparse::parse_mail(&mime).unwrap();
        assert_eq!(parsed.ctype.mimetype, "multipart/mixed");
        assert_eq!(parsed.subparts[0].ctype.mimetype, "multipart/alternative");
        let attachment = &parsed.subparts[1];
        assert_eq!(
            attachment.get_content_disposition().params.get("filename"),
            Some(&"notes.txt".to_string())
        );
        assert_eq!(attachment.get_body().unwrap().trim_end(), "attached text");
    }

    /// A reply too large for one sendMail goes as a draft made from its own
    /// MIME, so it keeps `In-Reply-To`, `References`, our `Message-ID` and the
    /// Bcc header; only the attachment that does not fit is taken out, to be
    /// added to the draft on its own, and a small one stays inside (PERSO-144
    /// follow-up). Before, the whole message fell back to the JSON resource
    /// and landed outside its conversation in Outlook.
    #[test]
    fn a_large_reply_goes_as_a_mime_draft_that_keeps_its_threading() {
        use base64::Engine;
        use mailparse::MailHeaderMap;
        let tmp = tempfile::tempdir().unwrap();
        let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(tmp.path().join("plans.pdf"), &big).unwrap();
        std::fs::write(tmp.path().join("notes.txt"), b"attached text").unwrap();
        let mut reply = draft_with(None, tmp.path().join("r.md").to_str().unwrap());
        reply.frontmatter.subject = "Re: Plan".to_string();
        reply.frontmatter.in_reply_to = Some("<parent@example.com>".to_string());
        reply.frontmatter.bcc = Some("dan@example.com".to_string());
        reply.frontmatter.attachments =
            Some(vec!["notes.txt".to_string(), "plans.pdf".to_string()]);
        let built = build_with_ancestry(&reply, Some("<root@example.com>"));
        assert!(
            crate::graph::mime_send_body(&graph_mime(&built).unwrap()).len()
                > crate::graph::MIME_SEND_MAX_BASE64_BYTES
        );

        let graph_submit::GraphPlan::Draft {
            body: graph_submit::DraftBody::Mime(body),
            attachments,
        } = graph_submit::plan(&built).unwrap()
        else {
            panic!("a large reply goes as a MIME draft");
        };
        assert!(crate::graph::fits_mime_send(body.len()));
        let mime = base64::engine::general_purpose::STANDARD
            .decode(body)
            .unwrap();
        let parsed = mailparse::parse_mail(&mime).expect("the draft MIME parses");
        let header = |name: &str| parsed.headers.get_first_value(name);
        assert_eq!(header("Message-ID"), Some(built.message_id.clone()));
        assert_eq!(
            header("In-Reply-To").as_deref(),
            Some("<parent@example.com>")
        );
        assert_eq!(
            header("References").as_deref(),
            Some("<root@example.com> <parent@example.com>")
        );
        assert_eq!(header("Bcc").as_deref(), Some("dan@example.com"));

        assert_eq!(parsed.ctype.mimetype, "multipart/mixed");
        let kept: Vec<String> = parsed
            .subparts
            .iter()
            .map(|p| p.ctype.mimetype.clone())
            .collect();
        assert_eq!(kept, ["multipart/alternative", "text/plain"]);
        assert_eq!(
            parsed.subparts[1].get_body().unwrap().trim_end(),
            "attached text",
            "the small attachment stays inside the MIME"
        );

        assert_eq!(attachments.len(), 1);
        assert_eq!(attachments[0].name, "plans.pdf");
        assert_eq!(attachments[0].content_type, "application/pdf");
        assert!(
            attachments[0].bytes == big,
            "the moved file is byte-identical"
        );
    }

    /// A body too large for any MIME request still goes, as the JSON resource
    /// staged through a draft: the one case that cannot carry threading.
    #[test]
    fn a_body_too_large_for_mime_goes_as_a_json_draft() {
        let mut big = draft_with(None, "/drafts/big.md");
        big.frontmatter.in_reply_to = Some("<parent@example.com>".to_string());
        big.frontmatter.cc = Some("Carol <carol@example.com>".to_string());
        big.body_markdown = "word ".repeat(600_000);
        let built = build_with_ancestry(&big, None);

        let graph_submit::GraphPlan::Draft {
            body: graph_submit::DraftBody::Json(message),
            attachments,
        } = graph_submit::plan(&built).unwrap()
        else {
            panic!("a body over the MIME limit goes as JSON");
        };
        assert!(attachments.is_empty());
        assert_eq!(message["subject"], "Hello");
        assert_eq!(message["body"]["contentType"], "HTML");
        assert!(message["body"]["content"]
            .as_str()
            .unwrap()
            .contains("word word"));
        assert_eq!(
            message["toRecipients"][0]["emailAddress"]["address"],
            "bob@example.com"
        );
        assert_eq!(message["ccRecipients"][0]["emailAddress"]["name"], "Carol");
    }

    /// The fixture's account, by name: one with no name would have its
    /// catalogue read from `<data dir>/accounts/store.sqlite3` (PERSO-329).
    fn alice() -> crate::config::AccountConfig {
        crate::config::AccountConfig {
            name: "alice".to_string(),
            ..Default::default()
        }
    }

    /// The local half of the post-send hook flags *every* copy of the source,
    /// because one message is one row per mailbox and the archived copy is as
    /// likely to be the one on screen (#TKT-0051).
    #[test]
    fn sending_a_reply_flags_every_local_copy_of_its_source() {
        let _data = crate::config::test_env::TestDataDir::new();
        let fx = crate::reconcile::tests::fixture();
        let inbox = fx.ingest_plain("inbox", 7, "Question");
        // The same Message-ID filed in a second mailbox: `ingest_plain` keys
        // its id on `(mailbox, uid)`, so the archive copy is ingested under the
        // inbox row's identity by hand.
        fx.store
            .conn()
            .execute(
                "INSERT INTO messages (account, mailbox, uid, message_id, subject)
                 SELECT account, 'archive', 99, message_id, subject FROM messages WHERE id = ?1",
                [inbox],
            )
            .unwrap();

        let message_id = crate::store::read::find_by_id(&fx.store, inbox)
            .unwrap()
            .unwrap()
            .message_id;
        let rows = crate::store::read::find_by_message_id(&fx.store, "alice", &message_id).unwrap();
        let mailboxes = server_mailboxes_of(&fx.store, &alice(), &rows);
        let outcome = crate::pending_ops::apply_post_send_flag(
            &fx.store,
            "alice",
            &message_id,
            true,
            false,
            &mailboxes,
        )
        .unwrap();

        assert_eq!(outcome.rows, 2, "both copies are found by Message-ID");
        for row in crate::store::read::find_by_message_id(&fx.store, "alice", &message_id).unwrap()
        {
            assert!(row.is_answered(), "{} was not flagged", row.mailbox);
            assert!(!row.is_forwarded());
        }
        // Two mailboxes, one queued op: the whole point of #0076 is that the
        // server half is one multi-mailbox op rather than one session each.
        let queued = crate::pending_ops::queued_ops(&fx.store, "alice").unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].kind, "set_answered");
        match &queued[0].op {
            crate::ops::ServerOp::SetAnswered { mailboxes, .. } => {
                assert_eq!(mailboxes.len(), 2, "both server folders ride one op");
            }
            other => panic!("unexpected op {other:?}"),
        }
    }

    /// The post-send flag names the server folders of its source from the
    /// catalogue on the store it writes through: a read pool that stayed
    /// busy cannot turn a folder found on the server into the configured
    /// name, which would queue the flag on a folder that does not exist.
    #[tokio::test]
    async fn the_post_send_flag_names_the_catalogues_folder_while_the_pool_is_busy() {
        let _data = crate::config::test_env::TestDataDir::new();
        let fx = crate::reconcile::tests::fixture_in(&crate::config::account_dir("alice"));
        let id = fx.ingest_plain("archive", 7, "Question");
        crate::daemon::methods::pooled::list_archives(&fx.store);
        let message_id = crate::store::read::find_by_id(&fx.store, id)
            .unwrap()
            .unwrap()
            .message_id;
        let mut draft = draft_with(Some("reply"), "/drafts/reply.md");
        draft.frontmatter.in_reply_to = Some(message_id);
        let ctx = SendContext {
            graph: Some(crate::config::GraphConfig {
                client_id: String::new(),
                tenant_id: String::new(),
                username: String::new(),
                account_name: "alice".to_string(),
                scopes: String::new(),
            }),
            smtp: None,
            account: alice(),
            email_settings: crate::config::EmailSettings::default(),
            signature: None,
        };

        let _busy = crate::daemon::methods::pooled::busy(fx.store.path());
        mark_source_after_send(&draft, &ctx).await;

        let queued = crate::pending_ops::queued_ops(&fx.store, "alice").unwrap();
        assert_eq!(queued.len(), 1);
        match &queued[0].op {
            crate::ops::ServerOp::SetAnswered { mailboxes, .. } => {
                assert_eq!(mailboxes, &["Archives".to_string()]);
            }
            other => panic!("unexpected op {other:?}"),
        }
    }

    /// The distinct server folders are what ride the op: two local rows in the
    /// same server folder are one `SELECT`, not two.
    #[test]
    fn the_server_mailbox_list_is_deduplicated() {
        let _data = crate::config::test_env::TestDataDir::new();
        let fx = crate::reconcile::tests::fixture();
        let a = fx.ingest_plain("inbox", 1, "One");
        let b = fx.ingest_plain("inbox", 2, "Two");
        let rows: Vec<_> = [a, b]
            .into_iter()
            .map(|id| {
                crate::store::read::find_by_id(&fx.store, id)
                    .unwrap()
                    .unwrap()
            })
            .collect();
        let mailboxes = server_mailboxes_of(&fx.store, &alice(), &rows);
        assert_eq!(mailboxes.len(), 1, "one server folder, one SELECT");
    }

    /// A forward sets the other bit, and neither write disturbs the read bit
    /// the row already carried.
    #[test]
    fn forwarding_sets_the_forwarded_bit_and_leaves_the_read_bit_alone() {
        let fx = crate::reconcile::tests::fixture();
        let id = fx.ingest_plain("inbox", 3, "Passing this on");
        crate::store::write::set_read(&fx.store, id, true).unwrap();

        let message_id = crate::store::read::find_by_id(&fx.store, id)
            .unwrap()
            .unwrap()
            .message_id;
        crate::pending_ops::apply_post_send_flag(
            &fx.store,
            "alice",
            &message_id,
            false,
            false,
            &[],
        )
        .unwrap();

        let row = crate::store::read::find_by_id(&fx.store, id)
            .unwrap()
            .unwrap();
        assert!(row.is_forwarded());
        assert!(!row.is_answered());
        assert!(row.is_read(), "the read bit survives a history write");
        assert!(
            crate::pending_ops::queued_ops(&fx.store, "alice")
                .unwrap()
                .is_empty(),
            "no server mailboxes (no server config) queues nothing"
        );
    }

    /// A source the store does not hold flags nothing and says so, which is
    /// what keeps the hook silent for a reply to a message that has since been
    /// deleted.
    #[test]
    fn a_source_the_store_does_not_hold_flags_nothing() {
        let fx = crate::reconcile::tests::fixture();
        let outcome = crate::pending_ops::apply_post_send_flag(
            &fx.store,
            "alice",
            "<gone@example.com>",
            true,
            false,
            &["INBOX".to_string()],
        )
        .unwrap();
        assert_eq!(outcome.rows, 0);
        assert_eq!(outcome.op_id, None, "nothing local means nothing owed");
        assert!(crate::pending_ops::queued_ops(&fx.store, "alice")
            .unwrap()
            .is_empty());
    }

    /// The key is the frontmatter id when there is one, because that is what
    /// survives the rename a send performs.
    #[test]
    fn a_draft_is_keyed_by_its_id_and_falls_back_to_its_path() {
        let with_id = draft_with(Some("2026-08-06-note"), "/drafts/note.md");
        assert_eq!(draft_key(&with_id), "id:2026-08-06-note");
        let renamed = draft_with(Some("2026-08-06-note"), "/drafts/renamed.md");
        assert_eq!(draft_key(&renamed), draft_key(&with_id));
        let anonymous = draft_with(None, "/drafts/agent-wrote-this.md");
        assert_eq!(draft_key(&anonymous), "path:/drafts/agent-wrote-this.md");
    }

    /// The cheap half of the admission gate: two threads reaching `send_draft`
    /// for one draft, which is what the TUI does when the cursor draft is also
    /// in the approved batch.
    #[test]
    fn one_draft_admits_one_send_at_a_time() {
        let key = "id:only-once";
        let first = SendAdmission::claim("work", key).expect("the first send is admitted");
        assert!(
            SendAdmission::claim("work", key).is_none(),
            "a second send of the same draft is refused while the first runs"
        );
        assert!(
            SendAdmission::claim("work", "id:another").is_some(),
            "a different draft is not blocked"
        );
        assert!(
            SendAdmission::claim("personal", key).is_some(),
            "the same id on another account is another message, not a duplicate"
        );
        drop(first);
        assert!(
            SendAdmission::claim("work", key).is_some(),
            "the slot is released however the send returned"
        );
    }

    /// The `from:` that reaches SMTP is the one the build validated. An
    /// unquoted comma in the display name parses nowhere, so a draft carrying
    /// one used to enqueue and then fail every submission it would ever get
    /// (#0063 review).
    #[test]
    fn a_from_with_a_comma_in_the_display_name_survives_the_build() {
        let mut draft = draft_with(Some("comma-from"), "/drafts/comma.md");
        draft.frontmatter.from = Some("Doe, Jane <jane@example.com>".to_string());
        let built = build_draft_message(
            &draft,
            "fallback@example.com",
            &EmailSettings::default(),
            None,
            None,
            None,
        )
        .expect("the build accepts a display name it can quote");
        assert_eq!(built.from, "\"Doe, Jane\" <jane@example.com>");
        // What `submit` does with it before it opens a connection.
        let mailbox: Mailbox = built
            .from
            .parse()
            .expect("the stored from address parses on the submission path");
        assert_eq!(mailbox.email.to_string(), "jane@example.com");
    }

    /// The same trap on the RSVP path: an account whose address carries a
    /// display name with a comma builds a reply whose `from:` must still parse
    /// where `submit` derives `MAIL FROM` from it (#0063 review, second half).
    #[test]
    fn an_rsvp_reply_carries_the_from_it_validated() {
        let built = build_reply_message(
            "Doe, Jane <jane@example.com>",
            "organizer@example.com",
            "Accepted: Planning",
            "Accepted.",
            "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n",
            "",
        )
        .expect("the build accepts a display name it can quote");
        assert_eq!(built.from, "\"Doe, Jane\" <jane@example.com>");
        let mailbox: Mailbox = built
            .from
            .parse()
            .expect("the stored from address parses on the submission path");
        assert_eq!(mailbox.email.to_string(), "jane@example.com");
    }

    /// An RSVP threads under the invitation mail and says it is a meeting
    /// message, the way Outlook's own reply does, and its one-line body uses
    /// the subject's wording (PERSO-200).
    #[test]
    fn an_rsvp_reply_threads_under_the_invitation_and_marks_itself_a_meeting_message() {
        let request = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
                       UID:u@x\r\nSEQUENCE:0\r\nSUMMARY:Planning\r\n\
                       DTSTART:20260720T120000Z\r\nDTEND:20260720T130000Z\r\n\
                       ORGANIZER:mailto:organizer@example.com\r\n\
                       ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:jane@example.com\r\n\
                       END:VEVENT\r\nEND:VCALENDAR\r\n";
        let prepared = prepare_rsvp(
            request.as_bytes(),
            "Jane Doe <jane@example.com>",
            crate::invite::Rsvp::Tentative,
            None,
            "invite-1@example.com",
        )
        .unwrap();
        let raw = String::from_utf8(prepared.built.raw).unwrap();
        let header = |name: &str| {
            raw.lines()
                .take_while(|line| !line.is_empty())
                .find_map(|line| line.strip_prefix(&format!("{name}: ")))
                .map(str::to_string)
        };
        assert_eq!(
            header("In-Reply-To").as_deref(),
            Some("<invite-1@example.com>")
        );
        assert_eq!(
            header("References").as_deref(),
            Some("<invite-1@example.com>")
        );
        assert_eq!(
            header("Content-Class").as_deref(),
            Some("urn:content-classes:calendarmessage")
        );
        assert_eq!(header("Subject").as_deref(), Some("Tentative: Planning"));
        assert!(raw.contains("Tentatively accepted: Planning"), "{raw}");
        assert!(!raw.contains("the invitation"), "{raw}");
        // The account's display name is the ATTENDEE's CN, the invite giving none.
        assert!(
            raw.contains("ATTENDEE;CN=Jane Doe;PARTSTAT=TENTATIVE"),
            "{raw}"
        );
    }

    // -----------------------------------------------------------------------
    // plain_text_body: quote marker (#0102, PERSO-114)
    // -----------------------------------------------------------------------

    /// The marker is consumed by the HTML path and dropped from the TUI
    /// preview, but the `text/plain` alternative used to ship it verbatim. It
    /// must leave no trace, new or legacy, and the blank lines it padded
    /// collapse to a single paragraph break rather than a double one.
    #[test]
    fn plain_text_body_drops_the_quote_marker_and_its_padding() {
        for marker in [
            crate::draft::QUOTE_MARKER,
            crate::draft::LEGACY_QUOTE_MARKER,
        ] {
            let body =
                format!("My reply\n\n-- \nBest, Alice\n\n{marker}\n\nOn Mon wrote:\n> Quoted");
            let plain = plain_text_body(&body);
            assert!(!plain.contains(marker), "marker survived: {plain:?}");
            // The signature Markdown (spliced in at draft time, #0099) stays;
            // only the marker and its padding go.
            assert_eq!(
                plain,
                "My reply\n\n-- \nBest, Alice\n\nOn Mon wrote:\n> Quoted"
            );
            assert!(
                !plain.contains("\n\n\n"),
                "double blank line left behind: {plain:?}"
            );
        }
    }

    /// A new draft carries both the sentinel-wrapped signature block and the
    /// quote marker right below it: the plain part keeps the signature text
    /// and drops all three comment lines.
    #[test]
    fn plain_text_body_handles_a_signature_block_and_the_quote_marker() {
        let body = "My reply\n\n\n<!-- mp:sig-start -->\nBest,  \nAlice\n<!-- mp:sig-end -->\n<!-- mp:quote -->\n\nOn Mon wrote:\n> Quoted\n";
        assert_eq!(
            plain_text_body(body),
            "My reply\n\n\nBest,  \nAlice\n\nOn Mon wrote:\n> Quoted\n"
        );
    }

    /// The signature sentinels (#0106) never reach a recipient: the plain part
    /// drops the marker lines and keeps the signature content, and the HTML
    /// part carries no raw `<!-- mp:sig-... -->` comment.
    #[test]
    fn signature_sentinels_are_stripped_from_both_send_parts() {
        let body = "My note\n\n<!-- mp:sig-start -->\nBest,\nAlice\n<!-- mp:sig-end -->\n";
        let plain = plain_text_body(body);
        assert!(
            !plain.contains("mp:sig-start"),
            "sentinel in plain: {plain:?}"
        );
        assert!(
            !plain.contains("mp:sig-end"),
            "sentinel in plain: {plain:?}"
        );
        assert!(
            plain.contains("Best,"),
            "signature dropped from plain: {plain:?}"
        );
        assert!(
            plain.contains("Alice"),
            "signature dropped from plain: {plain:?}"
        );

        let html = markdown_to_html(body, &default_settings(), None, None);
        assert!(!html.contains("mp:sig-start"), "sentinel in html: {html}");
        assert!(!html.contains("mp:sig-end"), "sentinel in html: {html}");
        // The signature content still renders, on its own line (hard break).
        assert!(
            html.contains("Alice"),
            "signature dropped from html: {html}"
        );
    }

    /// A body with no marker is returned untouched, so the non-reply send
    /// paths keep byte-for-byte identical plain text.
    #[test]
    fn plain_text_body_is_a_no_op_without_the_marker() {
        let body = "Just a plain note.\n\nSecond paragraph.\n";
        assert_eq!(plain_text_body(body), body);
    }

    /// The decoded bodies of every `text/plain` and `text/html` leaf part of a
    /// built message, so an assertion sees the text after transfer decoding
    /// (quoted-printable can wrap a marker across a soft line break).
    fn text_parts(raw: &[u8]) -> (Vec<String>, Vec<String>) {
        fn walk(part: &mailparse::ParsedMail, plain: &mut Vec<String>, html: &mut Vec<String>) {
            if part.subparts.is_empty() {
                let body = part.get_body().expect("the part body decodes");
                match part.ctype.mimetype.as_str() {
                    "text/plain" => plain.push(body),
                    "text/html" => html.push(body),
                    _ => {}
                }
            }
            for sub in &part.subparts {
                walk(sub, plain, html);
            }
        }
        let parsed = mailparse::parse_mail(raw).expect("the built message parses");
        let (mut plain, mut html) = (Vec::new(), Vec::new());
        walk(&parsed, &mut plain, &mut html);
        (plain, html)
    }

    /// The reply/forward parts built by `build_draft_message` carry no quote
    /// marker, new (`<!-- mp:quote -->`) or legacy (`{{SIGNATURE}}`), in either
    /// the `text/plain` or the `text/html` part, on the SMTP body and on the
    /// invite path, while the reply text, the signature and the quoted original
    /// still ride along. The draft has the layout `create_reply_draft_from`
    /// writes: a sentinel-wrapped signature block right above the marker.
    #[test]
    fn a_sent_reply_carries_no_quote_marker_in_either_part() {
        for marker in [
            crate::draft::QUOTE_MARKER,
            crate::draft::LEGACY_QUOTE_MARKER,
        ] {
            let mut draft = draft_with(Some("reply-marker"), "/drafts/reply.md");
            draft.body_markdown = format!(
                "My reply\n\n\n<!-- mp:sig-start -->\n-- \nBest, Alice\n<!-- mp:sig-end -->\n{marker}\n\nOn Mon, Alice wrote:\n> Original text\n"
            );
            for invite in [None, Some("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n")] {
                let built = build_draft_message(
                    &draft,
                    "fallback@example.com",
                    &EmailSettings::default(),
                    None,
                    invite,
                    None,
                )
                .expect("the reply draft builds");
                let (plain, html) = text_parts(&built.raw);
                assert_eq!(plain.len(), 1, "one plain part (invite: {invite:?})");
                assert_eq!(html.len(), 1, "one html part (invite: {invite:?})");
                for part in plain.iter().chain(&html) {
                    for leak in ["mp:quote", "{{SIGNATURE}}", "mp:sig-start", "mp:sig-end"] {
                        assert!(
                            !part.contains(leak),
                            "{leak} leaked (marker {marker}, invite {invite:?}): {part}"
                        );
                    }
                    for kept in ["My reply", "Best, Alice", "Original text"] {
                        assert!(part.contains(kept), "{kept} missing: {part}");
                    }
                }
                let raw = String::from_utf8_lossy(&built.raw);
                assert!(!raw.contains(marker), "marker in the message bytes");
            }
        }
    }

    /// The sender's address survives the quote header of a sent reply,
    /// reply-all and forward in both parts (PERSO-169): the plain part
    /// carries `Name <addr>` with the name unquoted, and the HTML part,
    /// rendered to text the way a mail client shows it, still names the
    /// address. Checked with a companion HTML original (the escaped header)
    /// and without one (the Markdown header, where `<addr>` is an email
    /// autolink).
    #[test]
    fn a_sent_quote_header_keeps_the_sender_address_in_both_parts() {
        use crate::draft::{create_forward_draft_from, create_reply_draft_from, SourceMessage};
        let senders = [
            ("Sylvain Hellin <s.hellin@evoqs.com>", "s.hellin@evoqs.com"),
            ("Zoë Müller <zoe@example.de>", "zoe@example.de"),
            ("\"AT&T Support\" <help@att.com>", "help@att.com"),
            ("bare@example.com", "bare@example.com"),
        ];
        for (from, addr) in senders {
            for with_html in [false, true] {
                for kind in ["reply", "reply-all", "forward"] {
                    let tmp = tempfile::tempdir().unwrap();
                    let source = SourceMessage {
                        from: from.into(),
                        to: "me@example.com, carol@example.com".into(),
                        subject: "Status".into(),
                        date: Some("Tue, 21 Oct 2026 20:12:00 +0200".into()),
                        body: "Original text".into(),
                        html: with_html.then(|| "<p>Original text</p>".to_string()),
                        ..Default::default()
                    };
                    let path = match kind {
                        "forward" => create_forward_draft_from(
                            &source,
                            "me@example.com",
                            Some(tmp.path()),
                            None,
                        ),
                        _ => create_reply_draft_from(
                            &source,
                            kind == "reply-all",
                            "me@example.com",
                            Some(tmp.path()),
                            None,
                        ),
                    }
                    .unwrap();
                    let mut draft = crate::draft::parse_email_draft(&path).unwrap();
                    draft.frontmatter.status = EmailStatus::Approved;
                    draft.frontmatter.to = Some("dave@example.com".into());
                    let built = build_draft_message(
                        &draft,
                        "me@example.com",
                        &EmailSettings::default(),
                        None,
                        None,
                        None,
                    )
                    .unwrap();
                    let (plain, html) = text_parts(&built.raw);
                    let case = format!("{from} / {kind} / html {with_html}");
                    // A reply's attribution and a forward's header block
                    // both name the sender unquoted.
                    let written = crate::parse::readable_sender(from);
                    let from = written.as_str();
                    assert!(plain[0].contains(from), "{case}: plain {}", plain[0]);
                    let shown = crate::parse::html_to_plain(&html[0]);
                    assert!(shown.contains(addr), "{case}: shown {shown}\n{}", html[0]);
                    assert!(shown.contains("Original text"), "{case}: {shown}");
                    if with_html {
                        let escaped = from
                            .replace('&', "&amp;")
                            .replace('<', "&lt;")
                            .replace('>', "&gt;")
                            .replace('"', "&quot;");
                        assert!(html[0].contains(&escaped), "{case}: {}", html[0]);
                    }
                }
            }
        }
    }

    /// The HTML a forward of an HTML message sends opens its quote with
    /// Outlook's bordered header block, which mp's own import takes for the
    /// quote boundary: everything above it is the forward's own text.
    #[test]
    fn a_sent_forward_opens_its_quote_where_mps_import_finds_it() {
        use crate::draft::{create_forward_draft_from, SourceMessage};
        let tmp = tempfile::tempdir().unwrap();
        let source = SourceMessage {
            from: "Kim <kim@example.com>".into(),
            to: "me@example.com".into(),
            subject: "Angebot".into(),
            date: Some("Tue, 21 Oct 2026 20:12:00 +0200".into()),
            body: "Original text".into(),
            html: Some("<p>Original text</p>".into()),
            ..Default::default()
        };
        let path =
            create_forward_draft_from(&source, "me@example.com", Some(tmp.path()), Some("Sylvain"))
                .unwrap();
        let draft = crate::draft::parse_email_draft(&path).unwrap();
        let body = draft.body_markdown.replacen("\n", "Please see below.\n", 1);
        let companion = std::fs::read_to_string(path.with_extension("html")).unwrap();
        let html = markdown_to_html(&body, &default_settings(), None, Some(&companion));
        let at = crate::parse::draft_reply_boundary(&html).expect("a quote boundary");
        assert!(
            html[at..].starts_with("<div style=\"border:none;border-top:solid #B5C4DF 1.0pt;"),
            "{html}"
        );
        assert!(html[..at].contains("Please see below."), "{html}");
        assert!(html[..at].contains("Sylvain"), "{html}");
        assert!(!html[..at].contains("Original text"), "{html}");
    }

    /// Without a companion HTML original the send renders the Markdown quote
    /// header itself (PERSO-169). The HTML part of a forward shows each header
    /// field on its own line, and tag-shaped text in the subject, the
    /// recipients and the sender's display name (`Q&A <draft>`, `Ops <team>`)
    /// shows as text instead of being passed through as an unknown tag that
    /// clients drop; the reply attribution keeps the name the same way. Both
    /// name the sender unquoted, the addresses still render (as autolinks)
    /// and the plain part carries no Markdown escape.
    #[test]
    fn a_markdown_quote_header_keeps_its_lines_and_tag_shaped_text() {
        use crate::draft::{create_forward_draft_from, create_reply_draft_from, SourceMessage};
        let from = "\"Ops <team>\" <ops@example.com>";
        let source = SourceMessage {
            from: from.into(),
            to: "Desk <desk> <me@example.com>, carol@example.com".into(),
            subject: "Q&A <draft>".into(),
            date: Some("Tue, 21 Oct 2026 20:12:00 +0200".into()),
            body: "Original text".into(),
            html: None,
            ..Default::default()
        };
        for kind in ["forward", "reply"] {
            let tmp = tempfile::tempdir().unwrap();
            let path = match kind {
                "forward" => {
                    create_forward_draft_from(&source, "me@example.com", Some(tmp.path()), None)
                }
                _ => create_reply_draft_from(
                    &source,
                    false,
                    "me@example.com",
                    Some(tmp.path()),
                    None,
                ),
            }
            .unwrap();
            let mut draft = crate::draft::parse_email_draft(&path).unwrap();
            draft.frontmatter.status = EmailStatus::Approved;
            draft.frontmatter.to = Some("dave@example.com".into());
            let built = build_draft_message(
                &draft,
                "me@example.com",
                &EmailSettings::default(),
                None,
                None,
                None,
            )
            .unwrap();
            let (plain, html) = text_parts(&built.raw);
            let shown = crate::parse::html_to_plain(&html[0]);
            let lines: Vec<&str> = shown.lines().map(str::trim).collect();
            // The forward's header block and the reply's attribution both
            // name the sender unquoted.
            let written = match kind {
                "forward" => "From: Ops <team> <ops@example.com>  ",
                _ => "On Tue, 21 Oct 2026 20:12:00 +0200, Ops <team> <ops@example.com> wrote:",
            };
            assert!(
                shown.contains("Ops <team> "),
                "{kind}: {shown}\n{}",
                html[0]
            );
            assert!(!shown.contains("\"Ops"), "{kind}: {shown}\n{}", html[0]);
            assert!(shown.contains("ops@example.com"), "{kind}: {shown}");
            assert!(plain[0].contains(written), "{kind}: {}", plain[0]);
            assert!(!plain[0].contains('\\'), "{kind}: {}", plain[0]);
            if kind == "forward" {
                for prefix in ["From: ", "Sent: ", "To: ", "Subject: "] {
                    assert!(
                        lines.iter().any(|l| l.starts_with(prefix)),
                        "{prefix} does not start a line: {shown}\n{}",
                        html[0]
                    );
                }
                assert!(
                    lines.contains(&"Subject: Q&A <draft>"),
                    "{shown}\n{}",
                    html[0]
                );
                assert!(shown.contains("Desk <desk>"), "{shown}");
                // The hard break's two trailing spaces survive transfer
                // encoding (the decoded part has CRLF line ends).
                let plain_lf = plain[0].replace("\r\n", "\n");
                assert!(
                    plain_lf.contains("To: Desk <desk> <me@example.com>, carol@example.com  \n"),
                    "{plain_lf:?}"
                );
            } else {
                assert!(
                    lines.iter().any(|l| l.starts_with("On Tue, 21 Oct 2026")
                        && l.contains("Ops <team>")
                        && l.ends_with("wrote:")),
                    "{shown}\n{}",
                    html[0]
                );
            }
        }
    }

    /// The unified Markdown signature (spliced into the reply body at draft
    /// creation, #0099) is the single source for both outgoing parts: the
    /// plain part carries it once (as Markdown link syntax) with no marker, and
    /// the HTML part carries it once as a rendered anchor. No send-time HTML
    /// injection, so it can no longer appear twice.
    #[test]
    fn a_reply_carries_the_signature_once_in_each_part() {
        let settings = EmailSettings::default();
        let body =
            "My reply\n\n[Robin](mailto:robin@example.com)\n\n{{SIGNATURE}}\n\nOn Mon wrote:\n> Quoted";

        // Plain part: marker gone, signature exactly once.
        let plain = plain_text_body(body);
        assert!(
            !plain.contains("{{SIGNATURE}}"),
            "marker in plain part: {plain:?}"
        );
        assert_eq!(
            plain.matches("mailto:robin@example.com").count(),
            1,
            "signature not exactly once in plain part: {plain:?}"
        );

        // HTML part: marker gone, no raw spliced `<` from the source, signature
        // exactly once as a rendered anchor.
        let html = markdown_to_html(body, &settings, None, None);
        assert!(!html.contains("{{SIGNATURE}}"), "marker in HTML part");
        assert_eq!(
            html.matches("mailto:robin@example.com").count(),
            1,
            "signature not exactly once in HTML part: {html}"
        );
        assert!(
            html.contains(r#"href="mailto:robin@example.com">Robin</a>"#),
            "signature link not rendered as an anchor: {html}"
        );
    }

    // -----------------------------------------------------------------------
    // RecipientRole display
    // -----------------------------------------------------------------------

    #[test]
    fn test_recipient_role_display() {
        assert_eq!(format!("{}", RecipientRole::To), "To");
        assert_eq!(format!("{}", RecipientRole::Cc), "Cc");
        assert_eq!(format!("{}", RecipientRole::Bcc), "Bcc");
    }

    // -----------------------------------------------------------------------
    // split_addresses
    // -----------------------------------------------------------------------

    #[test]
    fn split_addresses_lettre_parses_quoted_name() {
        use lettre::message::Mailbox;
        let addr = "\"Doe, Jane\" <jane@example.com>";
        let mbox: Mailbox = addr
            .parse()
            .expect("lettre should parse quoted display name");
        assert_eq!(mbox.email.to_string(), "jane@example.com");
    }

    // -----------------------------------------------------------------------
    // normalize_address_for_smtp
    // -----------------------------------------------------------------------

    #[test]
    fn normalize_quotes_brackets_in_display_name() {
        // Real-world TUM mailing list: square brackets are not RFC 5322 atext.
        let raw = "CCBE_Researchers [TUBVCMS] <researchers.ccbe@ed.tum.de>";
        let normalized = normalize_address_for_smtp(raw);
        assert_eq!(
            normalized,
            "\"CCBE_Researchers [TUBVCMS]\" <researchers.ccbe@ed.tum.de>"
        );
        let _: lettre::message::Mailbox = normalized
            .parse()
            .expect("lettre must parse normalized form");
    }

    #[test]
    fn normalize_quotes_unquoted_comma_in_display_name() {
        // "Doe, Jane <j@x>" -- one entry, but the comma inside the
        // display name was not quoted. After splitting (which will treat
        // the whole thing as one because there's no separating comma between
        // entries), normalization must quote it so lettre accepts it.
        let raw = "Doe, Jane <jane@example.com>";
        let normalized = normalize_address_for_smtp(raw);
        assert_eq!(normalized, "\"Doe, Jane\" <jane@example.com>");
        let _: lettre::message::Mailbox = normalized
            .parse()
            .expect("lettre must parse normalized form");
    }

    #[test]
    fn normalize_extracts_email_via_mailbox_for_envelope() {
        // Regression for "Partial: 1/2 succeeded": `submit`'s per-recipient
        // RCPT TO loop parses the address again to extract `mbox.email` for
        // the SMTP envelope. If we forget to normalize there, lettre rejects
        // bracketed display names and that recipient silently fails while
        // the other one goes through.
        let raw = "CCBE_Researchers [TUBVCMS] <researchers.ccbe@ed.tum.de>";
        let mbox: lettre::message::Mailbox = normalize_address_for_smtp(raw)
            .parse()
            .expect("lettre must parse normalized form for envelope");
        assert_eq!(mbox.email.to_string(), "researchers.ccbe@ed.tum.de");
    }

    #[test]
    fn normalize_escapes_inner_quotes_and_backslashes() {
        let raw = "Weird \\ \"name\" <w@x.com>";
        let normalized = normalize_address_for_smtp(raw);
        // backslash and inner double-quotes must be escaped inside the
        // resulting quoted-string.
        assert_eq!(normalized, "\"Weird \\\\ \\\"name\\\"\" <w@x.com>");
        let _: lettre::message::Mailbox =
            normalized.parse().expect("lettre must parse escaped form");
    }

    // -----------------------------------------------------------------------
    // format_recipient (Contacts view seed sites, #0033)
    // -----------------------------------------------------------------------

    #[test]
    fn format_recipient_survives_split_addresses_as_one() {
        // The whole point: a "Last, First" contact name must not be split into
        // two broken recipients by split_addresses (which runs before
        // normalize_address_for_smtp on the send path).
        let seeded = format_recipient("Doe, John", "john@example.com");
        let parts = split_addresses(&seeded);
        assert_eq!(parts, vec!["\"Doe, John\" <john@example.com>"]);
        // And the single recipient parses as a proper lettre Mailbox.
        let mbox: lettre::message::Mailbox = normalize_address_for_smtp(&parts[0])
            .parse()
            .expect("lettre must parse the seeded recipient");
        assert_eq!(mbox.email.to_string(), "john@example.com");
    }

    // -----------------------------------------------------------------------
    // markdown_to_html edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn test_markdown_to_html_signature_appended_without_placeholder() {
        // Send-time signature (invites, direct sends) is Markdown; it is
        // appended to the body Markdown and rendered through the same converter
        // so it inherits the body font.
        let sig = "-- Best, Alice";
        let html = markdown_to_html("Hello world", &default_settings(), Some(sig), None);
        // Without placeholder, signature is appended after the body
        assert!(html.contains(">Hello world</p>"));
        // The signature is rendered from Markdown (its own <p>), not injected raw.
        assert!(html.contains(">-- Best, Alice</p>"));
    }

    /// PERSO-391: a newline typed in the body is a line break in the HTML, as
    /// in a GitHub comment, for the prose and the signature block alike. A
    /// signature whose two trailing spaces the editor trimmed on save used to
    /// render as one run-on line.
    #[test]
    fn a_newline_in_the_body_is_a_line_break_in_the_html() {
        let md = "Hi Anna,\nthanks for the plan.\n\n\
                  <!-- mp:sig-start -->\nBest,\nSylvain Hellin\nManaging Director\n<!-- mp:sig-end -->";
        let html = markdown_to_html(md, &default_settings(), None, None);
        assert!(
            html.contains(">Hi Anna,<br />\nthanks for the plan.</p>"),
            "body lines ran together: {html}"
        );
        assert!(
            html.contains(">Best,<br />\nSylvain Hellin<br />\nManaging Director</p>"),
            "signature lines ran together: {html}"
        );
    }

    /// PERSO-391: what the newline rule does to every other shape a draft
    /// body takes. Each line break comes out as exactly one `<br />`, never
    /// two: a line that already ends in two spaces or a backslash, a quoted
    /// line (no `pre-wrap` left to render the newline after the `<br />` a
    /// second time), the forward header and a draft imported from Outlook's
    /// HTML. A code block keeps its newlines as they are.
    #[test]
    fn every_line_break_in_a_draft_renders_once() {
        let md = "trimmed\ntwo spaces  \nbackslash\\\nlast\n\n\
                  - item one\n  continued\n- item two\n\n\
                  > quoted one\n> quoted two\n\n\
                  ```\nlet a = 1;\nlet b = 2;\n```\n\n\
                  <!-- mp:quote -->\n\n\
                  From: Ops <team>  \nSubject: Plan\n\n\
                  > their first line\n> their second line";
        let html = markdown_to_html(md, &default_settings(), None, None);
        for want in [
            ">trimmed<br />\ntwo spaces<br />\nbackslash<br />\nlast</p>",
            ">item one<br />\ncontinued</li>",
            ">quoted one<br />\nquoted two</p>",
            ">let a = 1;\nlet b = 2;\n</code></pre>",
            "From: Ops &lt;team&gt;<br />\nSubject: Plan</p>",
            ">their first line<br />\ntheir second line</p>",
        ] {
            assert!(html.contains(want), "missing {want:?}: {html}");
        }
        assert!(
            !html.contains("pre-wrap"),
            "pre-wrap doubles each <br />: {html}"
        );

        let imported = crate::parse::html_to_markdown(
            "<p>Hi Anna,</p><p>Best,<br>Sylvain Hellin<br>Managing Director</p>",
        );
        let html = markdown_to_html(&imported, &default_settings(), None, None);
        assert!(
            html.contains(">Best,<br />\nSylvain Hellin<br />\nManaging Director</p>"),
            "imported signature lost or doubled a break: {html}"
        );
    }

    #[test]
    fn test_markdown_to_html_no_signature() {
        let html = markdown_to_html("Hello", &default_settings(), None, None);
        assert!(html.contains(">Hello</p>"));
        // Should still be valid HTML
        assert!(html.contains("<!DOCTYPE html>"));
        assert!(html.contains("</html>"));
    }

    // -----------------------------------------------------------------------
    // Per-element inline styles (#0118)
    // -----------------------------------------------------------------------

    /// The reported bug: Apple Mail kept the wrapper <div>'s font for the <ul>
    /// and dropped it for every <p>, so the bullets came out a size larger than
    /// the prose. Every block element has to carry the font itself.
    #[test]
    fn a_list_and_the_prose_around_it_carry_the_same_inline_font() {
        let html = markdown_to_html(
            "Intro paragraph:\n\n- first\n- second\n\nClosing paragraph.",
            &default_settings(),
            None,
            None,
        );
        let font = "font-family: Helvetica, Arial, sans-serif; font-size: 16px; line-height: 1.6;";
        for tag in ["<p style=\"", "<ul style=\"", "<li style=\""] {
            assert!(html.contains(tag), "{tag} not stamped: {html}");
        }
        assert_eq!(
            html.matches(font).count(),
            // head <style> body rule + wrapper div + 2 paragraphs + ul + 2 li
            7,
            "font not on every block element: {html}"
        );
    }

    /// pulldown-cmark puts `text-align` on aligned table cells. Stamping must
    /// extend that attribute, not replace it, and the original declaration has to
    /// stay last so it still wins.
    #[test]
    fn stamping_extends_an_existing_style_attribute_instead_of_dropping_it() {
        let md = "| A | B |\n|---:|:--|\n| 1 | 2 |";
        let html = markdown_to_html(md, &default_settings(), None, None);
        assert!(
            html.contains(
                "<th style=\"font-family: Helvetica, Arial, sans-serif; font-size: 16px; \
                 line-height: 1.6; color: #000; text-align: right\">"
            ),
            "alignment lost or reordered: {html}"
        );
    }

    /// A code block must keep the client's monospace family; it takes only the
    /// metrics from the style block.
    #[test]
    fn code_keeps_its_monospace_family() {
        let html = markdown_to_html("```\nfn main() {}\n```", &default_settings(), None, None);
        assert!(
            html.contains("<pre style=\"font-size: 16px; line-height: 1.6;\">"),
            "pre not stamped with metrics only: {html}"
        );
        assert!(
            !html.contains("<pre style=\"font-family"),
            "pre must not inherit the body font family: {html}"
        );
    }

    /// The sender's own styling in a quoted reply is not ours to rewrite.
    #[test]
    fn the_quoted_original_is_passed_through_unstamped() {
        let quoted = "<p style=\"color:#666\">On Mon, someone wrote:</p>\n<p>Their words.</p>";
        let html = markdown_to_html(
            "My reply.\n\n{{SIGNATURE}}",
            &default_settings(),
            None,
            Some(quoted),
        );
        assert!(
            html.contains(quoted),
            "quoted section was rewritten: {html}"
        );
    }

    #[test]
    fn test_markdown_to_html_code_block() {
        let md = "```rust\nfn main() {}\n```";
        let html = markdown_to_html(md, &default_settings(), None, None);
        assert!(html.contains("<code"));
        assert!(html.contains("fn main()"));
    }

    #[test]
    fn test_markdown_to_html_with_quoted_html_replaces_blockquotes() {
        let md = "Reply\n\nsig\n\n{{SIGNATURE}}\n\n> original";
        let quoted = "<p>Original HTML</p>";
        let html = markdown_to_html(md, &default_settings(), None, Some(quoted));
        // When quoted_html is provided, it should be used instead of markdown blockquotes
        assert!(html.contains("Original HTML"));
        assert!(html.contains("sig"));
    }

    /// The name a Graph recipient carries is the display name as a reader
    /// sees it: its quotes dropped and its escapes opened, so a name typed
    /// with an escaped quote (PERSO-425) or a `<` inside its quotes reaches
    /// Graph as the person's name.
    #[test]
    fn a_graph_recipient_name_is_unquoted_and_unescaped() {
        assert_eq!(
            parse_name_address(r#""Omar \"O.\" Haddadin" <go57hes@mytum.de>"#),
            (
                r#"Omar "O." Haddadin"#.to_string(),
                "go57hes@mytum.de".to_string()
            )
        );
        assert_eq!(
            parse_name_address(r#""Haddadin, Omar" <go57hes@mytum.de>"#),
            ("Haddadin, Omar".to_string(), "go57hes@mytum.de".to_string())
        );
        assert_eq!(
            parse_name_address(r#""a<b" <kim@example.com>"#),
            ("a<b".to_string(), "kim@example.com".to_string())
        );
        assert_eq!(
            parse_name_address("kim@example.com"),
            (String::new(), "kim@example.com".to_string())
        );
    }

    /// A name that no one quoted string encloses keeps its quotes: the value
    /// YAML decodes from `to: "Omar \"O.\" Haddadin <omar@example.com>"`
    /// reaches Graph with the name the MIME path also sends.
    #[test]
    fn a_graph_recipient_name_with_interior_quotes_keeps_them() {
        assert_eq!(
            parse_name_address(r#"Omar "O." Haddadin <omar@example.com>"#),
            (
                r#"Omar "O." Haddadin"#.to_string(),
                "omar@example.com".to_string()
            )
        );
        assert_eq!(
            parse_name_address(r#""O." Haddadin <omar@example.com>"#),
            (
                r#""O." Haddadin"#.to_string(),
                "omar@example.com".to_string()
            )
        );
    }
}

/// Build the `multipart/alternative` for an iMIP invite: `text/plain`,
/// `text/html`, and the inline `text/calendar; method=REQUEST; charset=UTF-8`
/// part carrying the `VEVENT`. This inline calendar part is the contract
/// (`.agents/plans/calendar-invites.md`, §2) — Outlook and Gmail render it as an
/// actionable Accept / Tentative / Decline invite.
///
/// The part's `method` is the calendar's own `METHOD` (RFC 6047 §2.4 has the
/// two agree), so an organizer's cancellation goes out as
/// `method=CANCEL` through the same tree (PERSO-204).
fn build_invite_alternative(plain: &str, html: String, ics: &str) -> MultiPart {
    let calendar_ct: ContentType =
        format!("text/calendar; method={}; charset=UTF-8", itip_method(ics))
            .parse()
            .expect("a calendar content-type over an ASCII token");
    MultiPart::alternative()
        .singlepart(
            SinglePart::builder()
                .header(ContentType::TEXT_PLAIN)
                .body(plain.to_string()),
        )
        .singlepart(
            SinglePart::builder()
                .header(ContentType::TEXT_HTML)
                .body(html),
        )
        .singlepart(
            SinglePart::builder()
                .header(calendar_ct)
                .body(ics.to_string()),
        )
}

/// The `METHOD` of an iTIP calendar's text, upper-cased; `REQUEST` when it
/// names none or one that is not a plain token.
fn itip_method(ics: &str) -> String {
    ics.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("METHOD")
                .then_some(value.trim())
        })
        .filter(|method| {
            !method.is_empty()
                && method
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
        .map_or_else(|| "REQUEST".to_string(), str::to_uppercase)
}

/// Build the optional `application/ics; name="invite.ics"` attachment carrying
/// the same `.ics` bytes as the inline part. Optional hardening (design §2):
/// ship it in v1, drop it if live testing shows duplicate rendering.
fn build_ics_attachment(ics: &str) -> SinglePart {
    let ct: ContentType = "application/ics; name=\"invite.ics\""
        .parse()
        .expect("static ics attachment content-type");
    Attachment::new("invite.ics".to_string()).body(ics.to_string(), ct)
}

/// Assemble the full iMIP invite body:
///
/// ```text
/// multipart/mixed
/// ├── multipart/alternative
/// │   ├── text/plain
/// │   ├── text/html
/// │   └── text/calendar; method=REQUEST; charset=UTF-8   (the contract)
/// └── application/ics; name="invite.ics"                 (optional hardening)
/// ```
///
/// Shared by the live send path and the round-trip integration test so both
/// exercise the identical MIME shape. File attachments (if any) are appended by
/// the caller after this base.
pub fn build_invite_mime_body(plain: &str, html: String, ics: &str) -> MultiPart {
    MultiPart::mixed()
        .multipart(build_invite_alternative(plain, html, ics))
        .singlepart(build_ics_attachment(ics))
}

/// Connect to the SMTP server `smtp_config` names, authenticate and hang up,
/// sending nothing: the connection test `config.probe` runs for a wizard
/// before an account is written. The transport is [`build_smtp_transport`]'s,
/// so the test applies the policy a submission would.
pub async fn test_smtp_connection(smtp_config: &SmtpConfig) -> Result<()> {
    let transport = build_smtp_transport(smtp_config)?;
    let reached = transport
        .test_connection()
        .await
        .map_err(|e| anyhow!("{}", words::smtp_words(&e)))?;
    if reached {
        Ok(())
    } else {
        Err(anyhow!(
            "{}:{} did not accept the connection",
            smtp_config.host,
            smtp_config.port
        ))
    }
}

/// Build the SMTP transport (implicit TLS on :465, STARTTLS otherwise),
/// logging in with the account's password and honouring its
/// `accept_invalid_certs` opt-in. The single transport builder behind [`submit`], so every SMTP
/// submission applies identical transport policy.
fn build_smtp_transport(smtp_config: &SmtpConfig) -> Result<AsyncSmtpTransport<Tokio1Executor>> {
    build_smtp_transport_with(smtp_config, SMTP_CONNECT_TIMEOUT)
}

/// How long the TCP connect of an SMTP transport may take, per address the
/// host resolves to, before it is given up on, as the IMAP connect's 30 s.
///
/// lettre's transport `timeout` bounds only that: each resolved address's
/// connect, after the DNS lookup and before the greeting, TLS, EHLO and AUTH,
/// none of which it bounds. It defaults to 60 s, the login deadline of the
/// gate ([`crate::login_gate::LOGIN_DEADLINE`]), which starts before the
/// lookup and so outran it: a black-holed connect counted as an unanswered
/// login, a step of a refused password's hold, though nothing reached the
/// server (PERSO-296). At 30 s the connect fails first, as an error the gate
/// does not count, on a host with one address.
const SMTP_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// [`build_smtp_transport`] with its connect timeout handed in, so a test
/// need not wait it out.
fn build_smtp_transport_with(
    smtp_config: &SmtpConfig,
    connect_timeout: std::time::Duration,
) -> Result<AsyncSmtpTransport<Tokio1Executor>> {
    if smtp_config.accept_invalid_certs {
        crate::config::ensure_invalid_certs_allowed(&smtp_config.host)?;
    }
    let creds = Credentials::new(smtp_config.username.clone(), smtp_config.password.clone());

    let mailer: AsyncSmtpTransport<Tokio1Executor> = if smtp_config.port == 465 {
        // Implicit TLS (SMTPS)
        let mut transport = AsyncSmtpTransport::<Tokio1Executor>::relay(&smtp_config.host)?;
        if smtp_config.accept_invalid_certs {
            let tls_params =
                lettre::transport::smtp::client::TlsParameters::builder(smtp_config.host.clone())
                    .dangerous_accept_invalid_certs(true)
                    .build()?;
            transport = transport.tls(lettre::transport::smtp::client::Tls::Wrapper(tls_params));
        }
        transport
            .port(smtp_config.port)
            .timeout(Some(connect_timeout))
            .credentials(creds)
            .build()
    } else {
        // STARTTLS
        let mut transport =
            AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&smtp_config.host)?;
        if smtp_config.accept_invalid_certs {
            let tls_params =
                lettre::transport::smtp::client::TlsParameters::builder(smtp_config.host.clone())
                    .dangerous_accept_invalid_certs(true)
                    .build()?;
            transport = transport.tls(lettre::transport::smtp::client::Tls::Required(tls_params));
        }
        transport
            .port(smtp_config.port)
            .timeout(Some(connect_timeout))
            .credentials(creds)
            .build()
    };
    Ok(mailer)
}

/// Build the `multipart/alternative` body of an iMIP RSVP `REPLY` (#0029):
/// a minimal `text/plain` human note plus the inline
/// `text/calendar; method=REPLY; charset=UTF-8` part carrying the responding
/// `ATTENDEE`'s `PARTSTAT`. No `text/html` and no `.ics` attachment: a REPLY
/// is machine-consumed by the organizer's client, so the alternative stays
/// lean (mirrors what Gmail/Outlook emit).
pub fn build_reply_mime_body(plain: &str, ics: &str) -> MultiPart {
    let calendar_ct: ContentType = "text/calendar; method=REPLY; charset=UTF-8"
        .parse()
        .expect("static calendar content-type");
    MultiPart::alternative()
        .singlepart(
            SinglePart::builder()
                .header(ContentType::TEXT_PLAIN)
                .body(plain.to_string()),
        )
        .singlepart(
            SinglePart::builder()
                .header(calendar_ct)
                .body(ics.to_string()),
        )
}

/// Send an iMIP RSVP `REPLY` to a received invitation's `ORGANIZER`.
///
/// `from` is the responding account's primary address (also the REPLY
/// `ATTENDEE`); `organizer` is the single recipient. `reply_ics` is the
/// `METHOD:REPLY` payload from [`crate::invite::build_reply_ics`]. `subject`
/// follows the Outlook convention (`Accepted:`/`Tentative:`/`Declined: <summary>`).
/// `request_message_id` is the invitation mail's `Message-ID`, which the reply
/// names in `In-Reply-To` and `References`, as Outlook's own reply does.
/// `Content-Class: urn:content-classes:calendarmessage` marks the message as
/// a meeting message for Exchange.
/// The reply is built here by [`prepare_rsvp`] and submitted through the
/// durable outbox by [`PreparedRsvp::submit`], like any other outgoing message.
pub fn build_reply_message(
    from: &str,
    organizer: &str,
    subject: &str,
    plain_body: &str,
    reply_ics: &str,
    request_message_id: &str,
) -> Result<BuiltMessage> {
    // Normalised once and carried on the built message, the twin of what
    // `build_draft_message` does: `submit` parses `BuiltMessage::from` to
    // derive `MAIL FROM`, so a raw `Doe, Jane <j@x.com>` stored here would
    // pass the build and then fail every submission it would ever get
    // (#0063 review).
    let normalized_from = normalize_address_for_smtp(from);
    let from_mailbox: Mailbox = normalized_from
        .parse()
        .context("Invalid 'from' address for RSVP reply")?;
    let organizer_mailbox: Mailbox = normalize_address_for_smtp(organizer)
        .parse()
        .context("Invalid ORGANIZER address for RSVP reply")?;

    info!(
        "Building RSVP reply: subject=\"{}\", from={}, to={}",
        subject, from, organizer
    );

    let mut builder = Message::builder()
        .from(from_mailbox.clone())
        .to(organizer_mailbox.clone())
        .subject(subject)
        .message_id(None)
        .raw_header(lettre::message::header::HeaderValue::new(
            lettre::message::header::HeaderName::new_from_ascii_str("Content-Class"),
            "urn:content-classes:calendarmessage".to_string(),
        ));
    if let Some(parent) = bracketed_message_id(request_message_id) {
        builder = builder.in_reply_to(parent.clone()).references(parent);
    }
    let message = builder
        .multipart(build_reply_mime_body(plain_body, reply_ics))
        .context("Failed to build RSVP reply message")?;

    let raw_message = message.formatted();
    Ok(BuiltMessage {
        message_id: message_id_of(&raw_message),
        raw: raw_message,
        recipients: vec![(organizer.to_string(), RecipientRole::To)],
        from: normalized_from,
        draft_hash: None,
        // An RSVP is built from an invitation, not from a draft file, and
        // there is no second copy of it to press send on.
        draft_key: None,
        server_copy: None,
    })
}

/// Outcome of an RSVP send, carried back to the caller so it can surface a
/// status line. The Sent copy is the outbox's business, not the caller's.
pub struct RsvpOutcome {
    /// Where the reply's outbox row ended up, or `None` when the store could
    /// not be opened and the reply was submitted without a durable record.
    pub outbox_state: Option<crate::outbox::OutboxState>,
    pub send_result: SendResult,
    pub raw_message: Vec<u8>,
    pub message_id: Option<String>,
    /// The `ORGANIZER` the reply was sent to.
    pub organizer: String,
    /// The Outlook-convention subject used (`Accepted: <summary>` etc.).
    pub subject: String,
    /// How many contacts the account's index holds after the reply went out
    /// and its organizer was counted, `None` when no index was written; the
    /// daemon announces a written one as `contact.changed` (PERSO-237).
    pub contacts: Option<usize>,
}

/// An attendee's RSVP reply to a received invite (#0029), built and not yet
/// submitted, so `calendar.rsvp` can observe its cancel token between the
/// build and [`PreparedRsvp::submit`]. Dropping it sends nothing.
///
/// Nothing local is flipped after the submission, and there is nothing to
/// flip: the reply goes out through the durable outbox, which appends it to
/// the server Sent mailbox and ingests that copy into the store during the
/// send, so our own `PARTSTAT` is derived from that row the next time an
/// invite is rendered (#0038 scope item 6, `crate::reconcile::own_rsvp`).
pub struct PreparedRsvp {
    built: BuiltMessage,
    organizer: String,
    subject: String,
}

/// Build the `METHOD:REPLY` from the invitation's own iMIP payload `ics` (the
/// source of truth for `UID`/`SEQUENCE`, never rewritten), carrying the
/// account's `PARTSTAT`, and the message that takes it to the `ORGANIZER`. A
/// `comment` (`event.respond`, PERSO-200) follows the reply's one-line body
/// after a blank line; the payload carries no `COMMENT` property, which not
/// every organizer's client shows.
///
/// `account_address` may carry a display name (`Jane Doe <jane@x.com>`), the
/// fallback `CN` of the reply's `ATTENDEE`; `request_message_id` is the
/// invitation mail's `Message-ID`, which the reply threads under (none when
/// blank).
pub fn prepare_rsvp(
    ics: &[u8],
    account_address: &str,
    rsvp: crate::invite::Rsvp,
    comment: Option<&str>,
    request_message_id: &str,
) -> Result<PreparedRsvp> {
    let display_name = mailparse::addrparse(account_address)
        .ok()
        .and_then(|addrs| match addrs.first() {
            Some(mailparse::MailAddr::Single(info)) => info.display_name.clone(),
            _ => None,
        });
    let account_address = crate::parse::extract_email_address(account_address);
    if account_address.is_empty() {
        return Err(anyhow!("Account has no usable address to RSVP as"));
    }

    let ctx = crate::invite::reply_context_from_ics(ics)?;
    let reply_ics =
        crate::invite::build_reply_ics(&ctx, &account_address, display_name.as_deref(), rsvp)?;

    let summary = ctx.summary.as_deref().unwrap_or("(no subject)");
    let subject = format!("{}: {}", rsvp.subject_verb(), summary);
    let mut plain_body = format!("{}: {}", rsvp.body_verb(), summary);
    if let Some(comment) = comment.map(str::trim).filter(|c| !c.is_empty()) {
        plain_body.push_str("\n\n");
        plain_body.push_str(comment);
    }

    let built = build_reply_message(
        &account_address,
        &ctx.organizer,
        &subject,
        &plain_body,
        &reply_ics,
        request_message_id,
    )?;

    Ok(PreparedRsvp {
        built,
        organizer: ctx.organizer,
        subject,
    })
}

impl PreparedRsvp {
    /// The durable submission: the commit point of an RSVP.
    pub async fn submit(
        self,
        account_config: &crate::config::AccountConfig,
        smtp_config: &SmtpConfig,
    ) -> Result<RsvpOutcome> {
        let PreparedRsvp {
            built,
            organizer,
            subject,
        } = self;
        let report = send_durably(&built, account_config, smtp_config).await?;
        // A reply is a send like any other: the organizer is counted now,
        // not at the next sync's merge (PERSO-237).
        let contacts = report
            .send_result
            .any_succeeded()
            .then(|| crate::contacts::hooks::bump_owed_sends(account_config))
            .flatten();
        Ok(RsvpOutcome {
            contacts,
            outbox_state: report.state,
            send_result: report.send_result,
            raw_message: built.raw,
            message_id: Some(built.message_id),
            organizer,
            subject,
        })
    }
}

// ---------------------------------------------------------------------------
// The durable send path (#0037 item 5)
// ---------------------------------------------------------------------------

/// What one durable send did, end to end.
pub struct SendReport {
    /// The SMTP (or Graph) result, per recipient.
    pub send_result: SendResult,
    /// Where the outbox row ended up. `None` when the store could not be
    /// opened at all, in which case the message was still submitted but has no
    /// durable record.
    pub state: Option<crate::outbox::OutboxState>,
    /// The outbox row id, for a status line or a later retry.
    pub row_id: Option<i64>,
}

impl SendReport {
    /// The report of the send that left `row`, as the row records it.
    pub(crate) fn of_row(row: &crate::outbox::OutboxRow) -> SendReport {
        let envelope = row.envelope.clone().unwrap_or_default();
        let result = |(address, role): &(String, RecipientRole)| {
            let refusal = envelope
                .rejected
                .iter()
                .find(|(refused, _)| refused.trim().eq_ignore_ascii_case(address.trim()));
            let (verdict, error) = if envelope.is_delivered(address) {
                (RecipientVerdict::Delivered, None)
            } else if let Some((_, reason)) = refusal {
                (RecipientVerdict::Rejected, Some(reason.clone()))
            } else if envelope.is_unsent(address) {
                (RecipientVerdict::Unreached, row.last_error.clone())
            } else if row.submission_started_at.is_none() {
                (RecipientVerdict::Retryable, row.last_error.clone())
            } else {
                (RecipientVerdict::Unknown, row.last_error.clone())
            };
            RecipientResult {
                address: address.clone(),
                role: *role,
                success: verdict == RecipientVerdict::Delivered,
                error,
                verdict,
            }
        };
        SendReport {
            send_result: SendResult {
                results: envelope.recipients.iter().map(result).collect(),
            },
            state: Some(row.state),
            row_id: Some(row.id),
        }
    }

    /// One honest line about where the message actually is, for `mp draft send` and
    /// the TUI status bar.
    pub fn status_line(&self) -> String {
        use crate::outbox::OutboxState;
        // A message some recipients never got is the one thing worth saying
        // before where the copy is (#0063): the outbox row keeps the detail.
        if !self.send_result.failed().is_empty() && self.send_result.any_succeeded() {
            return "partly delivered, see `mp outbox list`".to_string();
        }
        // A Graph send whose delivering request lost its answer stays queued
        // until the outbox has asked the mailbox whether it went out (#0063).
        if self.state == Some(OutboxState::PendingSend)
            && self
                .send_result
                .results
                .iter()
                .any(|r| r.verdict == RecipientVerdict::Unknown)
        {
            return "submitted, not yet confirmed (see `mp outbox list`)".to_string();
        }
        // A send that never reached the server waits in the outbox, which
        // sends it again on its own for a day (PERSO-330).
        if self.state == Some(OutboxState::PendingSend)
            && self
                .send_result
                .results
                .iter()
                .any(|r| r.verdict == RecipientVerdict::Unreached)
        {
            return "not sent yet, the outbox retries it (see `mp outbox list`)".to_string();
        }
        match self.state {
            Some(OutboxState::Done) => "sent + saved".to_string(),
            Some(OutboxState::SentPendingAppend) => "sent + append pending".to_string(),
            Some(OutboxState::Failed) => "failed (see the outbox)".to_string(),
            Some(OutboxState::PendingSend) => "queued, not sent".to_string(),
            None => {
                if self.send_result.any_succeeded() {
                    "sent (no local record)".to_string()
                } else {
                    "not sent".to_string()
                }
            }
        }
    }
}

/// The server folder `account`'s sent copies are APPENDed to
/// ([`sent_folder`]); `None` when the server files its own copy (Gmail,
/// Graph, Proton) or the user said `save_to_sent = "never"`.
fn sent_target(
    store: &crate::store::Store,
    account: &crate::config::AccountConfig,
) -> Option<String> {
    crate::config::appends_to_sent(account).then(|| sent_folder(store, account))
}

/// The Sent folder the config names, else the one the server marks `\Sent`
/// (#0141), else the literal `Sent`.
fn sent_folder(store: &crate::store::Store, account: &crate::config::AccountConfig) -> String {
    crate::catalogue::Catalogue::from_store(store, account)
        .role(crate::catalogue::FolderRole::Sent)
        .map(|folder| folder.server.clone())
        .unwrap_or_else(|| crate::config::resolve_sent_mailbox(account))
}

/// The server folder a message `account` sends nobody is APPENDed to: its
/// Sent folder ([`sent_folder`]) on every IMAP account, a server that files
/// its own copies of what it submits (Gmail, Proton) included, since
/// nothing is submitted for it to file; `None` on a Graph account, which
/// has no IMAP, and when the user said `save_to_sent = "never"` (PERSO-389).
fn unsent_target(
    store: &crate::store::Store,
    account: &crate::config::AccountConfig,
) -> Option<String> {
    let filed = account.auth_method != crate::config::AuthMethod::Graph
        && account.save_to_sent != crate::config::SaveToSent::Never;
    filed.then(|| sent_folder(store, account))
}

/// File `built` in `account`'s Sent folder without submitting it to
/// anyone: the cancellation of an invitation that names nobody but its
/// organizer (PERSO-389). The local copy is filed before this returns,
/// and its outbox row keeps it through a store rebuild
/// ([`crate::outbox::file_unsent`]); the server's copy, when the account
/// keeps one ([`unsent_target`]), is APPENDed by the drain this runs, or
/// by a later one when the server cannot take it now.
pub async fn file_without_sending(
    account: &crate::config::AccountConfig,
    built: &BuiltMessage,
) -> Result<()> {
    let store = crate::store::Store::open_account(&account.name)?;
    let blobs = crate::store::BlobStore::for_account(&account.name);
    let target = unsent_target(&store, account);
    crate::outbox::file_unsent(
        &store,
        &blobs,
        &account.name,
        target.as_deref(),
        &built.message_id,
        &built.raw,
        &built.from,
    )?;
    if target.is_some() {
        drain_account(&store, &blobs, account).await;
    }
    Ok(())
}

/// A submission in flight: the outbox row exists, SMTP has not run yet.
///
/// Held by the caller across the submission so the Graph path and the SMTP
/// path share one state machine. See [`crate::outbox`] for the invariants.
pub struct DurableSend {
    store: crate::store::Store,
    blobs: crate::store::BlobStore,
    account: crate::config::AccountConfig,
    row_id: i64,
}

impl DurableSend {
    /// Commit the raw bytes and the `pending_send` row. Must be called before
    /// the message is submitted.
    pub fn begin(account: &crate::config::AccountConfig, built: &BuiltMessage) -> Result<Self> {
        let store = crate::store::Store::open_account(&account.name)?;
        let blobs = crate::store::BlobStore::for_account(&account.name);
        // `None` when the server files its own copy: the row then goes
        // straight from `pending_send` to `done` on a 250, with no APPEND ever.
        let target = sent_target(&store, account);
        let row_id = crate::outbox::enqueue(
            &store,
            &blobs,
            &account.name,
            target.as_deref(),
            &built.message_id,
            &built.raw,
            &crate::outbox::Envelope {
                from: built.from.clone(),
                recipients: built.recipients.clone(),
                draft_key: built.draft_key.clone(),
                draft_hash: built.draft_hash.clone(),
                // The draft's server copy, which the row's transition out of
                // `pending_send` queues the delete of once every recipient
                // has the message (#0143).
                draft_copy: built
                    .server_copy
                    .clone()
                    .filter(|_| crate::draft_mirror::mirror_enabled(account))
                    .map(|message_id| {
                        (
                            crate::draft_mirror::drafts_mailbox(&store, account),
                            message_id,
                        )
                    }),
                ..Default::default()
            },
        )?;
        Ok(Self {
            store,
            blobs,
            account: account.clone(),
            row_id,
        })
    }

    pub fn row_id(&self) -> i64 {
        self.row_id
    }

    /// Take this row's [`crate::outbox::LiveSubmission`] slot, held until the
    /// send has recorded its verdict.
    ///
    /// The row was enqueued by this very send, so the slot is only ever held
    /// already by a resume in this process that picked the fresh row up in
    /// between; that resume submits it, and this send must not.
    fn claim_live(&self) -> Result<crate::outbox::LiveSubmission> {
        crate::outbox::LiveSubmission::claim(&self.store, self.row_id).ok_or_else(|| {
            anyhow::Error::new(crate::outbox::AlreadyInFlight(format!(
                "outbox row {} is already being submitted by a resume; it goes out from there",
                self.row_id
            )))
        })
    }

    /// Commit "the transport is about to be entered" for this row.
    ///
    /// Called immediately before the submission, and never batched with
    /// anything else: the marker is what tells a later resume whether a
    /// `pending_send` row it finds was ever attempted (see
    /// [`crate::outbox::sweep_pending_sends`]). An error means the submission
    /// must not run (#0063 review): a message sent without its marker looks
    /// to the resume like one never sent, and a crash before its verdict is
    /// recorded would have the resume send it a second time.
    pub fn mark_started(&self) -> Result<()> {
        crate::outbox::mark_submission_started(&self.store, self.row_id).map_err(|e| {
            error!(
                "[outbox] could not mark row {} as entering submission: {e:#}",
                self.row_id
            );
            e
        })
    }

    /// Record what the submission did, committing the transition immediately.
    pub fn record(
        &self,
        outcome: &crate::outbox::SubmitOutcome,
    ) -> Result<crate::outbox::OutboxState> {
        crate::outbox::record_submission(&self.store, &self.blobs, self.row_id, outcome)
    }

    /// Drive the outstanding APPENDs for this account, this row included, and
    /// report where this row ended up.
    ///
    /// A row that cannot be appended now stays `sent_pending_append` and is
    /// picked up by the next startup or sync tick; the message is already on
    /// the server either way.
    pub async fn settle(&self) -> Result<crate::outbox::OutboxState> {
        drain_account(&self.store, &self.blobs, &self.account).await;
        Ok(crate::outbox::load(&self.store, self.row_id)?
            .map(|row| row.state)
            .unwrap_or(crate::outbox::OutboxState::Done))
    }
}

/// Build, commit, submit over SMTP, record, append: the whole durable path for
/// an already-built message.
pub async fn send_durably(
    built: &BuiltMessage,
    account: &crate::config::AccountConfig,
    smtp_config: &SmtpConfig,
) -> Result<SendReport> {
    send_durably_via(built, account, smtp_config, &RealSmtp).await
}

/// [`send_durably`] through `smtp`.
async fn send_durably_via<S: SmtpSubmit>(
    built: &BuiltMessage,
    account: &crate::config::AccountConfig,
    smtp_config: &SmtpConfig,
    smtp: &S,
) -> Result<SendReport> {
    let durable = begin_durably(account, built)?;
    let report = submit_durably(&account.name, durable, built, smtp_config, smtp).await?;
    owe_rowless_send(account, built, &report);
    Ok(report)
}

/// What a send that went out with no outbox row owes the contacts index
/// (PERSO-237).
///
/// The outbox observes every send it finishes as it stores the Sent copy
/// ([`crate::outbox::ingest_sent_copy`]), but a send whose row could not be
/// committed has neither row nor stored copy, so it owes its recipients
/// itself: the From, To and Cc of its headers and the Bcc of its envelope,
/// in one unnumbered observation the next merge numbers and counts, as it
/// counts the outbox's Bcc recipients. A send that reached no one owes
/// nothing.
fn owe_rowless_send(
    account: &crate::config::AccountConfig,
    built: &BuiltMessage,
    report: &SendReport,
) {
    if report.row_id.is_some() || !report.send_result.any_succeeded() {
        return;
    }
    let of_role = |wanted: RecipientRole| {
        let list: Vec<&str> = built
            .recipients
            .iter()
            .filter(|(_, role)| *role == wanted)
            .map(|(address, _)| address.as_str())
            .collect();
        (!list.is_empty()).then(|| list.join(", "))
    };
    let now = || chrono::Utc::now().to_rfc3339();
    let (from, to, cc, date) = match crate::parse::parse_rfc822_to_fetched_email(&built.raw) {
        Some(email) => (email.from, email.to, email.cc, email.date),
        None => (
            built.from.clone(),
            of_role(RecipientRole::To).unwrap_or_default(),
            of_role(RecipientRole::Cc),
            now(),
        ),
    };
    let observation = crate::sync::FreshObservation {
        sequence: 0,
        role: crate::types::MailboxRole::Sent,
        from,
        to,
        cc,
        bcc: of_role(RecipientRole::Bcc),
        date: if date.trim().is_empty() { now() } else { date },
    };
    crate::contacts::window::owe(
        &crate::config::account_dir(&account.name),
        vec![crate::contacts::window::Owed::Unstored(observation)],
    );
}

/// The SMTP submission of one built message, behind a trait so the durable
/// path and the resume are tested against a counting fake rather than a
/// server.
pub(crate) trait SmtpSubmit {
    fn submit(
        &self,
        built: &BuiltMessage,
        smtp_config: &SmtpConfig,
    ) -> impl std::future::Future<Output = Result<SendResult>>;
}

/// The real SMTP submission, [`submit`].
pub(crate) struct RealSmtp;

impl SmtpSubmit for RealSmtp {
    fn submit(
        &self,
        built: &BuiltMessage,
        smtp_config: &SmtpConfig,
    ) -> impl std::future::Future<Output = Result<SendResult>> {
        submit(built, smtp_config)
    }
}

/// Commit the row a send is about to make, or say why the send goes ahead
/// without one (`Ok(None)`) or must not go at all (`Err`).
fn begin_durably(
    account: &crate::config::AccountConfig,
    built: &BuiltMessage,
) -> Result<Option<DurableSend>> {
    match DurableSend::begin(account, built) {
        Ok(d) => Ok(Some(d)),
        // The admission gate is the one queue refusal that must stop the send:
        // sending anyway is precisely the double delivery it exists to prevent.
        Err(e) if crate::outbox::is_already_in_flight(&e) => Err(e),
        // A busy store is the gate not having been consulted yet, not a gate
        // that cannot exist: another process is writing this very outbox, and
        // sending anyway would walk straight past its admission gate. Told to
        // the user as the retryable condition it is (#0063 review).
        Err(e) if crate::outbox::is_store_busy(&e) => {
            Err(e.context("the outbox is busy with another send; try again"))
        }
        Err(e) => {
            // A store that will not open must not stop the user sending mail;
            // it only costs the durability of this one submission.
            error!("[outbox] could not queue the message durably: {e:#}");
            Ok(None)
        }
    }
}

/// Submit over SMTP with the row committed, record what happened, append.
async fn submit_durably<S: SmtpSubmit>(
    account: &str,
    durable: Option<DurableSend>,
    built: &BuiltMessage,
    smtp_config: &SmtpConfig,
    smtp: &S,
) -> Result<SendReport> {
    // Held from before the marker until the verdict is committed, so a drain
    // landing inside the SMTP session leaves the row to this send instead of
    // parking it as a crash leftover (PERSO-280).
    let _live = durable.as_ref().map(DurableSend::claim_live).transpose()?;
    if let Some(durable) = durable.as_ref() {
        if let Err(e) = durable.mark_started() {
            // Nothing entered the transport, so the failure is a clean one:
            // the row stays submittable, under backoff, for the resume.
            let clean = crate::outbox::SubmitOutcome::CleanPreSubmission(format!(
                "the send start could not be recorded: {e:#}"
            ));
            if let Err(e) = durable.record(&clean) {
                error!("[outbox] could not record a pre-submission failure: {e:#}");
            }
            return Err(e.context(
                "nothing was sent: the outbox could not record that the send was starting",
            ));
        }
    }
    let send_result = match smtp.submit(built, smtp_config).await {
        Ok(result) => result,
        Err(e) => {
            // The marker is already committed and nothing entered the
            // transport: everything `submit` can fail on (the envelope sender,
            // the transport itself, a login the server refuses) happens before
            // the message could be accepted. Left as it is, the next resume
            // would read the marker as "died inside the SMTP session" and park
            // a message that was never sent, so the failure is recorded as the
            // clean one it is, which puts the marker back to NULL (#0063); a
            // refused login keeps the row queued with no attempt spent
            // (PERSO-296).
            if let Some(durable) = durable.as_ref() {
                let clean = crate::outbox::classify_submission_error(&e);
                if let Err(e) = durable.record(&clean) {
                    error!("[outbox] could not record a pre-submission failure: {e:#}");
                }
            }
            if crate::login_gate::login_rejected(&e).is_none() {
                return Err(e);
            }
            let detail = crate::login_gate::rejected_detail(
                account,
                mp_protocol::account::RejectedLogin::Smtp,
                None,
            );
            return Err(match durable {
                Some(_) => e.context(format!(
                    "not sent, the message waits in the outbox: {detail}"
                )),
                None => e.context(format!("nothing was sent: {detail}")),
            });
        }
    };

    let Some(durable) = durable else {
        return Ok(SendReport {
            send_result,
            state: None,
            row_id: None,
        });
    };

    let mut state = durable.record(&send_result.submit_outcome())?;
    if state == crate::outbox::OutboxState::SentPendingAppend {
        state = durable.settle().await?;
    }
    Ok(SendReport {
        send_result,
        state: Some(state),
        row_id: Some(durable.row_id()),
    })
}

/// The durable path for a Microsoft Graph submission (PERSO-144, #0063).
///
/// The row is committed before the first request, as for SMTP, and
/// [`graph_submit::submit`] writes its progress to it: the draft it created,
/// and the marker immediately before the request that delivers. Graph files
/// its own copy in Sent Items, so with `save_to_sent = "auto"` the row never
/// carries a target mailbox and goes straight from `pending_send` to `done`.
///
/// A delivering request that lost its answer commits nothing: the row stays
/// `pending_send` with its marker, and the next resume asks the mailbox
/// ([`graph_submit::resume_rows`]).
pub async fn send_durably_graph<A: graph_submit::GraphSendApi>(
    built: &BuiltMessage,
    account: &crate::config::AccountConfig,
    plan: graph_submit::GraphPlan,
    api: &A,
) -> Result<SendReport> {
    let durable = match DurableSend::begin(account, built) {
        Ok(d) => Some(d),
        Err(e) if crate::outbox::is_already_in_flight(&e) => return Err(e),
        // As in `send_durably`: busy is retryable, not a bypass.
        Err(e) if crate::outbox::is_store_busy(&e) => {
            return Err(e.context("the outbox is busy with another send; try again"));
        }
        Err(e) => {
            error!("[outbox] could not queue the message durably: {e:#}");
            None
        }
    };

    // As in `submit_durably`: held until the verdict is committed, so the
    // resume leaves a row this send is still working on alone (PERSO-280).
    let _live = durable.as_ref().map(DurableSend::claim_live).transpose()?;
    let outcome =
        graph_submit::submit(durable.as_ref().map(|d| (&d.store, d.row_id)), plan, api).await;
    let verdict = match &outcome {
        graph_submit::GraphOutcome::Delivered => RecipientVerdict::Delivered,
        graph_submit::GraphOutcome::Clean(_) => RecipientVerdict::Retryable,
        graph_submit::GraphOutcome::Unconfirmed(_) => RecipientVerdict::Unknown,
    };
    let send_result = SendResult {
        results: built
            .recipients
            .iter()
            .map(|(addr, role)| RecipientResult {
                address: addr.clone(),
                role: *role,
                success: outcome == graph_submit::GraphOutcome::Delivered,
                error: outcome.error().map(str::to_string),
                verdict,
            })
            .collect(),
    };

    let Some(durable) = durable else {
        let report = SendReport {
            send_result,
            state: None,
            row_id: None,
        };
        owe_rowless_send(account, built, &report);
        return Ok(report);
    };
    let mut state = match outcome.submit_outcome() {
        Some(transition) => durable.record(&transition)?,
        None => crate::outbox::OutboxState::PendingSend,
    };
    if state == crate::outbox::OutboxState::SentPendingAppend {
        state = durable.settle().await?;
    }
    Ok(SendReport {
        send_result,
        state: Some(state),
        row_id: Some(durable.row_id()),
    })
}

// ---------------------------------------------------------------------------
// One draft, sent (#0058)
// ---------------------------------------------------------------------------

/// Everything one durable send needs that does not come out of the draft.
///
/// `graph` being `Some` is what picks the Graph submission over SMTP, the same
/// test `mp draft send` makes on `AuthMethod::Graph`; `smtp` is what the SMTP path
/// submits through and where its `from` fallback comes from.
pub struct SendContext {
    pub graph: Option<crate::config::GraphConfig>,
    pub smtp: Option<SmtpConfig>,
    pub account: crate::config::AccountConfig,
    pub email_settings: EmailSettings,
    pub signature: Option<String>,
}

impl SendContext {
    /// The address a draft that names no `from:` of its own is sent from.
    ///
    /// The Graph path has no SMTP config to take a fallback from, so it takes
    /// the account's; identical bytes either way (see
    /// [`build_draft_message`]).
    fn default_from(&self) -> Result<&str> {
        match (self.graph.as_ref(), self.smtp.as_ref()) {
            (Some(_), _) => Ok(&self.account.default_from),
            (None, Some(smtp)) => Ok(&smtp.default_from),
            (None, None) => Err(anyhow!("SMTP not configured")),
        }
    }
}

/// The key one draft is admitted under (#0063).
///
/// The frontmatter `id` when there is one, because it survives the rename a
/// send performs and is the same key the drafts index and every
/// `mp://<account>/drafts/<key>` selector use. A file that has none (an
/// agent-written draft the index has not seen yet) falls back to its path,
/// which is the only other thing two sends of the same draft share.
pub fn draft_key(draft: &EmailDraft) -> String {
    match draft.frontmatter.id.as_deref() {
        Some(id) if !id.trim().is_empty() => format!("id:{}", id.trim()),
        _ => format!("path:{}", draft.path.display()),
    }
}

/// The drafts a send is running for in this process.
///
/// The cheap half of the admission gate (#0063): the TUI reaches
/// [`send_draft`] on a background thread per send, and an approved draft under
/// the cursor is by definition also in the approved batch, so the same draft
/// can be sent twice with nothing durable committed yet by either. This is a
/// plain set because the whole question is "is one already running", and the
/// answer has to be given without touching the disk.
///
/// Keyed by account as well as draft, like the durable half
/// ([`crate::outbox::enqueue`] scopes its query to one account): two accounts
/// each holding a hand-written draft with the same frontmatter `id:` are two
/// messages, and refusing the second would be a false positive.
static SENDING: std::sync::LazyLock<std::sync::Mutex<HashSet<(String, String)>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));

/// One draft's slot in [`SENDING`], released when the send returns however it
/// returns.
pub(crate) struct SendAdmission((String, String));

impl SendAdmission {
    /// `None` when a send for this draft is already running on this account.
    pub(crate) fn claim(account: &str, key: &str) -> Option<Self> {
        let slot = (account.to_string(), key.to_string());
        let mut sending = SENDING.lock().unwrap_or_else(|e| e.into_inner());
        sending.insert(slot.clone()).then(|| SendAdmission(slot))
    }

    /// The slot a resume of one outbox row takes: the draft's own, so a
    /// resume and a send of the same draft never run together, and a slot of
    /// the row's own when it came from no draft.
    pub(crate) fn claim_row(account: &str, row: &crate::outbox::OutboxRow) -> Option<Self> {
        let key = row
            .envelope
            .as_ref()
            .and_then(|e| e.draft_key.clone())
            .unwrap_or_else(|| format!("row:{}", row.id));
        Self::claim(account, &key)
    }
}

/// Retire the draft file an outbox row was built from, once a resume has
/// recorded its message as sent (#0063 review).
///
/// The live send retires the file through [`crate::draft::settle_sent_draft`]
/// when its own submission succeeds. A submission the resume completes (an
/// interrupted send, a clean failure resent later, an unconfirmed Graph send
/// found in Sent Items) never reaches that code, and a file left `approved` is
/// one `mp draft send-approved` sends again under a fresh `Message-ID`. The same
/// rule applies here: the file is marked sent once any recipient has the
/// message, and removed once the row is through with every recipient taking
/// it.
///
/// Best effort and logged: the message is out either way, and the admission
/// gate's check of finished rows ([`crate::outbox::refuse_a_finished_draft`])
/// still stands between a file that could not be retired and a second send.
/// Called with the row's send slot held.
pub(crate) fn retire_draft_of_row(
    drafts: &std::path::Path,
    store: &crate::store::Store,
    row_id: i64,
) {
    use crate::outbox::OutboxState;
    let row = match crate::outbox::load(store, row_id) {
        Ok(Some(row)) => row,
        Ok(None) => return,
        Err(e) => {
            warn!("[outbox] could not reload row {row_id} to retire its draft: {e:#}");
            return;
        }
    };
    let Some(envelope) = row.envelope.as_ref() else {
        return;
    };
    let Some(key) = envelope.draft_key.as_deref() else {
        return;
    };
    let finished = matches!(
        row.state,
        OutboxState::Done | OutboxState::SentPendingAppend
    );
    if !finished && envelope.delivered.is_empty() {
        return;
    }
    let draft = match find_draft_by_key(drafts, key) {
        Ok(Some(draft)) => draft,
        Ok(None) => {
            debug!("[outbox] row {row_id}: no draft file under {key} to retire");
            return;
        }
        Err(e) => {
            warn!("[outbox] row {row_id}: could not find its draft {key}: {e:#}");
            return;
        }
    };
    // As the live send does, before the file is marked or retired.
    crate::daemon::notes::draft_sent(&row.account, &draft, &row.message_id);
    // An edit that came while the message was on its way: the file is not the
    // text that was sent, so it is neither retired nor recorded as it.
    if draft_change::keep_edited(&draft.path, envelope.draft_hash.as_deref()) {
        if let Err(e) = crate::outbox::note_draft_kept(store, row_id) {
            warn!("[outbox] could not record that row {row_id} left its draft: {e:#}");
        }
        return;
    }
    crate::voice_snapshot::record_sent(&row.account, &draft, &row.message_id);
    if let Err(e) = crate::draft::mark_draft_sent(&draft, Some(&row.message_id)) {
        warn!(
            "[outbox] row {row_id} was sent but {} could not be marked sent: {e:#}",
            draft.path.display()
        );
        return;
    }
    if !(finished && envelope.rejected.is_empty()) {
        return;
    }
    match crate::draft::retire_draft_files(&draft.path) {
        Ok(Some(_)) => info!(
            "[outbox] row {row_id} was sent on resume; retired its draft {}",
            draft.path.display()
        ),
        Ok(None) => {}
        Err(e) => warn!(
            "[outbox] row {row_id} was sent but {} could not be retired: {e:#}",
            draft.path.display()
        ),
    }
}

/// The draft file in `drafts` a send was admitted under `key`
/// ([`draft_key`]): the file at the path of a `path:` key, else the one file
/// whose frontmatter `id:` matches. `None` when there is none, or when two
/// files claim the id and nothing can say which one was sent.
fn find_draft_by_key(drafts: &std::path::Path, key: &str) -> Result<Option<EmailDraft>> {
    if let Some(path) = key.strip_prefix("path:") {
        let path = std::path::Path::new(path);
        if !path.is_file() {
            return Ok(None);
        }
        return crate::draft::parse_email_draft(path).map(Some);
    }
    let entries = match std::fs::read_dir(drafts) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(anyhow::Error::from(e))
                .with_context(|| format!("reading {}", drafts.display()))
        }
    };
    let mut found: Vec<EmailDraft> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !(path.is_file() && path.extension().is_some_and(|ext| ext == "md")) {
            continue;
        }
        // A file that will not parse is not the one a send was built from.
        if let Ok(draft) = crate::draft::parse_email_draft(&path) {
            if draft_key(&draft) == key {
                found.push(draft);
            }
        }
    }
    if found.len() > 1 {
        warn!(
            "[outbox] {} draft files share {key}; none is retired automatically",
            found.len()
        );
        return Ok(None);
    }
    Ok(found.pop())
}

impl Drop for SendAdmission {
    fn drop(&mut self) {
        let mut sending = SENDING.lock().unwrap_or_else(|e| e.into_inner());
        sending.remove(&self.0);
    }
}

/// What [`send_draft`] did: the durable send, and what became of the file.
pub struct SentDraft {
    /// Where the submission got to, per recipient and in the outbox.
    pub report: SendReport,
    /// The `Message-ID` the build minted, the one the outbox row and the
    /// retired draft record (#0131).
    pub message_id: String,
    /// The bookkeeping error a submission that did go out nevertheless hit
    /// while retiring the draft file. The message is on the server either
    /// way, so this is a line for the caller to word, never a failed send.
    pub settle_error: Option<anyhow::Error>,
    /// How many contacts the account's index holds after the send bumped its
    /// recipients, `None` when no index was written; the daemon announces a
    /// written one as `contact.changed`.
    pub contacts: Option<usize>,
}

/// Parse an address string like `"Name" <addr>` or `addr` into
/// `(name, address)`, the name unquoted and unescaped as a reader sees it
/// ([`crate::parse::mailbox_name_and_address`]); a plain address has no name.
pub(crate) fn parse_name_address(s: &str) -> (String, String) {
    let s = s.trim();
    crate::parse::mailbox_name_and_address(s).unwrap_or_else(|| (String::new(), s.to_string()))
}

/// Parse a frontmatter address field (comma-separated) into `(name, address)`
/// pairs, which is the shape the Graph API takes its recipients in.
fn parse_graph_recipients(field: Option<&str>) -> Vec<(String, String)> {
    match field {
        Some(s) if !s.trim().is_empty() => split_addresses(s)
            .into_iter()
            .map(|a| parse_name_address(&a))
            .collect(),
        _ => Vec::new(),
    }
}

/// The directory a draft's relative `attachments:` entries are anchored to:
/// the draft file's own directory.
///
/// A bare file name has no directory component - `Path::parent` answers
/// `Some("")` for it, not `None` - and only a hand-built `EmailDraft` has one,
/// since every draft the daemon reads comes off a full path. That degenerate
/// case falls back to `.`, which leaves the entry relative exactly as the
/// pre-daemon binary left it.
pub(crate) fn attachment_anchor(draft: &EmailDraft) -> &Path {
    match draft.path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    }
}

/// Expand a draft's `attachments:` frontmatter entries into concrete files.
///
/// Each entry is expanded by [`crate::draft::attachment_entry_files`] over
/// [`crate::draft::resolve_attachment_entry`], the one resolver `mp draft
/// validate`, the send preview, the daemon's `draft.attachments` and the
/// TUI's `o` use too (PERSO-215): trimmed, `~` against the home directory, an
/// absolute path as it is, a relative one against `anchor`. A directory entry
/// contributes every regular file directly inside it (non-recursive, sorted,
/// dotfiles skipped); any other entry contributes itself. A path that is
/// neither a readable directory nor an existing file is passed through, so
/// the later `fs::read` reports the missing path the same way it always has.
/// An entry that is empty after trimming names no file and is an error in
/// the words `mp draft validate` warns with
/// ([`crate::draft::empty_attachment_entry`]): the send refuses the draft,
/// and the drafts mirror's server copy leaves the entry out.
///
/// `anchor` is the draft's own directory ([`attachment_anchor`]), not the
/// process's working directory. Every send runs inside the daemon now, and the
/// daemon is started from wherever the machine happened to start it
/// (`spawn_detached` sets no `current_dir`), so a `cwd`-anchored entry would
/// resolve somewhere nobody chose. No attachment path crosses the wire - the
/// client sends a selector - so the client cannot rewrite the entry either
/// without editing the draft file. The draft's directory is the one location
/// both processes agree on. This is an accepted divergence from the pre-daemon
/// binary, which anchored to the sender's cwd; see ticket #0123 (the CLI
/// cutover) in git history.
///
/// The other visible change is in a failure: a missing `report.pdf` is now
/// reported by its full path.
pub fn resolve_attachment_paths(entries: &[String], anchor: &Path) -> Result<Vec<PathBuf>> {
    let home = crate::config::home_dir();
    let mut paths = Vec::new();
    for entry in entries {
        paths.extend(crate::draft::attachment_entry_files(
            entry,
            anchor,
            home.as_deref(),
        )?);
    }
    Ok(paths)
}

/// Read one attachment file into its `(filename, bytes, content-type)` triple.
fn read_attachment(path: &Path) -> Result<(String, Vec<u8>, String)> {
    let content =
        fs::read(path).with_context(|| format!("Failed to read attachment: {}", path.display()))?;
    let filename = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "attachment".to_string());
    let content_type = mime_guess::from_path(path)
        .first_or_octet_stream()
        .to_string();
    Ok((filename, content, content_type))
}

/// The longest line RFC 5322 allows, CRLF excluded; `7bit` and `8bit` carry
/// no longer one.
const MAX_LINE_OCTETS: usize = 998;

/// One file attachment as a MIME part, `content_type` as [`read_attachment`]
/// guessed it.
///
/// Every type but `message/rfc822` takes lettre's own transfer encoding.
/// RFC 2046 §5.2.1 allows a `message/rfc822` part only `7bit`, `8bit` or
/// `binary`, where lettre would pick quoted-printable or base64 for any line
/// over 76 octets, so that part is labelled by [`rfc822_body`] instead
/// (PERSO-174). A message neither can carry, a line over 998 octets or a NUL,
/// goes as `application/octet-stream` under the same `.eml` name, which a
/// mail client still opens as a message, and the reason is logged. An SMTP
/// server without `8BITMIME` gets an `8bit` part in that same form, swapped in
/// by [`seven_bit_fallback`] when lettre refuses the bytes.
fn attachment_part(filename: String, bytes: Vec<u8>, content_type: &str) -> SinglePart {
    let octet_stream = || {
        "application/octet-stream"
            .parse::<ContentType>()
            .expect("static MIME type")
    };
    if content_type.eq_ignore_ascii_case("message/rfc822") {
        match rfc822_body(bytes) {
            Ok(body) => {
                let message = "message/rfc822"
                    .parse::<ContentType>()
                    .expect("static MIME type");
                return Attachment::new(filename).body(body, message);
            }
            Err((bytes, why)) => {
                warn!(
                    "[send] {filename} goes as application/octet-stream, not message/rfc822: {why}"
                );
                return Attachment::new(filename).body(bytes, octet_stream());
            }
        }
    }
    let parsed = content_type
        .parse::<ContentType>()
        .unwrap_or_else(|_| octet_stream());
    Attachment::new(filename).body(bytes, parsed)
}

/// The body of a `message/rfc822` part: its lines ended by CRLF (a bare LF
/// becomes one), labelled `7bit` when every octet is ASCII and `8bit`
/// otherwise, and never re-encoded, so the forwarded message arrives byte for
/// byte, signatures intact.
///
/// `Err` hands the bytes back with the reason neither label is true of them:
/// a NUL, a bare CR, or a line over [`MAX_LINE_OCTETS`]. `binary` would carry
/// those, but only to a server that offers `BINARYMIME`, which the send path
/// does not ask for.
fn rfc822_body(bytes: Vec<u8>) -> std::result::Result<Body, (Vec<u8>, String)> {
    let mut canonical = Vec::with_capacity(bytes.len() + bytes.len() / 64);
    let mut line = 0usize;
    let mut longest = 0usize;
    for (at, &byte) in bytes.iter().enumerate() {
        match byte {
            b'\0' => return Err((bytes, "it holds a NUL octet".to_string())),
            // The LF that follows writes the CRLF.
            b'\r' if bytes.get(at + 1) == Some(&b'\n') => {}
            b'\r' => return Err((bytes, "it holds a CR outside a line break".to_string())),
            b'\n' => {
                canonical.extend_from_slice(b"\r\n");
                longest = longest.max(line);
                line = 0;
            }
            _ => {
                canonical.push(byte);
                line += 1;
            }
        }
    }
    longest = longest.max(line);
    if longest > MAX_LINE_OCTETS {
        return Err((
            bytes,
            format!("a line is {longest} octets, over the {MAX_LINE_OCTETS} 7bit and 8bit allow"),
        ));
    }
    let encoding = if canonical.is_ascii() {
        ContentTransferEncoding::SevenBit
    } else {
        ContentTransferEncoding::EightBit
    };
    Ok(Body::dangerous_pre_encoded(canonical, encoding))
}

/// `raw` as a server without `8BITMIME` can take it: every `8bit`
/// `message/rfc822` part becomes a base64 `application/octet-stream` part
/// under the same name, the fallback [`attachment_part`] already takes for a
/// message no line limit holds, and every other byte stays where it was, the
/// `Message-ID` included. `None` when `raw` has no such part, which is the
/// only 8-bit content the builder writes.
///
/// It works on the bytes rather than on the draft because a resumed outbox
/// row has only its committed bytes to submit ([`resubmit_row`]).
fn seven_bit_fallback(raw: &[u8]) -> Option<Vec<u8>> {
    fn eight_bit_messages<'a>(
        part: &'a mailparse::ParsedMail<'a>,
        out: &mut Vec<&'a mailparse::ParsedMail<'a>>,
    ) {
        let eight_bit = part
            .headers
            .iter()
            .find(|h| {
                h.get_key()
                    .eq_ignore_ascii_case("Content-Transfer-Encoding")
            })
            .is_some_and(|h| h.get_value().trim().eq_ignore_ascii_case("8bit"));
        if part.ctype.mimetype.eq_ignore_ascii_case("message/rfc822") {
            if eight_bit {
                out.push(part);
            }
            // What the forwarded message holds is its own business.
            return;
        }
        for sub in &part.subparts {
            eight_bit_messages(sub, out);
        }
    }

    let parsed = mailparse::parse_mail(raw).ok()?;
    let mut parts = Vec::new();
    for sub in &parsed.subparts {
        eight_bit_messages(sub, &mut parts);
    }
    if parts.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 3);
    let mut at = 0usize;
    for part in parts {
        let start = part.raw_bytes.as_ptr() as usize - raw.as_ptr() as usize;
        let filename = part
            .get_content_disposition()
            .params
            .get("filename")
            .or_else(|| part.ctype.params.get("name"))
            .cloned()
            .unwrap_or_else(|| "message.eml".to_string());
        // mailparse ends a part with the CRLF that opens the next boundary
        // line: that CRLF is the delimiter's (RFC 2046 5.1.1), not the
        // message's, and lettre writes it again after the new part.
        let delimiter = part.raw_bytes.ends_with(b"\r\n");
        let mut body = part.get_body_raw().ok()?;
        if delimiter && body.ends_with(b"\r\n") {
            body.truncate(body.len() - 2);
        }
        let octet_stream = "application/octet-stream"
            .parse::<ContentType>()
            .expect("static MIME type");
        let mut formatted = Attachment::new(filename)
            .body(body, octet_stream)
            .formatted();
        if !delimiter && formatted.ends_with(b"\r\n") {
            formatted.truncate(formatted.len() - 2);
        }
        out.extend_from_slice(&raw[at..start]);
        out.extend_from_slice(&formatted);
        at = start + part.raw_bytes.len();
    }
    out.extend_from_slice(&raw[at..]);
    Some(out)
}

/// Send one draft: the single orchestration behind `mp draft send`,
/// `mp draft send-approved` and the TUI's send key (#0058).
///
/// The order is the durable one (#0037 item 5): the bytes are built first
/// (which is where the approved-status requirement is enforced, by
/// [`build_draft_message`]), committed to the outbox, submitted over whichever
/// transport `ctx` names, and only then is the draft file touched. A
/// submission that reached at least one recipient rewrites the draft's
/// `status:` to `sent`; one that reached *every* recipient and got an outbox
/// row additionally takes the file out of `drafts/`, see
/// [`crate::draft::settle_sent_draft`]. The sent copy is the outbox's
/// business, not this function's.
///
/// What is left to the caller is what differs between the three: the
/// confirmation prompt, the wording of the status line, the exit code, and the
/// drafts-index refresh (a send-approved run pays for one refresh at the end
/// rather than one per draft).
pub async fn send_draft(draft: &EmailDraft, ctx: &SendContext) -> Result<SentDraft> {
    let key = draft_key(draft);
    let _admission = SendAdmission::claim(&ctx.account.name, &key).ok_or_else(|| {
        anyhow::Error::new(crate::outbox::AlreadyInFlight(
            "this draft is already being sent; it is sent once, not twice".to_string(),
        ))
    })?;
    refuse_a_finished_draft(draft, &ctx.account.name, &key)?;
    let ancestry = reply_ancestry(draft, &ctx.account.name);
    let built = build_draft_message(
        draft,
        ctx.default_from()?,
        &ctx.email_settings,
        ctx.signature.as_deref(),
        None,
        ancestry.as_deref(),
    )?;

    let report = match ctx.graph.as_ref() {
        // Graph files its own copy in Sent Items, so the outbox row never
        // carries a target mailbox; what it buys here is exactly-once
        // durability of the submission. The plan is decided before the row is
        // committed, so a message Graph can never take is refused, not queued.
        Some(graph_config) => {
            let plan = graph_submit::plan(&built)?;
            let client = crate::graph::GraphClient::new_async(graph_config).await?;
            send_durably_graph(&built, &ctx.account, plan, &client).await?
        }
        None => {
            let smtp = ctx
                .smtp
                .as_ref()
                .ok_or_else(|| anyhow!("SMTP not configured"))?;
            send_durably(&built, &ctx.account, smtp).await?
        }
    };

    let mut settle_error = None;
    let mut contacts = None;
    if report.send_result.any_succeeded() {
        // Before the settle, which may retire the file: the voice snapshot
        // records the body this send went out with. Best effort, logged.
        crate::voice_snapshot::record_sent(&ctx.account.name, draft, &built.message_id);
        // The draft's note follows the message into Sent (PERSO-315).
        crate::daemon::notes::draft_sent(&ctx.account.name, draft, &built.message_id);
        if draft_change::keep_edited(&draft.path, built.draft_hash.as_deref()) {
            // Edited while its message was on its way: the file holds a text
            // nobody was sent, so it stays, and the outcome and the row say so.
            if let Err(e) = note_draft_kept(&ctx.account.name, &report) {
                warn!("[outbox] could not record that the edited draft stayed: {e:#}");
            }
            settle_error = Some(anyhow!(crate::outbox::DRAFT_KEPT));
        } else if let Err(e) =
            crate::draft::settle_sent_draft(draft, &report, Some(&built.message_id))
        {
            warn!("Sent but failed to retire {}: {e:#}", draft.path.display());
            settle_error = Some(e);
        }
        // Best-effort, no-op without a contacts cache; the message went out,
        // so the correspondent is worth remembering whether or not the file
        // could be retired. The outbox owes what it observed of the send
        // (PERSO-237): a copy still waiting for its APPEND is owed when the
        // drain stores it, and the next sync's merge takes it then. A send
        // that got no outbox row owes its recipients itself
        // ([`owe_rowless_send`]).
        contacts = crate::contacts::hooks::bump_owed_sends(&ctx.account);
        mark_source_after_send(draft, ctx).await;
    }
    Ok(SentDraft {
        report,
        message_id: built.message_id.clone(),
        settle_error,
        contacts,
    })
}

/// Record on the row of `report` that its draft was edited while it went out
/// ([`crate::outbox::note_draft_kept`]); a send with no row has only its
/// outcome to say so.
fn note_draft_kept(account: &str, report: &SendReport) -> Result<()> {
    let Some(row_id) = report.row_id else {
        return Ok(());
    };
    let store = crate::store::Store::open_account(account)?;
    crate::outbox::note_draft_kept(&store, row_id)
}

/// Refuse a draft whose last submission already went out (#0063 review).
///
/// The second guard behind [`retire_draft_of_row`]: a file that a resumed send
/// could not retire is still `approved`, and the outbox's duplicate check at
/// enqueue sees only rows in flight. A store that will not open costs the
/// guard and nothing else, as it costs [`DurableSend::begin`] its row.
fn refuse_a_finished_draft(draft: &EmailDraft, account: &str, key: &str) -> Result<()> {
    let store = match crate::store::Store::open_account(account) {
        Ok(store) => store,
        Err(e) => {
            debug!("[outbox] no store to check {key} against: {e:#}");
            return Ok(());
        }
    };
    crate::outbox::refuse_a_finished_draft(
        &store,
        account,
        key,
        draft.frontmatter.message_id.as_deref(),
    )
}

/// The `Message-ID` a reply draft answers, read off its `in_reply_to:`
/// (PERSO-137).
///
/// Trimmed and `None` when blank, the same reading [`source_to_flag`] gives
/// the key; a bare id from a hand-edited draft gets the angle brackets the
/// header grammar requires. A forward's `forwarded_from:` is not read: a
/// forward starts a conversation of its own rather than joining its source's.
fn reply_parent_id(draft: &EmailDraft) -> Option<String> {
    bracketed_message_id(draft.frontmatter.in_reply_to.as_deref()?)
}

/// A `Message-ID` in the angle brackets the header grammar requires, from
/// one written with or without them; `None` when blank.
fn bracketed_message_id(id: &str) -> Option<String> {
    let bare = id
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    (!bare.is_empty()).then(|| format!("<{bare}>"))
}

/// The `References` value of a reply: the parent's own ancestry, then the
/// parent, each id once (RFC 5322 section 3.6.4).
fn references_for_reply(parent: &str, parent_references: Option<&str>) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut ids: Vec<String> = parent_references
        .map(crate::ingest::split_message_ids)
        .unwrap_or_default()
        .into_iter()
        .filter(|id| id != parent && seen.insert(id.clone()))
        .collect();
    ids.push(parent.to_string());
    ids.join(" ")
}

/// The ancestry a reply's parent carried, from the store's copy of it
/// (PERSO-137): its `References`, or, when it has none, an `In-Reply-To` that
/// names a single id, the fallback RFC 5322 section 3.6.4 gives.
fn parent_ancestry(in_reply_to: Option<String>, references: Option<String>) -> Option<String> {
    references
        .filter(|refs| !crate::ingest::split_message_ids(refs).is_empty())
        .or_else(|| in_reply_to.filter(|irt| crate::ingest::split_message_ids(irt).len() == 1))
}

/// What [`build_draft_message`] takes as `parent_references` for one draft,
/// looked up in the account's store; `None` for anything but a reply.
///
/// Best effort: a store that cannot be read costs the reply its grandparents
/// in `References`, never the send, and `In-Reply-To` still threads it.
pub fn reply_ancestry(draft: &EmailDraft, account: &str) -> Option<String> {
    let parent = reply_parent_id(draft)?;
    let store = match crate::store::Store::open_account(account) {
        Ok(store) => store,
        Err(e) => {
            warn!("[send] could not open the store to thread the reply to {parent}: {e:#}");
            return None;
        }
    };
    match crate::store::read::threading_headers_of(&store, account, &parent) {
        Ok(found) => found.and_then(|(irt, refs)| parent_ancestry(irt, refs)),
        Err(e) => {
            warn!("[send] could not read the threading headers of {parent}: {e:#}");
            None
        }
    }
}

/// The source a sent draft has something to say about, and which bit it sets:
/// `true` for `\Answered`, `false` for `$Forwarded` (#TKT-0051).
///
/// A draft carries at most one of the two keys, because it was built as a
/// reply or as a forward and never as both; a reply wins if a hand-edited
/// draft names both, since answering is the stronger statement.
fn source_to_flag(draft: &EmailDraft) -> Option<(&str, bool)> {
    let (message_id, answered) = match (
        draft.frontmatter.in_reply_to.as_deref(),
        draft.frontmatter.forwarded_from.as_deref(),
    ) {
        (Some(id), _) => (id.trim(), true),
        (None, Some(id)) => (id.trim(), false),
        (None, None) => return None,
    };
    (!message_id.is_empty()).then_some((message_id, answered))
}

/// Whether a reply draft answers more than one person, which Exchange records
/// as a reply to all rather than a reply (PERSO-171).
///
/// The draft does not remember which command built it, so this reads its
/// recipients: more than one address across To and Cc is a reply to all. A
/// Cc added by hand to a plain reply reads as one too; both verbs show the
/// same replied icon in Outlook, so the cost of a wrong guess is the tooltip.
fn answers_all(draft: &EmailDraft) -> bool {
    let to = parse_graph_recipients(draft.frontmatter.to.as_deref());
    let cc = parse_graph_recipients(draft.frontmatter.cc.as_deref());
    to.len() + cc.len() > 1
}

/// The distinct server mailboxes the local copies of a source live in, in a
/// stable order (#0076).
///
/// One store row per mailbox is one server folder to flag; the same folder
/// twice is one `SELECT`, so the list is deduplicated before it rides the op.
/// The catalogue is read on `store`, the store the flag is written to, never
/// borrowed from the read pool: a pool that stayed busy would leave the
/// configured mailboxes alone to guess the folders the op names.
fn server_mailboxes_of(
    store: &crate::store::Store,
    account: &crate::config::AccountConfig,
    rows: &[crate::store::read::MessageRow],
) -> Vec<String> {
    let catalogue = crate::catalogue::Catalogue::from_store(store, account);
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for row in rows {
        let server_mailbox = catalogue.server_for_key(&row.mailbox);
        if seen.insert(server_mailbox.clone()) {
            out.push(server_mailbox);
        }
    }
    out
}

/// The second status axis, written after the message actually went out
/// (#TKT-0051, moved onto the durable queue by #0076).
///
/// A reply draft carries `in_reply_to:` and a forward carries
/// `forwarded_from:`, both the source's `Message-ID`; this is the one reader
/// of either. The local flag write and the server op's queue row commit in one
/// transaction ([`crate::pending_ops::apply_post_send_flag`]), and that commit
/// is the whole cost on the send path: **no IMAP session is opened here**. The
/// server half is one multi-mailbox op that
/// [`crate::pending_ops::resume_account`] drains over a single session on the
/// next tick or at the next startup.
///
/// Best effort throughout, and that is a durability statement, not a shrug:
/// nothing here may fail, delay or retry a send that already succeeded, so
/// every error is logged and swallowed, and the function returns `()`. The
/// enqueue happens strictly after the delivery and touches no `outbox` row, so
/// the exactly-once submission marker (#0063) is untouched by this path: a
/// message can never be re-sent because its bookkeeping failed. A queue row
/// that can never be written is still self-healed by the sync, which restates
/// every flag the server holds over the whole window.
///
/// A Graph account queues the same op (PERSO-171): its drain writes Outlook's
/// MAPI history properties on the server's copies, and its sync merge
/// (`ingest::apply_graph_flags`) only ever adds a history bit, so a pass can
/// never erase what is written here.
async fn mark_source_after_send(draft: &EmailDraft, ctx: &SendContext) {
    let Some((message_id, answered)) = source_to_flag(draft) else {
        return;
    };

    let store = match crate::store::Store::open_account(&ctx.account.name) {
        Ok(store) => store,
        Err(e) => {
            warn!("[send] could not open the store to flag {message_id}: {e:#}");
            return;
        }
    };
    let rows = match crate::store::read::find_by_message_id(&store, &ctx.account.name, message_id) {
        Ok(rows) => rows,
        Err(e) => {
            warn!("[send] could not look {message_id} up to flag it: {e:#}");
            return;
        }
    };
    if rows.is_empty() {
        debug!("[send] nothing local to flag for {message_id}");
        return;
    }
    // An account with no usable IMAP config has no server half to owe: write
    // the local bit and queue nothing. A Graph account owes one; its op writes
    // every server copy and only carries the folders for the record.
    let server_mailboxes = if ctx.graph.is_some() {
        server_mailboxes_of(&store, &ctx.account, &rows)
    } else if let Err(e) = crate::config::ImapConfig::load(&ctx.account) {
        debug!("[send] no IMAP config to flag {message_id} on the server: {e:#}");
        Vec::new()
    } else {
        server_mailboxes_of(&store, &ctx.account, &rows)
    };

    match crate::pending_ops::apply_post_send_flag(
        &store,
        &ctx.account.name,
        message_id,
        answered,
        answered && answers_all(draft),
        &server_mailboxes,
    ) {
        Ok(outcome) => debug!(
            "[send] flagged {} local row(s) for {message_id}, server op {:?}",
            outcome.rows, outcome.op_id
        ),
        Err(e) => warn!("[send] could not flag {message_id}: {e:#}"),
    }
}

/// Run every outstanding APPEND for one account, best effort.
///
/// Shared by the post-send settle, the startup resume and the sync tick, which
/// is why it drains under the engine lock: three callers on one account is a
/// normal Tuesday, and unguarded drains APPEND the same rows once each
/// (#0116). A drain that is refused the lock reports nothing done, and the
/// holder files its rows: it sweeps again against a clock it re-reads each
/// time, which is what lets it see a row committed after this timestamp was
/// taken.
///
/// Never returns an error: a Sent copy that has to wait for the next tick is
/// not a reason to fail whatever the caller was doing.
pub async fn drain_account(
    store: &crate::store::Store,
    blobs: &crate::store::BlobStore,
    account: &crate::config::AccountConfig,
) -> crate::outbox::DrainResult {
    drain_account_at(store, blobs, account, crate::outbox::unix_now()).await
}

/// [`drain_account`] against a clock of the caller's choosing.
///
/// The clock is what decides whether a row is still in its backoff, so a caller
/// that hands this a future timestamp is saying "now, whatever the backoff
/// says". `mp outbox retry` is that caller and nothing else is: an operator who
/// names one row means now, and the periodic drivers must keep waiting.
pub async fn drain_account_at(
    store: &crate::store::Store,
    blobs: &crate::store::BlobStore,
    account: &crate::config::AccountConfig,
    now: i64,
) -> crate::outbox::DrainResult {
    let counts = match crate::outbox::counts(store, &account.name) {
        Ok(c) => c,
        Err(e) => {
            log::warn!(
                "[outbox] could not read the outbox for {}: {e:#}",
                account.name
            );
            return crate::outbox::DrainResult::default();
        }
    };
    // A discarded row still filing its copy is no row the badge counts, and
    // is one this pass owes an APPEND (PERSO-304).
    if counts.open == 0 && counts.filing == 0 {
        return crate::outbox::DrainResult::default();
    }

    let imap_config = match crate::config::ImapConfig::load(account) {
        Ok(c) => c,
        Err(e) => {
            log::warn!(
                "[outbox] {} has {} row(s) waiting for an APPEND but no usable IMAP config: {e:#}",
                account.name,
                counts.open + counts.filing
            );
            return crate::outbox::DrainResult::default();
        }
    };

    // The session is opened on first use, so a drain that is refused the lock
    // costs no server traffic.
    let mut mailbox = crate::imap_client::ImapSentMailbox::new(imap_config);
    // Captured before the lock, so it is already stale by the time the first
    // APPEND goes out; the guarded drain re-reads the clock per sweep and only
    // treats this as a floor.
    let result = crate::outbox::drain_guarded(store, blobs, &account.name, &mut mailbox, now).await;
    mailbox.close().await;
    match result {
        Ok(Some(result)) => result,
        Ok(None) => crate::outbox::DrainResult::default(),
        Err(e) => {
            log::warn!("[outbox] draining {} failed: {e:#}", account.name);
            crate::outbox::DrainResult::default()
        }
    }
}

/// Resume the outbox for one account: the startup and sync-tick entry point.
///
/// Opens the account's store only when there is one, so a fresh account costs
/// nothing. Three things happen, in this order and for this reason:
///
/// 1. [`crate::outbox::sweep_pending_sends`] reads the exactly-once marker on
///    every `pending_send` row. A row that died inside its SMTP session is
///    parked in `failed` for a human and never re-sent; one a send in this
///    process is still submitting is left to it (PERSO-280); one whose
///    passes never reached the server and was queued a day ago is parked
///    with its retries stopped (PERSO-330).
/// 2. The rows that provably never reached the transport are submitted here,
///    which is the half of the crash story the driver cannot do: it needs the
///    credentials and the envelope, and both live on this side.
/// 3. [`drain_account`] finishes the outstanding APPENDs, this pass's included.
pub async fn resume_outbox(account: &crate::config::AccountConfig) -> crate::outbox::DrainResult {
    resume_outbox_at(account, crate::outbox::unix_now()).await
}

/// [`resume_outbox`] against a clock of the caller's choosing, which is what
/// makes `mp outbox retry` immediate; see [`drain_account_at`].
pub async fn resume_outbox_at(
    account: &crate::config::AccountConfig,
    now: i64,
) -> crate::outbox::DrainResult {
    let path = crate::config::store_path(&account.name);
    if !path.exists() {
        return crate::outbox::DrainResult::default();
    }
    let store = match crate::store::Store::open(&path) {
        Ok(store) => store,
        Err(e) => {
            log::warn!(
                "[outbox] could not open the store for {}: {e:#}",
                account.name
            );
            return crate::outbox::DrainResult::default();
        }
    };
    let blobs = crate::store::BlobStore::for_account(&account.name);
    resubmit_pending(&store, &blobs, account, now).await;
    drain_account_at(&store, &blobs, account, now).await
}

/// Send the `pending_send` rows that a crash left behind, exactly once each.
///
/// Never returns an error: this runs on startup and on the sync tick, where a
/// server that is still down must not fail the caller. A row that cannot be
/// submitted now stays `pending_send` and is tried again next time, under the
/// same backoff the APPEND retries use.
async fn resubmit_pending(
    store: &crate::store::Store,
    blobs: &crate::store::BlobStore,
    account: &crate::config::AccountConfig,
    now: i64,
) {
    // Before the sweep: a Graph row with a marker is settled by asking the
    // mailbox, not parked unseen (#0063 item 3).
    if account.auth_method == crate::config::AuthMethod::Graph {
        resubmit_pending_graph(store, blobs, account, now).await;
        return;
    }

    let sweep = match crate::outbox::sweep_pending_sends(store, &account.name) {
        Ok(sweep) => sweep,
        Err(e) => {
            log::warn!(
                "[outbox] could not classify the pending sends for {}: {e:#}",
                account.name
            );
            return;
        }
    };
    if !sweep.stranded.is_empty() {
        log::warn!(
            "[outbox] {} submission(s) for {} died mid-SMTP and are parked as failed; \
             inspect them with `mp outbox list`",
            sweep.stranded.len(),
            account.name
        );
    }
    if sweep.resubmittable.is_empty() {
        return;
    }

    let smtp_config = match SmtpConfig::load(account) {
        Ok(c) => c,
        Err(e) => {
            log::warn!(
                "[outbox] {} has {} queued message(s) but no usable SMTP config: {e:#}",
                account.name,
                sweep.resubmittable.len()
            );
            return;
        }
    };

    let _held = pull_waiting_drafts(store, account, &sweep.resubmittable, now).await;
    let drafts = crate::config::drafts_dir(&account.name);
    resubmit_rows(
        store,
        blobs,
        &account.name,
        &drafts,
        sweep.resubmittable,
        now,
        &smtp_config,
        &RealSmtp,
    )
    .await;
}

/// Pull the edits another machine made to the drafts of `rows` before their
/// messages are submitted (#0143), so the comparison with the draft
/// ([`draft_change::before_submission`]) sees them. When the Drafts folder
/// cannot be read the queued mail waits, as a live send of a mirrored draft is
/// refused ([`crate::draft_mirror::send_guard`]): the slots of its rows are
/// returned, and the drain leaves them alone while the caller keeps them.
///
/// Costs nothing unless the account mirrors its drafts and a due row could
/// still be withdrawn. Runs inside the account's turn, as its callers do.
async fn pull_waiting_drafts(
    store: &crate::store::Store,
    account: &crate::config::AccountConfig,
    rows: &[crate::outbox::OutboxRow],
    now: i64,
) -> Vec<crate::outbox::LiveSubmission> {
    let due: Vec<i64> = rows
        .iter()
        .filter(|row| {
            row.withdrawable_hash().is_some()
                && row.updated + crate::outbox::backoff_secs(row.attempts) <= now
                && !crate::outbox::LiveSubmission::is_held(store, row.id)
        })
        .map(|row| row.id)
        .collect();
    if due.is_empty() || !crate::draft_mirror::mirror_enabled(account) {
        return Vec::new();
    }
    let Err(e) = crate::draft_mirror::reconcile_account(account).await else {
        return Vec::new();
    };
    log::warn!(
        "[outbox] {} queued message(s) of {} wait: their drafts could not be checked for edits \
         made on another machine: {e:#}",
        due.len(),
        account.name
    );
    let reason = format!(
        "not sent yet, the Drafts folder could not be checked for a newer text of its draft: {e:#}"
    );
    due.into_iter()
        .filter_map(|id| {
            let held = crate::outbox::LiveSubmission::claim(store, id)?;
            if let Err(e) = crate::outbox::note_waiting(store, id, &reason) {
                log::warn!("[outbox] could not record why row {id} waits: {e:#}");
            }
            Some(held)
        })
        .collect()
}

/// Submit the rows the sweep found never attempted, each under its send slot,
/// and retire the draft file of every row that went out.
///
/// `rows` are the sweep's copies, and a drain outside the account's turn
/// (`mp outbox retry`, a guarded `mp sync --mailbox`) may have submitted a row
/// since: delivered it to some recipients, armed its backoff, or let its day
/// of retries end. So each row is read again once its slots are held, which no
/// other submission in this process can then take, and decided on as it is
/// now: a copy from before that pass would send the message again to a
/// recipient who has it.
#[allow(clippy::too_many_arguments)]
async fn resubmit_rows<S: SmtpSubmit>(
    store: &crate::store::Store,
    blobs: &crate::store::BlobStore,
    account: &str,
    drafts: &std::path::Path,
    rows: Vec<crate::outbox::OutboxRow>,
    now: i64,
    smtp_config: &SmtpConfig,
    smtp: &S,
) {
    for row in rows {
        // The slot `send_draft` takes for the same draft, so a send of it
        // started in this process meanwhile and this resubmission cannot both
        // run, and the file is retired before that send could read it again.
        let Some(_claim) = SendAdmission::claim_row(account, &row) else {
            log::debug!(
                "[outbox] row {} is being sent right now; leaving it",
                row.id
            );
            continue;
        };
        // The row's own slot as well: a send of a message that came from no
        // draft holds only this one, and taking it before the marker is what
        // keeps a concurrent sweep from parking this resubmission (PERSO-280).
        let Some(_live) = crate::outbox::LiveSubmission::claim(store, row.id) else {
            log::debug!(
                "[outbox] row {} is being submitted right now; leaving it",
                row.id
            );
            continue;
        };
        let row = match crate::outbox::load(store, row.id) {
            Ok(Some(row)) => row,
            Ok(None) => continue,
            Err(e) => {
                log::warn!("[outbox] could not read row {} again: {e:#}", row.id);
                continue;
            }
        };
        // Submitted since the sweep read it, or marked by a submission that
        // died: neither is this drain's to send.
        if row.state != crate::outbox::OutboxState::PendingSend
            || row.submission_started_at.is_some()
        {
            continue;
        }
        if row.updated + crate::outbox::backoff_secs(row.attempts) > now {
            // A previous clean failure (no transport, a rejected address, a
            // server out of reach) bumped the counter; wait it out rather
            // than hammer the server.
            continue;
        }
        if row.retry_until().is_some_and(|until| until <= now) {
            // Its day of retries ended since the sweep read it: the next
            // sweep parks it, so it never leaves more than a day late
            // (PERSO-330).
            continue;
        }
        if draft_change::before_submission(drafts, store, &row, now) != draft_change::Gate::Submit {
            continue;
        }
        let resubmitted = resubmit_row(store, blobs, &row, smtp_config, smtp).await;
        retire_draft_of_row(drafts, store, row.id);
        let e = match resubmitted {
            // The account's rows share its server: one the transport could
            // not reach for this row it would not reach for the next, and
            // each dial waits out a connect inside the account's turn. The
            // rest wait for a later drain, their backoff untouched
            // (PERSO-330).
            Ok(true) => {
                log::info!(
                    "[outbox] the SMTP server of {account} is out of reach; the queued sends \
                     after row {} wait for a later drain",
                    row.id
                );
                break;
            }
            Ok(false) => continue,
            Err(e) => e,
        };
        match crate::login_gate::login_rejected(&e) {
            // The login is the same for every row: the rest wait with this
            // one, unasked, until the refusal is let go (PERSO-296). A refusal
            // the list answered was logged when the server sent it.
            Some(rejected) => {
                if rejected.from_list() {
                    log::debug!("[outbox] row {} waits for the SMTP login: {e:#}", row.id);
                } else {
                    log::warn!("[outbox] row {} waits for the SMTP login: {e:#}", row.id);
                }
                break;
            }
            None => log::warn!("[outbox] could not resubmit row {}: {e:#}", row.id),
        }
    }
}

/// The Graph half of [`resubmit_pending`]: every `pending_send` row of the
/// account, settled or resubmitted by [`graph_submit::resume_rows`].
///
/// The client is built only when there is a row or a server cleanup
/// `mp outbox discard` left, so a clean account costs no token refresh on its
/// tick. Without a client the rows and the cleanups stay as they are, for the
/// next pass.
async fn resubmit_pending_graph(
    store: &crate::store::Store,
    blobs: &crate::store::BlobStore,
    account: &crate::config::AccountConfig,
    now: i64,
) {
    match graph_resume_owed(store, &account.name) {
        Ok(false) => return,
        Ok(true) => {}
        Err(e) => {
            log::warn!(
                "[outbox] could not read the pending sends for {}: {e:#}",
                account.name
            );
            return;
        }
    }
    let _held = match crate::outbox::pending_send_rows(store, &account.name) {
        Ok(rows) => pull_waiting_drafts(store, account, &rows, now).await,
        Err(_) => Vec::new(),
    };
    let client = match crate::config::GraphConfig::load(account) {
        Ok(config) => crate::graph::GraphClient::new_async(&config).await,
        Err(e) => Err(e),
    };
    match client {
        Ok(client) => {
            let drafts = crate::config::drafts_dir(&account.name);
            graph_submit::resume_rows(store, blobs, &account.name, &drafts, now, &client).await
        }
        // A refused sign-in the list answered was logged when Entra sent it
        // (PERSO-296); the rows wait for a new sign-in.
        Err(e) if crate::login_gate::login_rejected(&e).is_some_and(|r| r.from_list()) => {
            log::debug!(
                "[outbox] {} has queued Graph sends waiting for a new sign-in: {e:#}",
                account.name
            )
        }
        Err(e) => log::warn!(
            "[outbox] {} has queued Graph sends but no usable Graph client: {e:#}",
            account.name
        ),
    }
}

/// Whether a Graph account has anything for the resume: a `pending_send` row,
/// or a server cleanup `mp outbox discard` left.
fn graph_resume_owed(store: &crate::store::Store, account: &str) -> Result<bool> {
    Ok(
        !crate::outbox::pending_send_rows(store, account)?.is_empty()
            || !crate::outbox::server_cleanups(store, account)?.is_empty(),
    )
}

/// Submit one never-attempted row, marker first, and answer whether the
/// transport found the server out of reach: a recipient's connection was never
/// set up ([`RecipientVerdict::Unreached`]), which [`submit_through`] then
/// leaves every later recipient at, so the server is out of reach now, whatever
/// an earlier recipient got.
async fn resubmit_row<S: SmtpSubmit>(
    store: &crate::store::Store,
    blobs: &crate::store::BlobStore,
    row: &crate::outbox::OutboxRow,
    smtp_config: &SmtpConfig,
    smtp: &S,
) -> Result<bool> {
    let Some(envelope) = row.envelope.clone().filter(|e| e.is_submittable()) else {
        // Without an envelope there is no honest way to address the message,
        // and guessing from the headers would drop the blind recipients.
        crate::outbox::record_submission(
            store,
            blobs,
            row.id,
            &crate::outbox::SubmitOutcome::Ambiguous(
                "the queued submission has no usable envelope; it cannot be resent \
                 automatically"
                    .to_string(),
            ),
        )?;
        return Ok(false);
    };
    // Only the recipients that have neither taken the message nor been refused
    // it: a recipient that answered 250 on an earlier pass must not see the
    // message a second time (#0063).
    let outstanding = envelope.outstanding();
    if outstanding.is_empty() {
        // Every recipient is settled, so there is nothing left to submit and
        // the row only needs the transition it did not get.
        crate::outbox::record_submission(
            store,
            blobs,
            row.id,
            &crate::outbox::SubmitOutcome::PerRecipient(crate::outbox::RecipientVerdicts::default()),
        )?;
        return Ok(false);
    }
    let raw = blobs
        .read(&row.raw_blob)
        .with_context(|| format!("reading the queued message of outbox row {}", row.id))?;
    let built = BuiltMessage {
        raw,
        message_id: row.message_id.clone(),
        recipients: outstanding,
        from: envelope.from,
        draft_key: envelope.draft_key,
        draft_hash: envelope.draft_hash,
        server_copy: None,
    };

    info!(
        "[outbox] resubmitting row {} ({}) to {} recipient(s)",
        row.id,
        row.message_id,
        built.recipients.len()
    );
    crate::outbox::mark_submission_started(store, row.id)?;
    let result = match smtp.submit(&built, smtp_config).await {
        Ok(result) => result,
        Err(e) => {
            // Provably before the transport, as in `send_durably`: record it
            // as clean so the marker goes back to NULL and the row stays
            // submittable instead of being swept into `failed`, or, for a
            // refused login, queued with no attempt spent (PERSO-296).
            crate::outbox::record_submission(
                store,
                blobs,
                row.id,
                &crate::outbox::classify_submission_error(&e),
            )?;
            return Err(e);
        }
    };
    crate::outbox::record_submission(store, blobs, row.id, &result.submit_outcome())?;
    Ok(result
        .results
        .iter()
        .any(|r| r.verdict == RecipientVerdict::Unreached))
}

/// A message that is fully built and not yet submitted.
///
/// The split between building and submitting is what the durable outbox is
/// made of: these bytes are committed to the store *before* the SMTP
/// conversation opens, so no crash window can lose a message that the server
/// might already have accepted.
#[derive(Debug, Clone)]
pub struct BuiltMessage {
    /// The RFC822 bytes, exactly as they go to SMTP and into the blob store.
    pub raw: Vec<u8>,
    /// The `Message-ID` header, synthesised when the builder produced none.
    /// The outbox's dedup search keys on it, so it is never optional.
    pub message_id: String,
    /// Every recipient with its role, deduplicated, in header order.
    pub recipients: Vec<(String, RecipientRole)>,
    /// The envelope sender.
    pub from: String,
    /// The draft these bytes were built from, when they were built from one.
    /// The outbox admits one submission per draft at a time (#0063).
    pub draft_key: Option<String>,
    /// The hash of that draft as these bytes were built from it
    /// ([`draft_change::draft_hash`]), which the outbox row records.
    pub draft_hash: Option<String>,
    /// The `server_message_id` of the draft this was built from (#0143): the
    /// copies in the server's Drafts folder a send that reaches every
    /// recipient removes. `None` for a draft never mirrored and for a message
    /// built from no draft.
    pub server_copy: Option<String>,
}

/// The `Message-ID` of a built message.
///
/// lettre generates one for every message it builds, so the fallback only
/// fires for bytes that came from somewhere else; it reuses the ingest path's
/// synthesis so the same message gets the same id on both sides.
pub fn message_id_of(raw: &[u8]) -> String {
    let header = mailparse::parse_headers(raw).ok().and_then(|(headers, _)| {
        headers
            .iter()
            .find(|h| h.get_key().eq_ignore_ascii_case("Message-ID"))
            .map(|h| h.get_value().trim().to_string())
            .filter(|v| !v.is_empty())
    });
    match header {
        Some(id) => id,
        None => match crate::parse::parse_rfc822_to_fetched_email(raw) {
            Some(email) => crate::ingest::synthesize_message_id(&email, Some(raw)),
            None => {
                use sha2::{Digest, Sha256};
                let digest = Sha256::digest(raw);
                let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
                format!("<sha256-{hex}@local.invalid>")
            }
        },
    }
}

/// The `text/html` part a draft is sent with: its Markdown body rendered by
/// [`markdown_to_html`], with the quoted original taken from the companion
/// `.html` the reply and forward builders write beside the draft.
///
/// The one place a draft's HTML is built, shared by the SMTP bytes
/// ([`build_draft_message`]), the Graph body ([`send_draft`]) and the
/// daemon's `draft.html` preview (PERSO-136), so what a user previews is what
/// a recipient gets. `signature` is the send-time one: `None` for every draft
/// send, whose signature was spliced into the body when the draft was written
/// (#0099), and `Some` only on the invite path, which has no editable draft.
///
/// A companion that is missing or unreadable renders the Markdown quote
/// instead, which is what the send has always done with one.
pub fn draft_html_body(
    draft: &EmailDraft,
    email_config: &EmailSettings,
    signature: Option<&str>,
) -> String {
    let companion = draft.path.with_extension("html");
    // A companion an older build wrote may still hold a carrier comment a
    // sender planted; renamed here, it can never pass for mp's own (#0143).
    let quoted_html = if companion.exists() {
        fs::read_to_string(&companion)
            .ok()
            .map(|html| crate::parse::neutralize_draft_marks(&html))
    } else {
        None
    };
    markdown_to_html(
        &draft.body_markdown,
        email_config,
        signature,
        quoted_html.as_deref(),
    )
}

/// What [`draft_mime_body`] does with an `attachments:` entry that names no
/// file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingAttachment {
    /// Fail the build: a send never goes out without a file the user listed.
    Refuse,
    /// Leave it out with a warning: a draft's server copy (#0143) is written
    /// while the draft is unfinished, and a path typed half way must not stop
    /// the rest of it reaching the server.
    Skip,
}

/// The MIME body a draft is sent with, and its server copy is written with:
/// `multipart/alternative` of the plain text and the HTML part, wrapped in
/// `multipart/mixed` with one part per attachment when it lists any.
///
/// The one assembly [`build_draft_message`] and [`build_server_draft`] share,
/// so a draft in Outlook's Drafts looks like the message it would send.
///
/// `mark` is the comment a server copy ends its HTML part with (#0143,
/// [`crate::parse::draft_copy_comment`]), which says which file the copy was
/// written from; a sent message carries none.
pub fn draft_mime_body(
    draft: &EmailDraft,
    email_config: &EmailSettings,
    signature: Option<&str>,
    missing: MissingAttachment,
    mark: Option<&str>,
) -> Result<MultiPart> {
    let mut body_html = draft_html_body(draft, email_config, signature);
    if let Some(mark) = mark {
        body_html.push('\n');
        body_html.push_str(mark);
        body_html.push('\n');
    }
    let alternative = MultiPart::alternative()
        .singlepart(
            SinglePart::builder()
                .header(ContentType::TEXT_PLAIN)
                .body(plain_text_body(&draft.body_markdown)),
        )
        .singlepart(
            SinglePart::builder()
                .header(ContentType::TEXT_HTML)
                .body(body_html),
        );
    let entries = draft.frontmatter.attachments.as_deref().unwrap_or_default();
    let files = match missing {
        MissingAttachment::Refuse => resolve_attachment_paths(entries, attachment_anchor(draft))?,
        MissingAttachment::Skip => entries
            .iter()
            .filter_map(|entry| {
                match resolve_attachment_paths(
                    std::slice::from_ref(entry),
                    attachment_anchor(draft),
                ) {
                    Ok(paths) => Some(paths),
                    Err(e) => {
                        warn!("[drafts] leaving {entry} out of the server copy: {e:#}");
                        None
                    }
                }
            })
            .flatten()
            .collect(),
    };
    if files.is_empty() {
        return Ok(alternative);
    }
    let mut mixed = MultiPart::mixed().multipart(alternative);
    for path in files {
        match read_attachment(&path) {
            Ok((filename, bytes, content_type)) => {
                mixed = mixed.singlepart(attachment_part(filename, bytes, &content_type));
            }
            Err(e) if missing == MissingAttachment::Skip => {
                warn!(
                    "[drafts] leaving {} out of the server copy: {e:#}",
                    path.display()
                );
            }
            Err(e) => return Err(e),
        }
    }
    Ok(mixed)
}

/// The header that carries a draft's `id:` on its server copy (#0143), so mp
/// on another machine recognises a copy it did not write. Outlook strips it on
/// an edit and Proton Bridge drops it at the APPEND, so it is a hint and never
/// the link; the link is the `Message-ID`.
pub const DRAFT_ID_HEADER: &str = "X-Mailypoppins-Draft-Id";

/// The message a draft's copy in the server's Drafts folder is (#0143).
///
/// [`build_draft_message`]'s body, with what a draft may still lack allowed:
/// any status, no recipient, no subject, an attachment that is not there yet.
/// It carries `message_id` (the draft's `server_message_id`, the same on every
/// copy) rather than a fresh one, `X-Mailypoppins-Draft-Id`, the Bcc the user
/// typed (lettre drops it from a sent message, and a draft's Bcc is part of
/// the draft), and `In-Reply-To` and `References` for a reply, which Outlook
/// and Apple Mail need to show the draft as one. An address that does not
/// parse yet is left out of its header with a warning.
///
/// `source` is the draft file's bytes, the ones `draft` was parsed from: the
/// copy's HTML part ends with their hash and its headers carry them, Bcc left
/// out, for mp on another machine ([`crate::draft_mirror::carrier`]).
pub fn build_server_draft(
    draft: &EmailDraft,
    default_from: &str,
    email_config: &EmailSettings,
    message_id: &str,
    source: &[u8],
) -> Result<Vec<u8>> {
    let from_address = draft.frontmatter.from.as_deref().unwrap_or(default_from);
    let from_mailbox: Mailbox = normalize_address_for_smtp(from_address)
        .parse()
        .context("Invalid 'from' email address")?;
    let bare_id = message_id
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>');
    // A draft may have no recipient yet, and lettre derives an envelope from
    // the headers and refuses an empty one. The copy is never submitted, so
    // its envelope is the sender alone; the formatted bytes carry none.
    let envelope = lettre::address::Envelope::new(
        Some(from_mailbox.email.clone()),
        vec![from_mailbox.email.clone()],
    )
    .context("building the draft copy's envelope")?;
    let mut builder = Message::builder()
        .envelope(envelope)
        .from(from_mailbox)
        .subject(&draft.frontmatter.subject)
        .message_id(Some(format!("<{bare_id}>")))
        .keep_bcc();
    if let Some(parent) = reply_parent_id(draft) {
        let references = references_for_reply(&parent, None);
        builder = builder.in_reply_to(parent).references(references);
    }
    let mailboxes = |field: &Option<String>, name: &str| -> Vec<Mailbox> {
        field
            .as_deref()
            .map(split_addresses)
            .unwrap_or_default()
            .into_iter()
            .filter_map(
                |addr| match normalize_address_for_smtp(&addr).parse::<Mailbox>() {
                    Ok(mailbox) => Some(mailbox),
                    Err(e) => {
                        warn!("[drafts] leaving {name} '{addr}' out of the server copy: {e}");
                        None
                    }
                },
            )
            .collect()
    };
    for mailbox in mailboxes(&draft.frontmatter.to, "to") {
        builder = builder.to(mailbox);
    }
    for mailbox in mailboxes(&draft.frontmatter.cc, "cc") {
        builder = builder.cc(mailbox);
    }
    for mailbox in mailboxes(&draft.frontmatter.bcc, "bcc") {
        builder = builder.bcc(mailbox);
    }
    if let Some(mailbox) = mailboxes(&draft.frontmatter.reply_to, "reply_to")
        .into_iter()
        .next()
    {
        builder = builder.reply_to(mailbox);
    }
    let carried = crate::draft_mirror::carrier::carry(source);
    let body = draft_mime_body(
        draft,
        email_config,
        None,
        MissingAttachment::Skip,
        Some(&carried.mark),
    )?;
    let message = builder
        .multipart(body)
        .context("Failed to build the draft's server copy")?;

    // The headers of our own lead the message; lettre has no typed header
    // for any, and a header's place in the block carries no meaning.
    let mut raw = carried.headers;
    if let Some(id) = draft.frontmatter.id.as_deref() {
        raw.extend_from_slice(format!("{DRAFT_ID_HEADER}: {id}\r\n").as_bytes());
    }
    // No header of its own says whether the draft is approved: the status
    // travels inside the carried file, which only a copy mp wrote holds
    // together, while a header any client could have written would read the
    // same from a copy mp never saw (`draft_mirror::approval_travels`).
    raw.extend_from_slice(&message.formatted());
    Ok(raw)
}

/// Build the message a draft describes, without touching the network.
///
/// `default_from` is the account's address, used when the draft names no
/// `from:` of its own. It is passed in rather than read off the SMTP config so
/// the Graph path, which has no SMTP config, builds identical bytes.
///
/// A reply draft (`in_reply_to:`) gets `In-Reply-To` and `References` headers
/// (PERSO-137). `parent_references` is the ancestry the parent itself carried,
/// which the caller reads off the store ([`reply_ancestry`]); `None` when the
/// parent is not held locally, in which case `References` names the parent
/// alone. A forward and a fresh draft get neither header.
pub fn build_draft_message(
    draft: &EmailDraft,
    default_from: &str,
    email_config: &EmailSettings,
    signature: Option<&str>,
    invite_ics: Option<&str>,
    parent_references: Option<&str>,
) -> Result<BuiltMessage> {
    // Check status
    if draft.frontmatter.status != EmailStatus::Approved {
        return Err(anyhow!(
            "Email not approved for sending. Current status: {}",
            draft.frontmatter.status
        ));
    }

    // Before the companion and the attachments are read into the message: one
    // changed in between then reads as an edit, never as the text sent.
    let draft_hash = draft_change::draft_hash(draft);
    let from_address = draft.frontmatter.from.as_deref().unwrap_or(default_from);

    // Normalised once and carried on the built message: what is validated
    // here is what `submit` parses to derive `MAIL FROM`, so a `from:` like
    // `Doe, Jane <j@x.com>` cannot pass the build and then fail every
    // submission forever (#0063 review).
    let normalized_from = normalize_address_for_smtp(from_address);
    let from_mailbox: Mailbox = normalized_from
        .parse()
        .context("Invalid 'from' email address")?;

    info!(
        "Sending email: subject=\"{}\", from={}",
        draft.frontmatter.subject, from_address
    );

    // Collect all recipients with roles, deduplicating by address
    let mut seen = HashSet::new();
    let mut recipients: Vec<(String, RecipientRole)> = Vec::new();

    if let Some(ref to) = draft.frontmatter.to {
        for addr in split_addresses(to) {
            if seen.insert(addr.to_lowercase()) {
                recipients.push((addr, RecipientRole::To));
            }
        }
    }
    if let Some(cc) = &draft.frontmatter.cc {
        for addr in split_addresses(cc) {
            if seen.insert(addr.to_lowercase()) {
                recipients.push((addr, RecipientRole::Cc));
            }
        }
    }
    if let Some(bcc) = &draft.frontmatter.bcc {
        for addr in split_addresses(bcc) {
            if seen.insert(addr.to_lowercase()) {
                recipients.push((addr, RecipientRole::Bcc));
            }
        }
    }

    if recipients.is_empty() {
        return Err(anyhow!("No recipients specified"));
    }

    debug!(
        "Recipients ({}): {:?}",
        recipients.len(),
        recipients
            .iter()
            .map(|(a, r)| format!("{}({})", a, r))
            .collect::<Vec<_>>()
    );

    // Build the message with visible To/Cc headers (Bcc omitted from headers by lettre)
    // message_id(None) triggers auto-generation of a unique Message-ID header
    let mut builder = Message::builder()
        .from(from_mailbox.clone())
        .subject(&draft.frontmatter.subject)
        .message_id(None);

    // Threading (RFC 5322 section 3.6.4): what the recipient's client and
    // mp's own ingest (`resolve_thread_id`) group the reply on.
    if let Some(parent) = reply_parent_id(draft) {
        let references = references_for_reply(&parent, parent_references);
        builder = builder.in_reply_to(parent).references(references);
    }

    // Add To recipients to headers
    for (addr, role) in &recipients {
        match role {
            RecipientRole::To => {
                let mbox: Mailbox = normalize_address_for_smtp(addr)
                    .parse()
                    .context("Invalid 'to' email address")?;
                builder = builder.to(mbox);
            }
            RecipientRole::Cc => {
                let mbox: Mailbox = normalize_address_for_smtp(addr)
                    .parse()
                    .context("Invalid 'cc' email address")?;
                builder = builder.cc(mbox);
            }
            RecipientRole::Bcc => {
                let mbox: Mailbox = normalize_address_for_smtp(addr)
                    .parse()
                    .context("Invalid 'bcc' email address")?;
                builder = builder.bcc(mbox);
            }
        }
    }

    // Add Reply-To
    if let Some(reply_to) = &draft.frontmatter.reply_to {
        let reply_mailbox: Mailbox = normalize_address_for_smtp(reply_to)
            .parse()
            .context("Invalid 'reply_to' email address")?;
        builder = builder.reply_to(reply_mailbox);
    }

    // Build message with or without attachments
    let message = if let Some(ics) = invite_ics {
        let body_html = draft_html_body(draft, email_config, signature);
        // Invite path: multipart/mixed [ alternative(plain, html, calendar),
        // application/ics ]; regular file attachments (if any) follow.
        let mut mixed =
            build_invite_mime_body(&plain_text_body(&draft.body_markdown), body_html, ics);
        if let Some(attachments) = &draft.frontmatter.attachments {
            for path in resolve_attachment_paths(attachments, attachment_anchor(draft))? {
                let (filename, file_content, content_type) = read_attachment(&path)?;
                mixed = mixed.singlepart(attachment_part(filename, file_content, &content_type));
            }
        }
        builder
            .multipart(mixed)
            .context("Failed to build invite message")?
    } else {
        builder
            .multipart(draft_mime_body(
                draft,
                email_config,
                signature,
                MissingAttachment::Refuse,
                None,
            )?)
            .context("Failed to build email message")?
    };

    // Get raw message bytes for send_raw and IMAP APPEND
    let raw_message = message.formatted();

    Ok(BuiltMessage {
        message_id: message_id_of(&raw_message),
        raw: raw_message,
        recipients,
        from: normalized_from,
        draft_key: Some(draft_key(draft)),
        draft_hash: Some(draft_hash),
        server_copy: draft.frontmatter.server_message_id.clone(),
    })
}

/// The bytes a Graph MIME send submits: the built message with its Bcc
/// recipients restored as a `Bcc:` header (PERSO-144).
///
/// lettre drops `Bcc:` from the formatted bytes because SMTP carries those
/// recipients in the envelope; Graph's MIME sendMail has no envelope and
/// reads every recipient off the headers, and Exchange strips `Bcc:` on
/// delivery. Everything else, `Message-ID` and the threading headers
/// included, is `built.raw` unchanged, so the outbox row, the local sent copy
/// and an SMTP send keep the bytes they always had.
pub fn graph_mime(built: &BuiltMessage) -> Result<Vec<u8>> {
    let mut bcc = lettre::message::Mailboxes::new();
    for (addr, role) in &built.recipients {
        if *role == RecipientRole::Bcc {
            let mbox: Mailbox = normalize_address_for_smtp(addr)
                .parse()
                .context("Invalid 'bcc' email address")?;
            bcc.push(mbox);
        }
    }
    if bcc.iter().next().is_none() {
        return Ok(built.raw.clone());
    }
    let mut headers = lettre::message::header::Headers::new();
    headers.set(lettre::message::header::Bcc::from(bcc));
    let mut raw = headers.to_string().into_bytes();
    raw.extend_from_slice(&built.raw);
    Ok(raw)
}

/// Submit an already-built message over SMTP, one envelope per recipient.
///
/// Never called before the message is committed to the outbox: see
/// [`crate::outbox`] for why the ordering is the whole design.
pub async fn submit(built: &BuiltMessage, smtp_config: &SmtpConfig) -> Result<SendResult> {
    // Create SMTP transport (branching on auth method / TLS mode).
    let mailer = build_smtp_transport(smtp_config)?;
    submit_over(built, smtp_config, &mailer).await
}

/// [`submit`] over a transport already built, split out so a test can hand it
/// a plain-TCP transport to a fake server.
///
/// The SMTP login goes through the daemon's list of refused logins
/// ([`crate::login_gate`], PERSO-296): a login the server refused with this
/// password within the hold fails at once with the same
/// [`LoginRejected`](crate::login_gate::LoginRejected), without dialling, and
/// a refusal the server sends now is recorded there. A submission refused at
/// the login before any recipient took the message is that error, which the
/// outbox reads as a refused login ([`crate::outbox::SubmitOutcome::LoginRefused`])
/// and keeps the row queued for; one that reached a recipient first is its
/// [`SendResult`], the recipients left after the refusal retryable.
async fn submit_over(
    built: &BuiltMessage,
    smtp_config: &SmtpConfig,
    mailer: &AsyncSmtpTransport<Tokio1Executor>,
) -> Result<SendResult> {
    submit_over_within(
        built,
        smtp_config,
        mailer,
        crate::login_gate::LOGIN_DEADLINE,
    )
    .await
}

/// [`submit_over`] with the deadline after which an unanswered login lets go
/// of the gate's mark handed in, so a test need not wait it out.
async fn submit_over_within(
    built: &BuiltMessage,
    smtp_config: &SmtpConfig,
    mailer: &AsyncSmtpTransport<Tokio1Executor>,
    deadline: std::time::Duration,
) -> Result<SendResult> {
    submit_over_bounded(
        built,
        smtp_config,
        mailer,
        deadline,
        SubmissionBudget::STANDARD,
    )
    .await
}

/// How long one recipient's submission may run before it ends with no
/// verdict (PERSO-330): the allowance of the conversation plus the upload of
/// the message at a slow but real rate.
///
/// lettre bounds only the TCP connect ([`SMTP_CONNECT_TIMEOUT`]); nothing in
/// it bounds the greeting, STARTTLS, EHLO, AUTH, MAIL, RCPT or DATA, so a
/// server that accepts the connection and then says nothing held the send,
/// and the outbox row in "sending", until the daemon restarted. The
/// transport's `send_raw` is one future from the connect to the reply after
/// the final dot, with no hook between its steps, so the deadline is one
/// overall deadline around each recipient's `send_raw` and not one per step:
/// bounding each step means driving lettre's `AsyncSmtpConnection` by hand
/// in place of the transport, its TLS modes and login included.
///
/// The budget is generous on purpose. A send cut while the server was still
/// working ends with no verdict, parked for the user, who has to find out
/// from the recipient or the server's Sent folder whether it arrived before
/// running `mp outbox retry`: no search runs before the SMTP re-send (the
/// Message-ID search guards only the Sent copy), so a retry of a message
/// the server took delivers it twice. A deadline exists to end the send that
/// would otherwise never end, not to hurry a slow one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SubmissionBudget {
    /// The whole conversation but the upload: the connect
    /// ([`SMTP_CONNECT_TIMEOUT`], 30 s), then the greeting, EHLO, STARTTLS,
    /// EHLO again, AUTH, MAIL, RCPT, DATA and the reply to the final dot,
    /// nine replies that each take well under a second on a working server.
    /// The 2 minutes beyond the connect hold one reply delayed by a loaded
    /// server, or a final reply delayed by the server scanning a large
    /// message, with the rest on time. RFC 5321 (4.5.3.2) gives a relay 2 to
    /// 10 minutes per reply, a relay having no one waiting on it; this is
    /// RFC 5321's 2 minutes for the reply to DATA, for the whole
    /// conversation.
    conversation: std::time::Duration,
    /// The upload, per MiB of the message: 32 s, an uplink of 256 kbit/s, a
    /// congested mobile or hotel link that still moves data. A 25 MiB
    /// message, the size most providers cap a message at, gets 13 minutes
    /// and 20 s on top of the conversation.
    per_mib: std::time::Duration,
}

impl SubmissionBudget {
    const STANDARD: SubmissionBudget = SubmissionBudget {
        conversation: std::time::Duration::from_secs(SMTP_CONNECT_TIMEOUT.as_secs() + 120),
        per_mib: std::time::Duration::from_secs(32),
    };

    /// The deadline of one submission of `bytes` bytes.
    fn for_message(&self, bytes: usize) -> std::time::Duration {
        const MIB: u128 = 1024 * 1024;
        let upload = self.per_mib.as_nanos() * bytes as u128 / MIB;
        self.conversation
            + std::time::Duration::from_nanos(u64::try_from(upload).unwrap_or(u64::MAX))
    }
}

/// [`submit_over_within`] with the budget of each recipient's submission
/// handed in, so a test need not wait it out.
async fn submit_over_bounded(
    built: &BuiltMessage,
    smtp_config: &SmtpConfig,
    mailer: &AsyncSmtpTransport<Tokio1Executor>,
    deadline: std::time::Duration,
    budget: SubmissionBudget,
) -> Result<SendResult> {
    // Parse from address for envelope
    let from_addr: lettre::Address = built
        .from
        .parse::<Mailbox>()
        .context("Invalid 'from' address")?
        .email;
    let login = crate::login_gate::Login::Smtp(smtp_config.login());
    let mut dial = crate::login_gate::dial(&login, &smtp_config.password)?;
    let Submitted {
        result,
        login_refused,
    } = submit_through(
        built,
        &from_addr,
        (&smtp_config.host, smtp_config.port),
        mailer,
        LoginWatch::new(Some(&mut dial), deadline),
        budget,
    )
    .await;
    let Some(answer) = login_refused else {
        return Ok(result);
    };
    let rejected = dial.refused(&crate::login_gate::LoginRejected::new(
        mp_protocol::account::RejectedLogin::Smtp,
        answer,
    ));
    if result.any_succeeded() {
        Ok(result)
    } else {
        Err(rejected.into())
    }
}

/// The gate's dial of an SMTP submission, which [`submit_through`] keeps
/// told of the login while the conversation runs (PERSO-296).
///
/// Dropped while a send is under way with the login unanswered (the task
/// cancelled), it counts the login unanswered, as a send that ends without
/// an answer about the login does ([`LoginWatch::unanswered`], PERSO-307).
struct LoginWatch<'a> {
    /// The dial until the server took the login, `None` after it and for a
    /// test that submits past the gate.
    dial: Option<&'a mut crate::login_gate::Dial>,
    /// How long a send may run with its login unanswered before the dial
    /// counts it unanswered, from the start of the send, connection included.
    deadline: std::time::Duration,
    /// A send is under way, so AUTH may have gone out.
    sending: bool,
    /// The dial was counted unanswered, at the deadline or after the send:
    /// the row holds from then on, so no later recipient may log in again.
    stepped: bool,
}

impl<'a> LoginWatch<'a> {
    fn new(dial: Option<&'a mut crate::login_gate::Dial>, deadline: std::time::Duration) -> Self {
        Self {
            dial,
            deadline,
            sending: false,
            stepped: false,
        }
    }

    /// Await `send`. While the dial marks its row (a password refused
    /// before), a send whose login is still unanswered at the deadline,
    /// counted from the start of the send with the connect, the greeting,
    /// EHLO and TLS in it, counts as one more step of the row's hold
    /// ([`crate::login_gate::Dial::unanswered`]) and goes on. lettre does not
    /// say whether AUTH went out, so every unanswered deadline is taken as
    /// possibly sent: on a slow link the row then holds before AUTH is
    /// written, and the IMAP login of a shared password waits rather than
    /// being refused beside it in the same step. The login cannot be told
    /// apart from the first recipient's upload, which this deadline must not
    /// cut, so the send keeps running, to the submission's own deadline sized
    /// to the message ([`SubmissionBudget`]), and its refusal or success,
    /// when it comes, is reported as usual.
    async fn answer_of<T>(&mut self, send: impl std::future::Future<Output = T>) -> T {
        self.sending = true;
        let sent = match self.dial.as_deref_mut().filter(|dial| dial.marked()) {
            None => send.await,
            Some(dial) => {
                tokio::pin!(send);
                tokio::select! {
                    sent = &mut send => sent,
                    () = tokio::time::sleep(self.deadline) => {
                        warn!(
                            "[send] the SMTP login got no answer within {:?}; the send goes \
                             on, and the other logins with its password are held as after a \
                             refusal",
                            self.deadline
                        );
                        dial.unanswered();
                        self.stepped = true;
                        send.await
                    }
                }
            }
        };
        self.sending = false;
        sent
    }

    /// The send ended, or was cancelled, with no answer about the login
    /// once AUTH may have gone out: while the dial marks its row (a password
    /// refused before), that is one more step of the row's hold
    /// ([`crate::login_gate::Dial::unanswered`]), as a deadline run out is.
    /// lettre does not say whether AUTH went out, so a reply or a lost
    /// connection at the greeting or EHLO counts as well; only what it raises
    /// before AUTH for certain does not ([`raised_before_auth`]).
    ///
    /// Answers whether the dial was counted unanswered, now or at the
    /// send's deadline: the row then holds, and [`submit_through`] stops
    /// rather than log in again with the password for each later
    /// recipient. A password never refused has no mark, and its send goes
    /// on.
    fn unanswered(&mut self) -> bool {
        if let Some(dial) = self.dial.as_deref_mut().filter(|dial| dial.marked()) {
            dial.unanswered();
            self.stepped = true;
        }
        self.stepped
    }

    /// The server answered past the login, so it took the password: the
    /// dial reports it at once, which resets the count and ends the mark,
    /// rather than after the last recipient, so the other logins of the
    /// password are not held while the rest of the send uploads.
    fn logged_in(&mut self) {
        if let Some(dial) = self.dial.take() {
            dial.accepted();
        }
    }
}

impl Drop for LoginWatch<'_> {
    fn drop(&mut self) {
        if self.sending {
            let _ = self.unanswered();
        }
    }
}

/// Whether lettre raised `err` before it could have written AUTH, so no
/// password reached the server: the connect (its `Connection error`, which
/// has no predicate of its own), the TLS handshake, a refusal of its own
/// (no AUTH mechanism in common, no STARTTLS offered) or a transport shut
/// down.
fn raised_before_auth(err: &lettre::transport::smtp::Error) -> bool {
    err.is_client()
        || err.is_tls()
        || err.is_transport_shutdown()
        || is_connection_setup_failure(err)
}

/// Whether `err` is lettre's `Connection error`, which it raises only while
/// it sets the connection up, before any SMTP command but STARTTLS: the
/// lookup, the connect (refused, or timed out at [`SMTP_CONNECT_TIMEOUT`])
/// and the TLS handshake, a certificate it does not trust included. The
/// kind has no predicate of its own, and a failed handshake is not
/// [`is_tls`](lettre::transport::smtp::Error::is_tls).
fn is_connection_setup_failure(err: &lettre::transport::smtp::Error) -> bool {
    err.to_string().starts_with("Connection error")
}

/// How the reason of a recipient the transport never reached ends.
const NOTHING_SENT: &str = "nothing was sent";

/// Why a connection to `server` (its host and port) was never set up, in
/// plain words ending in [`NOTHING_SENT`], or `None` when `err` is not a
/// [connection-setup failure](is_connection_setup_failure). The words are
/// only how the recipient reads: its [`RecipientVerdict::Unreached`] is
/// what the outbox records and what a client is told.
///
/// lettre's own text (`Connection error: Connection refused (os error
/// 111)`) names no server and reads like a connection lost mid-send, which
/// the outbox used to file as "no verdict", the server possibly holding
/// the message, though nothing reached it.
fn unreached_reason(err: &lettre::transport::smtp::Error, server: (&str, u16)) -> Option<String> {
    if !is_connection_setup_failure(err) {
        return None;
    }
    let (host, port) = server;
    let mut cause = std::error::Error::source(err);
    while let Some(inner) = cause {
        if let Some(io) = inner.downcast_ref::<std::io::Error>() {
            let text = io.to_string();
            if let Some(why) = text.strip_prefix("failed to lookup address information: ") {
                return Some(format!(
                    "could not look up the SMTP server {host}: {}; {NOTHING_SENT}",
                    first_lowercase(why)
                ));
            }
            let why = match io.kind() {
                std::io::ErrorKind::ConnectionRefused => "connection refused".to_string(),
                std::io::ErrorKind::TimedOut => "the connection timed out".to_string(),
                _ => first_lowercase(text.split(" (os error").next().unwrap_or(&text)),
            };
            return Some(format!(
                "could not connect to {host}:{port}: {why}; {NOTHING_SENT}"
            ));
        }
        cause = inner.source();
    }
    // No I/O error under it: lettre's own words, or the TLS library's.
    let mut text = err.to_string();
    while let Some(inner) = text.strip_prefix("Connection error: ") {
        text = inner.to_string();
    }
    if text.starts_with("could not resolve to any") {
        return Some(format!(
            "could not look up the SMTP server {host}: it has no address to connect to; \
             {NOTHING_SENT}"
        ));
    }
    if text.to_ascii_lowercase().contains("certificate") {
        // OpenSSL ends its text with the verification's reason in
        // parentheses, `(self-signed certificate)`; the rest is its codes.
        let detail = text
            .rfind(" (")
            .filter(|_| text.ends_with(')'))
            .map(|at| &text[at..])
            .unwrap_or_default();
        return Some(format!(
            "the SMTP server's certificate was not trusted{detail}; {NOTHING_SENT}"
        ));
    }
    Some(format!(
        "could not set up a secure connection to {host}:{port}: {text}; {NOTHING_SENT}"
    ))
}

/// `text` with its first letter lowercased, to follow a colon mid-sentence.
fn first_lowercase(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// What [`submit_through`] did: the verdict of each recipient, and the
/// server's answer when it refused the login. That the server took the login
/// (a recipient was delivered, or answered with a reply only a logged-in
/// session gets, [`answered_past_login`]) goes to the dial as it happens,
/// through [`LoginWatch::logged_in`].
struct Submitted {
    result: SendResult,
    login_refused: Option<String>,
}

/// Whether `err` comes from past the login, which the server then took: a
/// reply RFC 5321 gives MAIL, RCPT or DATA and never the greeting, EHLO or
/// AUTH (RFC 4954), or lettre's refusal of a message the server's EHLO does
/// not cover, raised before MAIL on a logged-in session. A `554`, which the
/// greeting may send, and a `421` or a lost connection, which may come
/// before the login, say nothing about it; a `550` is taken as past the
/// login, since only an EHLO refused outright gets one before it.
fn answered_past_login(err: &lettre::transport::smtp::Error) -> bool {
    if err.is_client() {
        let text = err.to_string();
        return text.contains("8BITMIME") || text.contains("SMTPUTF8");
    }
    err.status().is_some_and(|code| {
        matches!(
            u16::from(code),
            450 | 451 | 452 | 455 | 550 | 551 | 552 | 553 | 555
        )
    })
}

/// Whether an SMTP error is the server refusing the login itself (PERSO-296):
/// a `535`, RFC 4954's answer to credentials it does not take, or any
/// permanent reply carrying the enhanced code `5.7.8` (authentication
/// credentials invalid). A temporary failure (`454 4.7.0`) is not one, and
/// neither is any other refusal, which says nothing certain about the
/// password.
fn is_login_refusal(err: &lettre::transport::smtp::Error) -> bool {
    let Some(code) = err.status().filter(|_| err.is_permanent()) else {
        return false;
    };
    u16::from(code) == 535
        || words::reply_text(err)
            .unwrap_or_default()
            .split_whitespace()
            .any(|word| word == "5.7.8")
}

/// [`submit`]'s per-recipient loop over a transport already built.
///
/// A login the server refuses ends the loop: the login is the same for every
/// recipient, so the one refused and every one after it is left retryable
/// without asking the server again, and the refusal is handed back. So does
/// a login of a password refused before that got no answer, at the deadline
/// or when the send ended ([`LoginWatch::unanswered`], PERSO-307): the row
/// holds from then on, and every later recipient is left retryable rather
/// than sending the password again past the hold, one AUTH per recipient.
///
/// A server whose EHLO offers no `8BITMIME` gets the 7bit bytes of
/// [`seven_bit_fallback`] once lettre refuses the 8bit ones. lettre refuses
/// before `MAIL FROM`, so nothing of the message reached the server and the
/// retry is that recipient's first submission, not a second one; every later
/// recipient takes the 7bit bytes straight away.
///
/// Each recipient's submission ends at its `budget`
/// ([`SubmissionBudget`], PERSO-330) with no verdict, the server possibly
/// holding the message, and ends the loop too: every later recipient would
/// wait out a deadline of its own against a server that has stopped
/// answering, so each is left retryable, never tried.
///
/// `server` is the host and port `mailer` connects to, which a connection
/// never set up names in its reason ([`unreached_reason`]). A server it could
/// not reach for one recipient it cannot reach for the next either, so every
/// later recipient is left [`RecipientVerdict::Unreached`] with the same
/// reason rather than dialled again, each dial a connect timeout of its own
/// against a filtered port ([`SMTP_CONNECT_TIMEOUT`], PERSO-330).
async fn submit_through(
    built: &BuiltMessage,
    from_addr: &lettre::Address,
    server: (&str, u16),
    mailer: &AsyncSmtpTransport<Tokio1Executor>,
    mut watch: LoginWatch<'_>,
    budget: SubmissionBudget,
) -> Submitted {
    let mut seven_bit: Option<Vec<u8>> = None;
    let mut results = Vec::with_capacity(built.recipients.len());
    let mut login_refused = None;
    let mut login_unanswered = false;
    let mut out_of_time = false;
    let mut out_of_reach: Option<String> = None;

    for (addr, role) in &built.recipients {
        let stopped = if login_refused.is_some() {
            Some("not sent: the server refused the SMTP login")
        } else if login_unanswered {
            Some("not sent: the SMTP login got no answer")
        } else if out_of_time {
            Some("not sent: the SMTP server stopped answering")
        } else {
            None
        };
        if let Some(why) = stopped {
            results.push(RecipientResult {
                address: addr.clone(),
                role: *role,
                success: false,
                error: Some(why.to_string()),
                verdict: RecipientVerdict::Retryable,
            });
            continue;
        }
        let rcpt_addr: lettre::Address = match normalize_address_for_smtp(addr).parse::<Mailbox>() {
            Ok(mbox) => mbox.email,
            Err(e) => {
                let err_msg = format!("Invalid address '{}': {}", addr, e);
                error!("{}", err_msg);
                results.push(RecipientResult {
                    address: addr.clone(),
                    role: *role,
                    success: false,
                    error: Some(err_msg),
                    // Nothing about waiting turns an unparseable address into
                    // a deliverable one.
                    verdict: RecipientVerdict::Rejected,
                });
                continue;
            }
        };

        let envelope = match Envelope::new(Some(from_addr.clone()), vec![rcpt_addr]) {
            Ok(env) => env,
            Err(e) => {
                let err_msg = format!("Failed to create envelope for '{}': {}", addr, e);
                error!("{}", err_msg);
                results.push(RecipientResult {
                    address: addr.clone(),
                    role: *role,
                    success: false,
                    error: Some(err_msg),
                    verdict: RecipientVerdict::Rejected,
                });
                continue;
            }
        };

        // After the address checks, so an address no envelope can be built
        // from is still refused for good.
        if let Some(reason) = &out_of_reach {
            results.push(RecipientResult {
                address: addr.clone(),
                role: *role,
                success: false,
                error: Some(reason.clone()),
                verdict: RecipientVerdict::Unreached,
            });
            continue;
        }

        let wire = seven_bit.as_deref().unwrap_or(&built.raw);
        let mut sent = send_within(mailer, &envelope, wire, budget, &mut watch).await;
        if seven_bit.is_none()
            && sent
                .as_ref()
                .is_ok_and(|sent| sent.as_ref().is_err_and(is_8bitmime_refusal))
        {
            if let Some(fallback) = seven_bit_fallback(&built.raw) {
                warn!(
                    "[send] {} holds an 8bit message/rfc822 part and the SMTP server offers no \
                     8BITMIME; sending it as base64 application/octet-stream instead",
                    built.message_id
                );
                let wire = seven_bit.insert(fallback);
                sent = send_within(mailer, &envelope, wire, budget, &mut watch).await;
            }
        }
        let sent = match sent {
            Ok(sent) => sent,
            Err(deadline) => {
                // AUTH may have gone out with no answer, as when the
                // connection is lost; the loop ends either way.
                watch.unanswered();
                out_of_time = true;
                let err_msg = format!(
                    "no answer from the SMTP server within {}s; it may have taken the message",
                    deadline.as_secs()
                );
                error!("Failed to send to {} ({}): {}", addr, role, err_msg);
                results.push(RecipientResult {
                    address: addr.clone(),
                    role: *role,
                    success: false,
                    error: Some(err_msg),
                    verdict: RecipientVerdict::Unknown,
                });
                continue;
            }
        };
        match &sent {
            Ok(_) => watch.logged_in(),
            Err(e) if answered_past_login(e) => watch.logged_in(),
            Err(e) if is_login_refusal(e) => {}
            // Nothing went out with it, but a deadline run out during the
            // send counted the login all the same.
            Err(e) if raised_before_auth(e) => login_unanswered = watch.stepped,
            Err(_) => login_unanswered = watch.unanswered(),
        }
        if login_unanswered {
            warn!(
                "[send] the SMTP login of a password the server refused before got no answer; \
                 the recipients after {addr} are left for a later send"
            );
        }
        match sent {
            Ok(_) => {
                info!("Sent to {} ({})", addr, role);
                results.push(RecipientResult {
                    address: addr.clone(),
                    role: *role,
                    success: true,
                    error: None,
                    verdict: RecipientVerdict::Delivered,
                });
            }
            Err(e) if is_login_refusal(&e) => {
                warn!("The SMTP server refused the login: {e}");
                results.push(RecipientResult {
                    address: addr.clone(),
                    role: *role,
                    success: false,
                    error: Some("not sent: the server refused the SMTP login".to_string()),
                    verdict: RecipientVerdict::Retryable,
                });
                login_refused = Some(words::smtp_words(&e));
            }
            Err(e) => {
                error!("Failed to send to {} ({}): {}", addr, role, e);
                let (verdict, err_msg) = match unreached_reason(&e, server) {
                    Some(reason) => {
                        out_of_reach = Some(reason.clone());
                        (RecipientVerdict::Unreached, reason)
                    }
                    None => (smtp_failure_verdict(&e), words::smtp_words(&e)),
                };
                results.push(RecipientResult {
                    address: addr.clone(),
                    role: *role,
                    success: false,
                    verdict,
                    error: Some(err_msg),
                });
            }
        }
    }

    Submitted {
        result: SendResult { results },
        login_refused,
    }
}

/// One recipient's `send_raw` of `wire`, through `watch`, ended at the
/// deadline `budget` gives a message of its size: `Err` with that deadline
/// when the server gave no verdict by then.
///
/// Dropping lettre's `send_raw` past the connect hands its connection back
/// to the transport's pool unmarked as broken, mid-conversation; a later
/// `send_raw` on the same transport would write its `NOOP` into it.
/// [`submit_through`] sends nothing more after a deadline and [`submit`]
/// builds a transport per message, so nothing reuses it; when the transport
/// goes, lettre ends the connection with a `QUIT` whose answer it awaits in
/// a task of its own with no deadline, which a server silent for good holds
/// until it closes the connection.
async fn send_within(
    mailer: &AsyncSmtpTransport<Tokio1Executor>,
    envelope: &Envelope,
    wire: &[u8],
    budget: SubmissionBudget,
    watch: &mut LoginWatch<'_>,
) -> std::result::Result<
    std::result::Result<
        lettre::transport::smtp::response::Response,
        lettre::transport::smtp::Error,
    >,
    std::time::Duration,
> {
    let deadline = budget.for_message(wire.len());
    watch
        .answer_of(tokio::time::timeout(
            deadline,
            mailer.send_raw(envelope, wire),
        ))
        .await
        .map_err(|_| deadline)
}

/// lettre's refusal of a message with 8-bit octets to a server whose EHLO
/// offered no `8BITMIME`, raised before `MAIL FROM` is written
/// (`AsyncSmtpConnection::send`), so it is a client error and not a reply.
fn is_8bitmime_refusal(err: &lettre::transport::smtp::Error) -> bool {
    err.is_client() && err.to_string().contains("8BITMIME")
}

/// The SMTP resume and the durable send against a counting fake transport
/// (#0063 review of b1952fc4): no server, and nothing armed from the
/// environment leaking into the tests beside them.
#[cfg(test)]
mod smtp_durability_tests {
    use super::*;
    use crate::outbox::{self, OutboxState};
    use crate::store::{BlobStore, Store};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const ACCOUNT: &str = "smtp-acct";

    /// Takes every message: one 250 per recipient.
    #[derive(Default)]
    struct CountingSmtp(AtomicUsize);

    impl SmtpSubmit for CountingSmtp {
        fn submit(
            &self,
            built: &BuiltMessage,
            _smtp_config: &SmtpConfig,
        ) -> impl std::future::Future<Output = Result<SendResult>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            let results = built
                .recipients
                .iter()
                .map(|(address, role)| RecipientResult {
                    address: address.clone(),
                    role: *role,
                    success: true,
                    error: None,
                    verdict: RecipientVerdict::Delivered,
                })
                .collect();
            std::future::ready(Ok(SendResult { results }))
        }
    }

    impl CountingSmtp {
        fn calls(&self) -> usize {
            self.0.load(Ordering::SeqCst)
        }
    }

    /// Answers each submission with the next verdict of its script, the same
    /// verdict for every recipient, and keeps every recipient list it was
    /// handed.
    struct ScriptedSmtp {
        script: std::sync::Mutex<std::collections::VecDeque<RecipientVerdict>>,
        submitted: std::sync::Mutex<Vec<Vec<String>>>,
    }

    impl ScriptedSmtp {
        fn new(script: &[RecipientVerdict]) -> Self {
            Self {
                script: std::sync::Mutex::new(script.iter().copied().collect()),
                submitted: std::sync::Mutex::default(),
            }
        }

        fn submitted(&self) -> Vec<Vec<String>> {
            self.submitted.lock().unwrap().clone()
        }
    }

    impl SmtpSubmit for ScriptedSmtp {
        fn submit(
            &self,
            built: &BuiltMessage,
            _smtp_config: &SmtpConfig,
        ) -> impl std::future::Future<Output = Result<SendResult>> {
            let verdict = self
                .script
                .lock()
                .unwrap()
                .pop_front()
                .expect("a submission the script did not expect");
            self.submitted.lock().unwrap().push(
                built
                    .recipients
                    .iter()
                    .map(|(address, _)| address.clone())
                    .collect(),
            );
            let results = built
                .recipients
                .iter()
                .map(|(address, role)| RecipientResult {
                    address: address.clone(),
                    role: *role,
                    success: verdict == RecipientVerdict::Delivered,
                    error: (verdict != RecipientVerdict::Delivered).then(|| format!("{verdict:?}")),
                    verdict,
                })
                .collect();
            std::future::ready(Ok(SendResult { results }))
        }
    }

    /// Answers each recipient with the verdict its address is given, and
    /// delivers the others, keeping every recipient list it was handed.
    struct ByAddressSmtp {
        verdicts: Vec<(&'static str, RecipientVerdict)>,
        submitted: std::sync::Mutex<Vec<Vec<String>>>,
    }

    impl ByAddressSmtp {
        fn new(verdicts: &[(&'static str, RecipientVerdict)]) -> Self {
            Self {
                verdicts: verdicts.to_vec(),
                submitted: std::sync::Mutex::default(),
            }
        }

        fn submitted(&self) -> Vec<Vec<String>> {
            self.submitted.lock().unwrap().clone()
        }
    }

    impl SmtpSubmit for ByAddressSmtp {
        fn submit(
            &self,
            built: &BuiltMessage,
            _smtp_config: &SmtpConfig,
        ) -> impl std::future::Future<Output = Result<SendResult>> {
            self.submitted.lock().unwrap().push(
                built
                    .recipients
                    .iter()
                    .map(|(address, _)| address.clone())
                    .collect(),
            );
            let results = built
                .recipients
                .iter()
                .map(|(address, role)| {
                    let verdict = self
                        .verdicts
                        .iter()
                        .find(|(listed, _)| listed == address)
                        .map_or(RecipientVerdict::Delivered, |(_, verdict)| *verdict);
                    RecipientResult {
                        address: address.clone(),
                        role: *role,
                        success: verdict == RecipientVerdict::Delivered,
                        error: (verdict != RecipientVerdict::Delivered)
                            .then(|| format!("{verdict:?}")),
                        verdict,
                    }
                })
                .collect();
            std::future::ready(Ok(SendResult { results }))
        }
    }

    fn smtp_config() -> SmtpConfig {
        SmtpConfig {
            account: String::new(),
            host: "smtp.invalid".to_string(),
            port: 465,
            username: String::new(),
            password: String::new(),
            default_from: "me@example.com".to_string(),
            accept_invalid_certs: false,
        }
    }

    struct Outbox {
        dir: tempfile::TempDir,
        store: Store,
        blobs: BlobStore,
        /// An account of this outbox's own. [`SENDING`] is process-wide and
        /// keys a draft-less row by its id, which is 1 in every fresh store,
        /// so outboxes sharing one account name would take each other's send
        /// slots when tests run side by side, and a resume would skip its row
        /// while another test held `row:1` (PERSO-414).
        account: String,
    }

    impl Outbox {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
            let blobs = BlobStore::new(dir.path().join("blobs"));
            let account = format!("{ACCOUNT}-outbox-{}", NEXT.fetch_add(1, Ordering::Relaxed));
            Self {
                dir,
                store,
                blobs,
                account,
            }
        }

        fn built(message_id: &str, draft_key: Option<&str>) -> BuiltMessage {
            BuiltMessage {
                raw: format!("Message-ID: {message_id}\r\nSubject: x\r\n\r\nbody\r\n").into_bytes(),
                message_id: message_id.to_string(),
                recipients: vec![("bob@example.com".to_string(), RecipientRole::To)],
                from: "me@example.com".to_string(),
                draft_key: draft_key.map(str::to_string),
                draft_hash: None,
                server_copy: None,
            }
        }

        fn enqueue(&self, built: &BuiltMessage) -> i64 {
            outbox::enqueue(
                &self.store,
                &self.blobs,
                &self.account,
                None,
                &built.message_id,
                &built.raw,
                &outbox::Envelope {
                    from: built.from.clone(),
                    recipients: built.recipients.clone(),
                    draft_key: built.draft_key.clone(),
                    draft_hash: built.draft_hash.clone(),
                    ..Default::default()
                },
            )
            .unwrap()
        }

        fn row(&self, id: i64) -> outbox::OutboxRow {
            outbox::load(&self.store, id).unwrap().unwrap()
        }

        async fn resume(&self, smtp: &CountingSmtp) {
            let rows = outbox::pending_send_rows(&self.store, &self.account).unwrap();
            resubmit_rows(
                &self.store,
                &self.blobs,
                &self.account,
                &self.dir.path().join("drafts"),
                rows,
                outbox::unix_now(),
                &smtp_config(),
                smtp,
            )
            .await;
        }
    }

    /// The SMTP resume takes the slot `send_draft` holds for the same draft,
    /// so a row whose draft a send in this process is still working on is
    /// left alone, untouched, and submitted once the slot is free.
    #[tokio::test]
    async fn the_smtp_resume_leaves_a_row_whose_draft_is_being_sent() {
        let outbox = Outbox::new();
        let built = Outbox::built("<held@example.com>", Some("id:x"));
        let id = outbox.enqueue(&built);
        let before = outbox.row(id);
        let smtp = CountingSmtp::default();

        let held = SendAdmission::claim(&outbox.account, "id:x").expect("free");
        outbox.resume(&smtp).await;
        assert_eq!(smtp.calls(), 0, "a draft being sent is not resubmitted");
        let row = outbox.row(id);
        assert_eq!(row.state, OutboxState::PendingSend);
        assert_eq!(row.attempts, before.attempts);
        assert_eq!(row.updated, before.updated);
        assert_eq!(row.submission_started_at, None);

        drop(held);
        outbox.resume(&smtp).await;
        assert_eq!(smtp.calls(), 1);
        assert_eq!(outbox.row(id).state, OutboxState::Done);
    }

    /// Two outboxes never share a send slot: another test holding its own
    /// `row:1` leaves this outbox's `row:1` to its resume (PERSO-414).
    #[tokio::test]
    async fn another_outbox_holding_its_row_leaves_this_outbox_alone() {
        let other = Outbox::new();
        let outbox = Outbox::new();
        let id = outbox.enqueue(&Outbox::built("<own-slot@example.com>", None));
        let smtp = CountingSmtp::default();

        let _held = SendAdmission::claim(&other.account, &format!("row:{id}")).expect("free");
        outbox.resume(&smtp).await;
        assert_eq!(smtp.calls(), 1);
        assert_eq!(outbox.row(id).state, OutboxState::Done);
    }

    /// A Graph account with nothing queued but a discarded row's cleanup still
    /// builds its client on the tick, so the cleanup is carried out.
    #[test]
    fn a_graph_cleanup_alone_is_work_for_the_resume() {
        let outbox = Outbox::new();
        assert!(!graph_resume_owed(&outbox.store, &outbox.account).unwrap());
        let id = outbox.enqueue(&Outbox::built("<cleanup@example.com>", None));
        assert!(graph_resume_owed(&outbox.store, &outbox.account).unwrap());
        outbox::discard_graph(&outbox.store, &outbox.blobs, id).unwrap();
        assert!(
            graph_resume_owed(&outbox.store, &outbox.account).unwrap(),
            "the cleanup is owed"
        );
    }

    /// A row built from no draft is claimed under a slot of its own, `row:<id>`.
    #[tokio::test]
    async fn the_smtp_resume_claims_a_draftless_row_by_its_id() {
        let outbox = Outbox::new();
        let built = Outbox::built("<draftless@example.com>", None);
        let id = outbox.enqueue(&built);
        let smtp = CountingSmtp::default();

        let held = SendAdmission::claim(&outbox.account, &format!("row:{id}")).expect("free");
        outbox.resume(&smtp).await;
        assert_eq!(smtp.calls(), 0);

        drop(held);
        outbox.resume(&smtp).await;
        assert_eq!(smtp.calls(), 1);
    }

    /// A live SMTP send whose marker cannot be committed does not go out: the
    /// failure is a clean one, and the row stays submittable with no marker.
    #[tokio::test]
    async fn an_smtp_send_whose_marker_did_not_commit_sends_nothing() {
        let outbox = Outbox::new();
        let built = Outbox::built("<unmarked-smtp@example.com>", Some("id:y"));
        let row_id = outbox.enqueue(&built);
        outbox
            .store
            .conn()
            .execute_batch(
                "CREATE TRIGGER no_marker BEFORE UPDATE OF submission_started_at ON outbox
                 WHEN NEW.submission_started_at IS NOT NULL
                 BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END;",
            )
            .unwrap();
        let durable = DurableSend {
            store: Store::open(outbox.dir.path().join("store.sqlite3")).unwrap(),
            blobs: BlobStore::new(outbox.dir.path().join("blobs")),
            account: crate::config::AccountConfig {
                name: outbox.account.clone(),
                ..Default::default()
            },
            row_id,
        };
        let smtp = CountingSmtp::default();

        let refused = submit_durably(
            &outbox.account,
            Some(durable),
            &built,
            &smtp_config(),
            &smtp,
        )
        .await
        .err()
        .expect("the send is held back");

        assert!(
            refused.to_string().contains("nothing was sent"),
            "{refused:#}"
        );
        assert_eq!(smtp.calls(), 0);
        let row = outbox.row(row_id);
        assert_eq!(row.state, OutboxState::PendingSend);
        assert_eq!(row.submission_started_at, None);
        assert_eq!(row.attempts, 1, "a clean failure, under backoff");
    }

    /// `mp outbox retry` of a row whose first send may have arrived (no
    /// verdict came back), where every recipient refuses the retried send: the
    /// row is failed with no marker, so the draft can be corrected and sent
    /// again, and nothing submits the message a further time on its own.
    #[tokio::test]
    async fn a_retry_every_recipient_refuses_is_not_sent_and_leaves_the_draft_correctable() {
        let outbox = Outbox::new();
        let mut built = Outbox::built("<refused-retry@example.com>", Some("id:refused"));
        built
            .recipients
            .push(("carol@example.com".to_string(), RecipientRole::Cc));
        let row_id = outbox.enqueue(&built);
        let smtp = ScriptedSmtp::new(&[RecipientVerdict::Unknown, RecipientVerdict::Rejected]);
        let drafts = outbox.dir.path().join("drafts");
        let config = smtp_config();
        let resume_at = |now: i64| {
            let rows = outbox::pending_send_rows(&outbox.store, &outbox.account).unwrap();
            resubmit_rows(
                &outbox.store,
                &outbox.blobs,
                &outbox.account,
                &drafts,
                rows,
                now,
                &config,
                &smtp,
            )
        };

        // The first send loses its answer: parked, marker kept, the draft held.
        resume_at(outbox::unix_now()).await;
        let row = outbox.row(row_id);
        assert_eq!(row.state, OutboxState::Failed);
        assert!(row.submission_started_at.is_some());
        assert!(
            outbox::refuse_a_finished_draft(&outbox.store, &outbox.account, "id:refused", None)
                .is_err(),
            "a send that may have arrived holds the draft"
        );

        // The operator retries, and every recipient refuses this time.
        outbox::retry(&outbox.store, row_id).unwrap();
        resume_at(outbox::unix_now()).await;
        let row = outbox.row(row_id);
        assert_eq!(row.state, OutboxState::Failed, "not sent");
        assert_eq!(row.submission_started_at, None, "proof nothing went out");
        let envelope = row.envelope.unwrap();
        assert!(envelope.delivered.is_empty());
        assert_eq!(envelope.rejected.len(), 2);
        outbox::refuse_a_finished_draft(&outbox.store, &outbox.account, "id:refused", None)
            .expect("the draft can be corrected and sent again");

        // No later pass submits it again, whatever the clock says, and a
        // second retry finds no recipient left to try.
        resume_at(outbox::unix_now() + 86_400).await;
        assert_eq!(outbox.row(row_id).state, OutboxState::Failed);
        outbox::retry(&outbox.store, row_id).unwrap();
        resume_at(outbox::unix_now() + 86_400).await;
        let row = outbox.row(row_id);
        assert_eq!(row.state, OutboxState::Failed);
        assert_eq!(row.submission_started_at, None);
        let two = vec![
            "bob@example.com".to_string(),
            "carol@example.com".to_string(),
        ];
        assert_eq!(
            smtp.submitted(),
            vec![two.clone(), two],
            "two passes, no third"
        );
        assert!(outbox::pending_send_rows(&outbox.store, &outbox.account)
            .unwrap()
            .is_empty());
    }

    /// The rows a drain resubmits are its sweep's copies, and a drain
    /// outside the account's turn (`mp outbox retry`, a guarded `mp sync
    /// --mailbox`) may submit a row after that sweep read it: a resume
    /// holding the copy from before that pass sends neither to the
    /// recipient that pass delivered nor inside the backoff it armed, but
    /// decides on the row as it is now.
    #[tokio::test]
    async fn a_resume_holding_a_stale_copy_never_sends_again_to_a_recipient_who_has_it() {
        let outbox = Outbox::new();
        let mut built = Outbox::built("<stale-copy@example.com>", None);
        built.recipients = vec![
            ("alice@example.com".to_string(), RecipientRole::To),
            ("bob@example.com".to_string(), RecipientRole::To),
        ];
        let row_id = outbox.enqueue(&built);
        let smtp = ByAddressSmtp::new(&[("bob@example.com", RecipientVerdict::Retryable)]);
        let drafts = outbox.dir.path().join("drafts");
        let config = smtp_config();
        let resume = |rows, now| {
            resubmit_rows(
                &outbox.store,
                &outbox.blobs,
                &outbox.account,
                &drafts,
                rows,
                now,
                &config,
                &smtp,
            )
        };
        let swept = || {
            outbox::sweep_pending_sends(&outbox.store, &outbox.account)
                .unwrap()
                .resubmittable
        };
        let stale = swept();
        let now = outbox::unix_now();

        // Another drain's pass: alice takes it, bob is told to try later.
        resume(swept(), now).await;
        let row = outbox.row(row_id);
        assert_eq!(row.state, OutboxState::PendingSend);
        assert_eq!(
            row.envelope.as_ref().unwrap().delivered,
            ["alice@example.com"]
        );
        assert_eq!(row.attempts, 1);

        // The copy read before that pass: inside the backoff it armed,
        // nothing goes out.
        resume(stale.clone(), now).await;
        let both = vec![
            "alice@example.com".to_string(),
            "bob@example.com".to_string(),
        ];
        assert_eq!(smtp.submitted(), vec![both.clone()]);

        // Past it, bob alone. The backoff runs from the stamp that pass
        // wrote, which is past `now` when the clock ticked during it
        // (PERSO-414).
        let past_backoff = outbox.row(row_id).updated + outbox::backoff_secs(1);
        resume(stale, past_backoff).await;
        assert_eq!(
            smtp.submitted(),
            vec![both, vec!["bob@example.com".to_string()]],
            "alice is never sent the message twice"
        );
    }

    /// A send the drains retry whose day of retries ended after a sweep
    /// read it is not sent from that sweep's copy, which still reads it as
    /// within its day: it is left for the next sweep, which parks it, so
    /// nothing leaves more than a day after it was queued (PERSO-330).
    #[tokio::test]
    async fn a_resume_holding_a_stale_copy_never_sends_a_row_whose_day_ended_since() {
        let outbox = Outbox::new();
        let row_id = outbox.enqueue(&Outbox::built("<day-ended@example.com>", None));
        let smtp = ScriptedSmtp::new(&[RecipientVerdict::Unreached, RecipientVerdict::Delivered]);
        let drafts = outbox.dir.path().join("drafts");
        let config = smtp_config();
        let resume = |rows, now| {
            resubmit_rows(
                &outbox.store,
                &outbox.blobs,
                &outbox.account,
                &drafts,
                rows,
                now,
                &config,
                &smtp,
            )
        };
        let swept = || {
            outbox::sweep_pending_sends(&outbox.store, &outbox.account)
                .unwrap()
                .resubmittable
        };
        let now = outbox::unix_now();
        resume(swept(), now).await;
        assert!(outbox.row(row_id).retries_unreached());

        // Past the backoff that pass armed, from the stamp it wrote, so only
        // the end of the day holds the send back (PERSO-414).
        let past_backoff = outbox.row(row_id).updated + outbox::backoff_secs(1);
        let stale = swept();
        assert_eq!(stale.len(), 1, "within its day when the sweep read it");
        outbox
            .store
            .conn()
            .execute(
                "UPDATE outbox SET created = created - ?2 WHERE id = ?1",
                rusqlite::params![row_id, outbox::UNREACHED_RETRY_SECS + 60],
            )
            .unwrap();
        resume(stale, past_backoff).await;

        assert_eq!(smtp.submitted().len(), 1, "not sent after its day");
        assert_eq!(outbox.row(row_id).state, OutboxState::PendingSend);
        assert!(swept().is_empty());
        let row = outbox.row(row_id);
        assert_eq!(row.state, OutboxState::Failed);
        assert!(row.retry_stopped());
    }

    /// A marker write the store skips without an error (the row was no
    /// longer `pending_send`, or a write that silently did not land) holds
    /// the send back too, on the live send and on the resume alike.
    #[tokio::test]
    async fn an_smtp_send_whose_marker_did_not_land_sends_nothing() {
        let outbox = Outbox::new();
        let built = Outbox::built("<unlanded-smtp@example.com>", Some("id:z"));
        let row_id = outbox.enqueue(&built);
        outbox
            .store
            .conn()
            .execute_batch(
                "CREATE TRIGGER skip_marker BEFORE UPDATE OF submission_started_at ON outbox
                 WHEN NEW.submission_started_at IS NOT NULL
                 BEGIN SELECT RAISE(IGNORE); END;",
            )
            .unwrap();
        let durable = DurableSend {
            store: Store::open(outbox.dir.path().join("store.sqlite3")).unwrap(),
            blobs: BlobStore::new(outbox.dir.path().join("blobs")),
            account: crate::config::AccountConfig {
                name: outbox.account.clone(),
                ..Default::default()
            },
            row_id,
        };
        let smtp = CountingSmtp::default();

        let refused = submit_durably(
            &outbox.account,
            Some(durable),
            &built,
            &smtp_config(),
            &smtp,
        )
        .await
        .err()
        .expect("the send is held back");
        assert!(
            refused.to_string().contains("nothing was sent"),
            "{refused:#}"
        );
        assert_eq!(smtp.calls(), 0);

        // Past the backoff of that clean failure, so the resume takes the row.
        let rows = outbox::pending_send_rows(&outbox.store, &outbox.account).unwrap();
        resubmit_rows(
            &outbox.store,
            &outbox.blobs,
            &outbox.account,
            &outbox.dir.path().join("drafts"),
            rows,
            outbox::unix_now() + 86_400,
            &smtp_config(),
            &smtp,
        )
        .await;
        assert_eq!(smtp.calls(), 0, "the resume holds it back as well");
        let row = outbox.row(row_id);
        assert_eq!(row.state, OutboxState::PendingSend);
        assert_eq!(row.submission_started_at, None);
    }

    /// A plain-TCP SMTP server on localhost that offers `AUTH PLAIN` and
    /// refuses every login with `535 5.7.8`, as a server answers a wrong
    /// password, counting the logins it was asked.
    async fn refusing_smtp() -> (u16, std::sync::Arc<AtomicUsize>) {
        smtp_server(
            b"535 5.7.8 Authentication credentials invalid\r\n",
            b"250 OK\r\n",
        )
        .await
    }

    /// What [`smtp_server`] answers a login with to close the connection
    /// instead, with no reply, as a server that drops a bad password's
    /// connection does (PERSO-307).
    const HANG_UP: &[u8] = b"(hang up)";

    /// A plain-TCP SMTP server on localhost that offers `AUTH PLAIN`, answers
    /// every login with `auth` (or hangs up on it, [`HANG_UP`]) and every
    /// recipient with `rcpt`, counting the logins it was asked.
    async fn smtp_server(
        auth: &'static [u8],
        rcpt: &'static [u8],
    ) -> (u16, std::sync::Arc<AtomicUsize>) {
        smtp_server_greeting_after(std::time::Duration::ZERO, auth, rcpt).await
    }

    /// [`smtp_server`], greeting each connection only after `delay`: a slow
    /// link or a slow server before the login.
    async fn smtp_server_greeting_after(
        delay: std::time::Duration,
        auth: &'static [u8],
        rcpt: &'static [u8],
    ) -> (u16, std::sync::Arc<AtomicUsize>) {
        smtp_server_greeting_when(move || tokio::time::sleep(delay), auth, rcpt).await
    }

    /// [`smtp_server`], greeting each connection only once the test sends
    /// `true` on the returned gate: a greeting late for as long as the test
    /// needs, with no time to race.
    async fn smtp_server_greeting_on_release(
        auth: &'static [u8],
        rcpt: &'static [u8],
    ) -> (
        u16,
        std::sync::Arc<AtomicUsize>,
        tokio::sync::watch::Sender<bool>,
    ) {
        let (release, gate) = tokio::sync::watch::channel(false);
        let (port, logins) = smtp_server_greeting_when(
            move || {
                let mut gate = gate.clone();
                async move {
                    let _ = gate.wait_for(|released| *released).await;
                }
            },
            auth,
            rcpt,
        )
        .await;
        (port, logins, release)
    }

    /// [`smtp_server`], greeting each connection once the future `greet`
    /// makes for it is done.
    async fn smtp_server_greeting_when<G, F>(
        greet: G,
        auth: &'static [u8],
        rcpt: &'static [u8],
    ) -> (u16, std::sync::Arc<AtomicUsize>)
    where
        G: Fn() -> F + Send + 'static,
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let logins = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = logins.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let logins = counted.clone();
                let greeting = greet();
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut lines = BufReader::new(read);
                    greeting.await;
                    let _ = write.write_all(b"220 fake ESMTP\r\n").await;
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if lines.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        let verb = line
                            .split(' ')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .to_ascii_uppercase();
                        let reply: &[u8] = match verb.as_str() {
                            "EHLO" => b"250-fake\r\n250 AUTH PLAIN LOGIN\r\n",
                            "AUTH" => {
                                logins.fetch_add(1, Ordering::SeqCst);
                                if auth == HANG_UP {
                                    return;
                                }
                                auth
                            }
                            "RCPT" => rcpt,
                            "QUIT" => {
                                let _ = write.write_all(b"221 bye\r\n").await;
                                return;
                            }
                            _ => b"250 OK\r\n",
                        };
                        if write.write_all(reply).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (port, logins)
    }

    /// The real submission, [`submit_over`], against a server on localhost
    /// over plain TCP, logging in with the configuration's password.
    struct ServerSmtp;

    impl SmtpSubmit for ServerSmtp {
        fn submit(
            &self,
            built: &BuiltMessage,
            smtp_config: &SmtpConfig,
        ) -> impl std::future::Future<Output = Result<SendResult>> {
            let mailer = server_mailer(smtp_config);
            async move { submit_over(built, smtp_config, &mailer).await }
        }
    }

    /// A plain-TCP transport to `smtp_config`'s server on localhost, logging
    /// in with `AUTH PLAIN` and the configuration's password.
    fn server_mailer(smtp_config: &SmtpConfig) -> AsyncSmtpTransport<Tokio1Executor> {
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous("127.0.0.1")
            .port(smtp_config.port)
            .credentials(Credentials::new(
                smtp_config.username.clone(),
                smtp_config.password.clone(),
            ))
            .authentication(vec![
                lettre::transport::smtp::authentication::Mechanism::Plain,
            ])
            .build()
    }

    /// A plain-TCP SMTP server on localhost that takes every login and the
    /// first recipient and never answers a recipient after it, counting the
    /// recipients it was given: a send still uploading once its login was
    /// answered.
    async fn stalling_smtp() -> (u16, std::sync::Arc<AtomicUsize>) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let rcpts = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = rcpts.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let rcpts = counted.clone();
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut lines = BufReader::new(read);
                    let _ = write.write_all(b"220 fake ESMTP\r\n").await;
                    let mut line = String::new();
                    let mut data = false;
                    loop {
                        line.clear();
                        if lines.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        if data {
                            if line == ".\r\n" {
                                data = false;
                                let _ = write.write_all(b"250 queued\r\n").await;
                            }
                            continue;
                        }
                        let verb = line.split(' ').next().unwrap_or("").trim();
                        let reply: &[u8] = match verb.to_ascii_uppercase().as_str() {
                            "EHLO" => b"250-fake\r\n250 AUTH PLAIN LOGIN\r\n",
                            "AUTH" => b"235 2.7.0 Authentication successful\r\n",
                            "RCPT" if rcpts.fetch_add(1, Ordering::SeqCst) > 0 => b"",
                            "DATA" => {
                                data = true;
                                b"354 go ahead\r\n"
                            }
                            "QUIT" => b"221 bye\r\n",
                            _ => b"250 OK\r\n",
                        };
                        if write.write_all(reply).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (port, rcpts)
    }

    /// PERSO-296: an SMTP submission ends its dial's mark, and resets the
    /// count, at the first reply past the login, not after the last
    /// recipient, so the IMAP tick and watcher of a shared password are not
    /// held while the rest of a large send uploads.
    #[tokio::test]
    async fn an_smtp_login_answered_ends_the_mark_before_the_last_recipient() {
        use crate::login_gate::{self, Login, LoginRejected};
        let (port, rcpts) = stalling_smtp().await;
        let config = refused_config(port);
        let login = Login::Smtp(config.login());
        let refusal = LoginRejected::new(
            mp_protocol::account::RejectedLogin::Smtp,
            "535 5.7.8".into(),
        );
        login_gate::record(&login, &config.password, &refusal);
        login_gate::forget(&login);

        let mut built = Outbox::built("<two-recipients@example.com>", Some("id:two"));
        built
            .recipients
            .push(("carol@example.com".to_string(), RecipientRole::Cc));
        let sending = {
            let config = config.clone();
            tokio::spawn(async move { ServerSmtp.submit(&built, &config).await })
        };
        while rcpts.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            !sending.is_finished(),
            "the second recipient is still under way"
        );
        assert_eq!(
            login_gate::in_a_row_for_test(&login, &config.password),
            0,
            "the login the server took reset the count"
        );
        assert!(
            login_gate::dial(&login, &config.password).is_ok(),
            "the row is free while the send goes on"
        );
        sending.abort();
    }

    /// A refused SMTP row for `config`'s user and password whose hold the
    /// user just ended, so the next dial marks it in flight.
    fn refused_and_released(config: &SmtpConfig) -> crate::login_gate::Login {
        use crate::login_gate::{self, Login, LoginRejected};
        let login = Login::Smtp(config.login());
        let refusal = LoginRejected::new(
            mp_protocol::account::RejectedLogin::Smtp,
            "535 5.7.8".into(),
        );
        login_gate::record(&login, &config.password, &refusal);
        login_gate::forget(&login);
        login
    }

    /// A localhost port whose connects never complete: the kernel drops the
    /// SYN of every connect, as a black-holed host does, for as long as the
    /// returned guard lives. On macOS that is a socket bound and never
    /// listened on; a full listen queue resets a connect there, and
    /// `listen(0)` queues `somaxconn` connects anyway.
    #[cfg(target_os = "macos")]
    fn black_holed_port() -> (u16, tokio::net::TcpSocket) {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = socket.local_addr().unwrap();
        let probe =
            std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(200))
                .expect_err("a connect to the port never completes");
        assert_eq!(probe.kind(), std::io::ErrorKind::TimedOut, "{probe}");
        (addr.port(), socket)
    }

    /// A localhost port whose connects never complete: a listener with no
    /// backlog that accepts nothing, its queue filled, so the kernel drops
    /// the SYN of every later connect as a black-holed host does. Linux
    /// refuses a connect to a socket bound and never listened on, the macOS
    /// black hole. The returned sockets keep it so.
    #[cfg(not(target_os = "macos"))]
    fn black_holed_port() -> (u16, (Vec<std::net::TcpStream>, tokio::net::TcpListener)) {
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let listener = socket.listen(0).unwrap();
        let addr = listener.local_addr().unwrap();
        let mut queued = Vec::new();
        loop {
            match std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(200))
            {
                Ok(stream) => queued.push(stream),
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => break,
                Err(e) => panic!("filling the backlog: {e}"),
            }
            assert!(queued.len() < 16, "the backlog never filled");
        }
        (addr.port(), (queued, listener))
    }

    /// PERSO-296: an SMTP connect that never completes fails at the
    /// transport's connect timeout, before the login deadline, so it counts
    /// as no step of a refused password's hold: nothing reached the server.
    /// The transport kept lettre's 60 s default, which the login deadline,
    /// started before the DNS lookup, outran, and a link down stepped the
    /// hold of the shared IMAP password to 10 minutes and then an hour.
    #[tokio::test]
    async fn an_smtp_connect_that_never_completes_is_no_step_of_the_hold() {
        use crate::login_gate;
        let (port, _black_hole) = black_holed_port();
        let config = refused_config(port);
        let login = refused_and_released(&config);

        let built = Outbox::built("<black-hole@example.com>", Some("id:black-hole"));
        let sending = {
            let config = config.clone();
            tokio::spawn(async move {
                let mailer =
                    build_smtp_transport_with(&config, std::time::Duration::from_millis(300))
                        .unwrap();
                submit_over_within(&built, &config, &mailer, std::time::Duration::from_secs(1))
                    .await
            })
        };
        let finished = tokio::time::timeout(std::time::Duration::from_secs(3), sending).await;
        assert!(finished.is_ok(), "the connect failed at its own timeout");
        assert_eq!(
            login_gate::in_a_row_for_test(&login, &config.password),
            1,
            "a connect that never completed counts nothing"
        );
        assert!(login_gate::dial(&login, &config.password).is_ok());
    }

    /// PERSO-296: an SMTP login of a password refused before, unanswered by
    /// the deadline, counts as one more step of the password's hold, while
    /// the send goes on: the other dials of the row (the IMAP tick and
    /// watcher of a shared password) are held from then on, as after a
    /// refusal. It used to free the row with nothing counted.
    #[tokio::test]
    async fn an_smtp_login_unanswered_by_the_deadline_is_a_step_of_its_hold() {
        use crate::login_gate;
        // An empty answer to AUTH is none at all.
        let (port, logins) = smtp_server(b"", b"250 OK\r\n").await;
        let config = refused_config(port);
        let login = refused_and_released(&config);

        let built = Outbox::built("<silent-auth@example.com>", Some("id:silent-auth"));
        let started = std::time::Instant::now();
        let sending = {
            let config = config.clone();
            tokio::spawn(async move {
                let mailer = server_mailer(&config);
                submit_over_within(&built, &config, &mailer, std::time::Duration::from_secs(1))
                    .await
            })
        };
        while logins.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            login_gate::dial(&login, &config.password).is_err(),
            "the unanswered login holds the row until the deadline"
        );
        tokio::time::sleep_until((started + std::time::Duration::from_millis(1500)).into()).await;
        assert!(!sending.is_finished(), "the send goes on");
        let held = login_gate::dial(&login, &config.password)
            .err()
            .expect("past the deadline the row holds as after a refusal");
        assert!(held.from_list());
        assert_eq!(login_gate::in_a_row_for_test(&login, &config.password), 2);
        sending.abort();
    }

    /// PERSO-296, the slow link: the SMTP deadline runs from the start of the
    /// send, connection included, so a greeting that comes late can use it
    /// up before AUTH is sent. The row then holds as after a refusal, so the
    /// IMAP login of the shared password is held rather than sent beside the
    /// late AUTH, and the server's refusal of that AUTH is the same step: one
    /// wrong password is refused once per step. It used to free the row, and
    /// the IMAP tick and the late AUTH were refused twice in one step.
    #[tokio::test]
    async fn a_slow_greeting_past_the_deadline_holds_the_imap_login_of_a_shared_password() {
        use crate::login_gate::{self, login_rejected, Login};
        let (port, logins, greet) = smtp_server_greeting_on_release(
            b"535 5.7.8 Authentication credentials invalid\r\n",
            b"250 OK\r\n",
        )
        .await;
        let config = refused_config(port);
        let smtp = refused_and_released(&config);
        let imap = Login::Imap(config.login());

        let built = Outbox::built("<slow-greeting@example.com>", Some("id:slow-greeting"));
        let sending = {
            let config = config.clone();
            tokio::spawn(async move {
                let mailer = server_mailer(&config);
                submit_over_within(
                    &built,
                    &config,
                    &mailer,
                    std::time::Duration::from_millis(300),
                )
                .await
            })
        };
        let waiting = std::time::Instant::now();
        while login_gate::in_a_row_for_test(&smtp, &config.password) < 2 {
            assert!(
                waiting.elapsed() < std::time::Duration::from_secs(30),
                "the deadline counts the unanswered login as a step"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(logins.load(Ordering::SeqCst), 0, "AUTH is not sent yet");
        let held = login_gate::dial(&imap, &config.password)
            .err()
            .expect("the IMAP login of the shared password is held, not sent");
        assert!(held.from_list());

        greet.send(true).expect("the server waits to greet");
        let sent = sending.await.expect("the send ran");
        let err = sent.expect_err("the server refused the login");
        assert!(login_rejected(&err).is_some(), "{err:#}");
        assert_eq!(logins.load(Ordering::SeqCst), 1);
        assert_eq!(
            login_gate::in_a_row_for_test(&smtp, &config.password),
            2,
            "the late refusal is the step the unanswered login counted"
        );
    }

    /// PERSO-307: an SMTP login of a password refused before that ends with
    /// neither a reply past the login nor a refusal (the connection closed
    /// on AUTH with no reply, a temporary `454`) counts as one more step of
    /// the password's hold, as one unanswered by the deadline does: lettre
    /// does not say whether AUTH went out, and the missing answer may well
    /// have been a refusal. It used to count nothing, so a server that drops
    /// a bad password's connection was sent it again on every drain.
    #[tokio::test]
    async fn an_smtp_login_ending_without_an_answer_is_a_step_of_its_hold() {
        use crate::login_gate::{self, login_rejected};
        for auth in [
            HANG_UP,
            b"454 4.7.0 Temporary authentication failure\r\n".as_slice(),
        ] {
            let (port, logins) = smtp_server(auth, b"250 OK\r\n").await;
            let config = refused_config(port);
            let login = refused_and_released(&config);

            let built = Outbox::built("<cut-off@example.com>", Some("id:cut-off"));
            let mailer = server_mailer(&config);
            let sent =
                submit_over_within(&built, &config, &mailer, std::time::Duration::from_secs(5))
                    .await;
            let shown = String::from_utf8_lossy(auth);
            if let Err(e) = &sent {
                assert!(login_rejected(e).is_none(), "{shown}: no refusal: {e:#}");
            }
            assert_eq!(logins.load(Ordering::SeqCst), 1, "{shown}");
            assert_eq!(
                login_gate::in_a_row_for_test(&login, &config.password),
                2,
                "{shown}: a step of the hold"
            );
            let held = login_gate::dial(&login, &config.password)
                .err()
                .unwrap_or_else(|| panic!("{shown}: the row holds as after a refusal"));
            assert!(held.from_list(), "{shown}");
        }
    }

    /// A message to three recipients, bob, carol and dave.
    fn three_recipients(message_id: &str) -> BuiltMessage {
        let mut built = Outbox::built(message_id, Some(message_id));
        built.recipients.extend([
            ("carol@example.com".to_string(), RecipientRole::Cc),
            ("dave@example.com".to_string(), RecipientRole::Cc),
        ]);
        built
    }

    /// The verdicts of recipients 2 and 3 when the send stopped at the
    /// first one's unanswered login: retryable, with nothing sent.
    fn assert_stopped_after_the_first(result: &SendResult) {
        assert_eq!(result.results.len(), 3);
        for later in &result.results[1..] {
            assert_eq!(later.verdict, RecipientVerdict::Retryable, "{later:?}");
            assert_eq!(
                later.error.as_deref(),
                Some("not sent: the SMTP login got no answer"),
                "{later:?}"
            );
        }
    }

    /// PERSO-307 review: a send to three recipients whose login of a
    /// password refused before ends without an answer stops there, as a
    /// refused login does: the step was counted once, and asking again with
    /// the same password for each later recipient would only send it past
    /// the hold it just started. Recipients 2 and 3 stay retryable.
    #[tokio::test]
    async fn an_smtp_login_of_a_refused_password_ending_without_an_answer_stops_the_send() {
        use crate::login_gate;
        let (port, logins) = smtp_server(HANG_UP, b"250 OK\r\n").await;
        let config = refused_config(port);
        let login = refused_and_released(&config);

        let built = three_recipients("<stopped@example.com>");
        let mailer = server_mailer(&config);
        let result = submit_over(&built, &config, &mailer)
            .await
            .expect("no refusal");
        assert_eq!(logins.load(Ordering::SeqCst), 1, "one login reached it");
        assert_eq!(
            login_gate::in_a_row_for_test(&login, &config.password),
            2,
            "one step of the hold"
        );
        assert_ne!(
            result.results[0].error.as_deref(),
            Some("not sent: the SMTP login got no answer"),
            "the first recipient keeps its own error"
        );
        assert_stopped_after_the_first(&result);
    }

    /// PERSO-307 review, the deadline: a login of a password refused before
    /// still unanswered at the deadline is a step of its hold, and when the
    /// send then ends without an answer the loop stops there too, rather
    /// than logging in again for each later recipient.
    #[tokio::test]
    async fn an_smtp_login_past_the_deadline_ending_without_an_answer_stops_the_send() {
        use crate::login_gate;
        let (port, logins) = smtp_server_greeting_after(
            std::time::Duration::from_millis(500),
            HANG_UP,
            b"250 OK\r\n",
        )
        .await;
        let config = refused_config(port);
        let login = refused_and_released(&config);

        let built = three_recipients("<stopped-late@example.com>");
        let mailer = server_mailer(&config);
        let result = submit_over_within(
            &built,
            &config,
            &mailer,
            std::time::Duration::from_millis(200),
        )
        .await
        .expect("no refusal");
        assert_eq!(logins.load(Ordering::SeqCst), 1, "one login reached it");
        assert_eq!(
            login_gate::in_a_row_for_test(&login, &config.password),
            2,
            "one step of the hold"
        );
        assert_stopped_after_the_first(&result);
    }

    /// An SMTP login of a password never refused that ends with no answer
    /// records nothing, and the send goes on to the next recipient, which
    /// logs in again.
    #[tokio::test]
    async fn an_smtp_login_of_a_password_never_refused_ending_without_an_answer_records_nothing() {
        use crate::login_gate::{self, Login};
        let (port, logins) = smtp_server(HANG_UP, b"250 OK\r\n").await;
        let config = refused_config(port);
        let login = Login::Smtp(config.login());

        let built = three_recipients("<fresh-cut-off@example.com>");
        let mailer = server_mailer(&config);
        let result = submit_over(&built, &config, &mailer)
            .await
            .expect("no refusal");
        assert_eq!(logins.load(Ordering::SeqCst), 3, "one login per recipient");
        assert!(
            result.results.iter().all(|r| !r.success
                && r.error.as_deref() != Some("not sent: the SMTP login got no answer")),
            "{result:?}"
        );
        assert_eq!(
            login_gate::in_a_row_for_test(&login, &config.password),
            0,
            "nothing recorded"
        );
        assert!(login_gate::dial(&login, &config.password).is_ok());
    }

    /// PERSO-307: an SMTP send of a password refused before, cancelled once
    /// its AUTH reached the server and before any answer, counts as one more
    /// step of the password's hold. It used to free the row with nothing
    /// counted.
    #[tokio::test]
    async fn an_smtp_send_cancelled_after_auth_is_a_step_of_its_hold() {
        use crate::login_gate;
        // An empty answer to AUTH is none at all.
        let (port, logins) = smtp_server(b"", b"250 OK\r\n").await;
        let config = refused_config(port);
        let login = refused_and_released(&config);

        let built = Outbox::built("<cancelled@example.com>", Some("id:cancelled"));
        let sending = {
            let config = config.clone();
            tokio::spawn(async move {
                let mailer = server_mailer(&config);
                submit_over_within(&built, &config, &mailer, std::time::Duration::from_secs(30))
                    .await
            })
        };
        while logins.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        sending.abort();
        assert!(sending.await.is_err_and(|e| e.is_cancelled()));
        assert_eq!(
            login_gate::in_a_row_for_test(&login, &config.password),
            2,
            "a step of the hold"
        );
        let held = login_gate::dial(&login, &config.password)
            .err()
            .expect("the row holds as after a refusal");
        assert!(held.from_list());
    }

    /// The SMTP configuration of `port`'s server, with a password it refuses.
    fn refused_config(port: u16) -> SmtpConfig {
        // An account and a user of its own per call, since the list keys a
        // refused password by the user, it is one for the whole process,
        // and the OS gives a later test's server the port of an earlier one.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        SmtpConfig {
            account: format!("{ACCOUNT}-refused-{n}"),
            host: "127.0.0.1".to_string(),
            port,
            username: format!("alice-{n}@example.com"),
            password: "the-password-of-yesterday".to_string(),
            default_from: "me@example.com".to_string(),
            accept_invalid_certs: false,
        }
    }

    /// PERSO-414: a server the OS gives the port an earlier test's server
    /// had inherits none of its refusals: the list is one for the whole
    /// process, and a test that found its fresh password held, or counted
    /// one step too many, was reading the earlier test's row.
    #[test]
    fn a_refusal_left_on_a_port_reaches_no_later_server_on_it() {
        use crate::login_gate::{self, Login};
        let earlier = refused_config(4242);
        refused_and_released(&earlier);
        let later = refused_config(4242);
        assert_eq!(
            login_gate::in_a_row_for_test(&Login::Smtp(later.login()), &later.password),
            0
        );
    }

    /// PERSO-296: an SMTP login the server takes resets the count of its
    /// refusals in a row even when every recipient is refused after it: the
    /// server took the password, so its next refusal is the first of a new
    /// row, held 2 minutes rather than 10.
    #[tokio::test]
    async fn a_login_taken_with_every_recipient_refused_resets_the_count() {
        let (port, logins) = smtp_server(
            b"235 2.7.0 Authentication successful\r\n",
            b"550 5.1.1 No such user\r\n",
        )
        .await;
        let config = refused_config(port);
        let login = crate::login_gate::Login::Smtp(config.login());
        let refusal = crate::login_gate::LoginRejected::new(
            mp_protocol::account::RejectedLogin::Smtp,
            "535 5.7.8".into(),
        );
        crate::login_gate::record(&login, &config.password, &refusal);
        crate::login_gate::forget(&login);
        assert_eq!(
            crate::login_gate::in_a_row_for_test(&login, &config.password),
            1
        );

        let built = Outbox::built("<all-refused@example.com>", Some("id:all-refused"));
        let result = ServerSmtp.submit(&built, &config).await.expect("a result");
        assert!(!result.any_succeeded(), "{:?}", result.results);
        assert_eq!(logins.load(Ordering::SeqCst), 1);
        assert_eq!(
            crate::login_gate::in_a_row_for_test(&login, &config.password),
            0,
            "the login the server took reset the count"
        );
    }

    /// PERSO-296: a server that refuses the SMTP login is asked once, not
    /// once per recipient, and the queued message stays queued, with no
    /// attempt spent and no recipient recorded as refused; the drains after
    /// it do not ask the server again while the refusal is held, and once it
    /// is let go the next drain asks again. It used to log in once per
    /// recipient, on every drain, and park the message `failed` as refused by
    /// every recipient.
    #[tokio::test]
    async fn a_refused_smtp_login_keeps_the_message_queued_and_is_not_asked_again() {
        let (port, logins) = refusing_smtp().await;
        let config = refused_config(port);
        let outbox = Outbox::new();
        let mut built = Outbox::built("<refused-login@example.com>", Some("id:refused-login"));
        built
            .recipients
            .push(("carol@example.com".to_string(), RecipientRole::Cc));
        let row_id = outbox.enqueue(&built);
        let drafts = outbox.dir.path().join("drafts");
        let resume = |now: i64| {
            let rows = outbox::pending_send_rows(&outbox.store, &outbox.account).unwrap();
            resubmit_rows(
                &outbox.store,
                &outbox.blobs,
                &outbox.account,
                &drafts,
                rows,
                now,
                &config,
                &ServerSmtp,
            )
        };

        resume(outbox::unix_now()).await;
        assert_eq!(
            logins.load(Ordering::SeqCst),
            1,
            "one login, not one per recipient"
        );
        let row = outbox.row(row_id);
        assert_eq!(row.state, OutboxState::PendingSend, "{:?}", row.last_error);
        assert_eq!(row.attempts, 0, "the refusal spends no attempt");
        assert_eq!(row.submission_started_at, None);
        let envelope = row.envelope.unwrap();
        assert!(envelope.rejected.is_empty(), "{:?}", envelope.rejected);
        assert!(envelope.delivered.is_empty());
        assert!(
            row.last_error
                .as_deref()
                .is_some_and(|e| e.contains("SMTP login failed") && e.contains("535")),
            "{:?}",
            row.last_error
        );
        let login = crate::login_gate::Login::Smtp(config.login());
        assert!(crate::login_gate::is_refused(&login));

        resume(outbox::unix_now() + 86_400).await;
        assert_eq!(
            logins.load(Ordering::SeqCst),
            1,
            "a held refusal is not asked again"
        );
        assert_eq!(outbox.row(row_id).state, OutboxState::PendingSend);

        crate::login_gate::forget(&login);
        resume(outbox::unix_now() + 86_400).await;
        assert_eq!(logins.load(Ordering::SeqCst), 2, "asked again once let go");
        let row = outbox.row(row_id);
        assert_eq!(row.state, OutboxState::PendingSend);
        assert_eq!(row.attempts, 0);
    }

    /// A live send the server refuses the SMTP login of fails, saying the
    /// message is queued and naming the command that sets the SMTP password;
    /// its row stays queued with no attempt spent.
    #[tokio::test]
    async fn a_live_send_refused_at_the_smtp_login_says_it_is_queued_and_how_to_fix_it() {
        let (port, logins) = refusing_smtp().await;
        let config = refused_config(port);
        let outbox = Outbox::new();
        let built = Outbox::built("<refused-live@example.com>", Some("id:refused-live"));
        let durable = DurableSend {
            store: Store::open(outbox.dir.path().join("store.sqlite3")).unwrap(),
            blobs: BlobStore::new(outbox.dir.path().join("blobs")),
            account: crate::config::AccountConfig {
                name: outbox.account.clone(),
                ..Default::default()
            },
            row_id: outbox.enqueue(&built),
        };
        let row_id = durable.row_id;

        let refused = submit_durably(&outbox.account, Some(durable), &built, &config, &ServerSmtp)
            .await
            .err()
            .expect("the login is refused");
        let message = format!("{refused:#}");
        assert!(
            message.contains("the message waits in the outbox")
                && message.contains(&crate::login_gate::rejected_detail(
                    &outbox.account,
                    mp_protocol::account::RejectedLogin::Smtp,
                    None
                )),
            "{message}"
        );
        assert_eq!(logins.load(Ordering::SeqCst), 1);
        let row = outbox.row(row_id);
        assert_eq!(row.state, OutboxState::PendingSend);
        assert_eq!(row.attempts, 0);
        assert_eq!(row.submission_started_at, None);
    }

    /// Takes every message, but only once released: the few seconds a live
    /// SMTP session spends between `MAIL FROM` and the final 250. Each
    /// submission passes its [`crate::gate::Gate`], which says when it
    /// arrived and lets it through on a permit (PERSO-222).
    #[derive(Default)]
    struct HeldSmtp {
        gate: crate::gate::Gate,
    }

    impl SmtpSubmit for HeldSmtp {
        fn submit(
            &self,
            built: &BuiltMessage,
            _smtp_config: &SmtpConfig,
        ) -> impl std::future::Future<Output = Result<SendResult>> {
            let results = built
                .recipients
                .iter()
                .map(|(address, role)| RecipientResult {
                    address: address.clone(),
                    role: *role,
                    success: true,
                    error: None,
                    verdict: RecipientVerdict::Delivered,
                })
                .collect();
            async move {
                self.gate.pass().await;
                Ok(SendResult { results })
            }
        }
    }

    /// PERSO-280: a sync tick that drains the outbox while a send of this
    /// process is still inside its SMTP session must leave that row alone.
    /// The marker is committed, but the session that set it is alive and
    /// about to return its verdict, so the row is not a crash leftover: the
    /// send ends `done` and reports so, and nothing is parked for a human.
    #[tokio::test]
    async fn a_drain_during_a_live_smtp_session_does_not_park_the_send() {
        let outbox = Outbox::new();
        let built = Outbox::built("<live-session@example.com>", Some("id:live"));
        let row_id = outbox.enqueue(&built);
        let account = crate::config::AccountConfig {
            name: outbox.account.clone(),
            ..Default::default()
        };
        let durable = DurableSend {
            store: Store::open(outbox.dir.path().join("store.sqlite3")).unwrap(),
            blobs: BlobStore::new(outbox.dir.path().join("blobs")),
            account: account.clone(),
            row_id,
        };
        let smtp = HeldSmtp::default();

        let config = smtp_config();
        let send = submit_durably(&outbox.account, Some(durable), &built, &config, &smtp);
        let tick = async {
            // The sync tick lands inside the session, as at 12:01:56.
            smtp.gate.arrived(1).await;
            resubmit_pending(&outbox.store, &outbox.blobs, &account, outbox::unix_now()).await;
            smtp.gate.open(1);
        };
        let (report, ()) = tokio::join!(send, tick);

        let report = report.expect("the server took the message");
        assert!(report.send_result.all_succeeded());
        assert_eq!(
            report.state,
            Some(OutboxState::Done),
            "the send reports what the server did"
        );
        let row = outbox.row(row_id);
        assert_eq!(row.state, OutboxState::Done, "{:?}", row.last_error);
        assert!(outbox::pending_send_rows(&outbox.store, &outbox.account)
            .unwrap()
            .is_empty());
    }

    /// PERSO-280 review: a send with no draft behind it (an invite, an RSVP)
    /// holds no [`SendAdmission`] key, only the row's
    /// [`outbox::LiveSubmission`] slot. `mp outbox discard` landing inside
    /// its SMTP session is refused, so the row is still there when the
    /// verdict comes back and a delivered mail is not reported as an error.
    #[tokio::test]
    async fn a_discard_during_a_draftless_live_session_is_refused() {
        let outbox = Outbox::new();
        let built = Outbox::built("<live-invite@example.com>", None);
        let row_id = outbox.enqueue(&built);
        let account = crate::config::AccountConfig {
            name: outbox.account.clone(),
            ..Default::default()
        };
        let durable = DurableSend {
            store: Store::open(outbox.dir.path().join("store.sqlite3")).unwrap(),
            blobs: BlobStore::new(outbox.dir.path().join("blobs")),
            account,
            row_id,
        };
        let smtp = HeldSmtp::default();

        let config = smtp_config();
        let send = submit_durably(&outbox.account, Some(durable), &built, &config, &smtp);
        let discard = async {
            smtp.gate.arrived(1).await;
            let refused = crate::daemon::methods::send::discard_in(
                &outbox.store,
                &outbox.blobs,
                &outbox.account,
                false,
                row_id,
            );
            smtp.gate.open(1);
            refused
        };
        let (report, refused) = tokio::join!(send, discard);

        let refused = refused.expect_err("the row is in a live session");
        assert!(
            refused.message.contains("being sent right now"),
            "{}",
            refused.message
        );
        let report = report.expect("the server took the message");
        assert!(report.send_result.all_succeeded());
        assert_eq!(report.state, Some(OutboxState::Done));
        assert_eq!(outbox.row(row_id).state, OutboxState::Done);
    }

    /// PERSO-237: a send whose outbox row could not be committed (the store
    /// would not open) still goes out, and with no row there is no Sent copy
    /// for the outbox to observe: the send owes its own recipients, To, Cc
    /// and Bcc, so the caller's bump counts them, once.
    #[tokio::test]
    async fn a_send_with_no_outbox_row_owes_its_recipients() {
        let _data = crate::config::test_env::TestDataDir::new();
        let account = crate::config::AccountConfig {
            name: ACCOUNT.to_string(),
            default_from: "me@example.com".to_string(),
            ..Default::default()
        };
        let root = crate::config::account_dir(ACCOUNT);
        // A directory where the store file goes: the store will not open.
        std::fs::create_dir_all(crate::config::store_path(ACCOUNT)).unwrap();
        let empty = crate::contacts::ContactIndex {
            account: ACCOUNT.to_string(),
            extractor_version: crate::contacts::EXTRACTOR_VERSION,
            ..Default::default()
        };
        crate::contacts::save_cache(&root, &empty).unwrap();
        let built = BuiltMessage {
            raw: b"From: me@example.com\r\nTo: Zed <zed@example.com>\r\n\
                   Cc: Bob <bob@example.com>\r\nSubject: x\r\n\
                   Date: Wed, 07 Jan 2026 12:00:00 +0000\r\n\
                   Message-ID: <rowless@example.com>\r\n\r\nbody\r\n"
                .to_vec(),
            message_id: "<rowless@example.com>".to_string(),
            recipients: vec![
                ("zed@example.com".to_string(), RecipientRole::To),
                ("bob@example.com".to_string(), RecipientRole::Cc),
                ("bea@example.com".to_string(), RecipientRole::Bcc),
            ],
            from: "me@example.com".to_string(),
            draft_key: None,
            draft_hash: None,
            server_copy: None,
        };
        let smtp = CountingSmtp::default();

        let report = send_durably_via(&built, &account, &smtp_config(), &smtp)
            .await
            .expect("sent without a row");
        assert_eq!((report.state, report.row_id), (None, None));
        assert_eq!(smtp.calls(), 1);

        assert_eq!(
            crate::contacts::hooks::bump_owed_sends(&account),
            Some(3),
            "the send owes its three recipients"
        );
        assert_eq!(crate::contacts::hooks::bump_owed_sends(&account), None);
        let cached = crate::contacts::load_cache(&root).unwrap().unwrap();
        let zed = &cached.contacts["zed@example.com"];
        assert_eq!((zed.sent_to, zed.display_name.as_str()), (1, "Zed"));
        assert_eq!(cached.contacts["bob@example.com"].sent_cc, 1);
        assert_eq!(cached.contacts["bea@example.com"].sent_cc, 1, "the Bcc");
    }

    /// A draft waiting in an [`Outbox`] after a first pass that did not reach
    /// the server, with the message built from it.
    struct Waiting {
        outbox: Outbox,
        path: PathBuf,
        row_id: i64,
        built: BuiltMessage,
    }

    /// Writes `edit` to the draft while the message is on its way.
    struct EditingSmtp<'a>(&'a Path, String);

    impl SmtpSubmit for EditingSmtp<'_> {
        fn submit(
            &self,
            built: &BuiltMessage,
            smtp_config: &SmtpConfig,
        ) -> impl std::future::Future<Output = Result<SendResult>> {
            std::fs::write(self.0, &self.1).unwrap();
            async move {
                ScriptedSmtp::new(&[RecipientVerdict::Delivered])
                    .submit(built, smtp_config)
                    .await
            }
        }
    }

    fn offer(price: &str) -> String {
        format!(
            "---\nid: offer\nto: bob@example.com\ncc: ann@example.com\nsubject: Offer\n\
             status: approved\nattachments:\n  - plan.pdf\n---\n\nThe price is {price}.\n"
        )
    }

    fn build_from(path: &Path) -> BuiltMessage {
        build_draft_message(
            &crate::draft::parse_email_draft(path).unwrap(),
            "me@example.com",
            &EmailSettings::default(),
            None,
            None,
            None,
        )
        .unwrap()
    }

    impl Waiting {
        async fn new() -> Self {
            Self::with("plan.pdf").await
        }

        /// The draft with `entries` as its `attachments:`, beside the files
        /// `plan.pdf`, `terms.txt`, `plans/a.pdf` and `plans/b.pdf`.
        async fn with(entries: &str) -> Self {
            let outbox = Outbox::new();
            let drafts = outbox.dir.path().join("drafts");
            std::fs::create_dir_all(drafts.join("plans")).unwrap();
            let path = drafts.join("offer.md");
            let listed = entries.replace(' ', "\n  - ");
            std::fs::write(&path, offer("1000 EUR").replace("plan.pdf", &listed)).unwrap();
            std::fs::write(path.with_extension("html"), "<p>quote</p>").unwrap();
            for file in ["plan.pdf", "terms.txt", "plans/a.pdf", "plans/b.pdf"] {
                std::fs::write(drafts.join(file), file).unwrap();
            }
            let built = build_from(&path);
            let row_id = outbox.enqueue(&built);
            let queued = outbox.blobs.read(&outbox.row(row_id).raw_blob).unwrap();
            assert!(String::from_utf8_lossy(&queued).contains("1000 EUR"));
            let waiting = Self {
                outbox,
                path,
                row_id,
                built,
            };
            waiting
                .resume(&ScriptedSmtp::new(&[RecipientVerdict::Unreached]))
                .await;
            assert_eq!(waiting.row().state, OutboxState::PendingSend);
            waiting
        }

        fn row(&self) -> outbox::OutboxRow {
            self.outbox.row(self.row_id)
        }

        fn draft(&self) -> EmailDraft {
            crate::draft::parse_email_draft(&self.path).unwrap()
        }

        /// One drain, once the backoff of every row is over.
        async fn resume(&self, smtp: &impl SmtpSubmit) {
            let Outbox {
                store,
                blobs,
                account,
                ..
            } = &self.outbox;
            resubmit_rows(
                store,
                blobs,
                account,
                self.path.parent().unwrap(),
                outbox::pending_send_rows(store, account).unwrap(),
                outbox::unix_now() + 3600,
                &smtp_config(),
                smtp,
            )
            .await;
        }

        /// A drain that reaches the server, and what it was handed.
        async fn drain(&self) -> Vec<Vec<String>> {
            let smtp = ScriptedSmtp::new(&[RecipientVerdict::Delivered]);
            self.resume(&smtp).await;
            smtp.submitted()
        }

        fn retired(&self) -> Vec<EmailDraft> {
            std::fs::read_dir(self.path.parent().unwrap().join(".retired"))
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "md"))
                .map(|entry| crate::draft::parse_email_draft(&entry.path()).unwrap())
                .collect()
        }
    }

    /// A send that never reached the server leaves its row queued with the
    /// bytes of that moment and the draft in `drafts/`, where every client
    /// still edits it. The old text never goes out: the row is withdrawn, and
    /// the edited draft waits in Drafts for a new approval.
    #[tokio::test]
    async fn a_draft_edited_while_its_first_text_waits_in_the_outbox_is_not_retired() {
        let waiting = Waiting::new().await;
        std::fs::write(&waiting.path, offer("2000 EUR")).unwrap();

        assert_eq!(waiting.drain().await, Vec::<Vec<String>>::new());

        assert!(
            waiting.path.is_file(),
            "the correction the user wrote left Drafts as sent; .retired holds {:?}",
            waiting.retired()
        );
        let draft = waiting.draft();
        assert_eq!(draft.frontmatter.status, EmailStatus::Draft);
        assert_eq!(draft.frontmatter.id.as_deref(), Some("offer"));
        assert!(draft.body_markdown.contains("2000 EUR"));
        let row = waiting.row();
        assert_eq!(row.state, OutboxState::Failed);
        assert!(row.is_withdrawn());
        assert_eq!(row.last_error.as_deref(), Some(outbox::WITHDRAWN));
        let refused = outbox::retry(&waiting.outbox.store, waiting.row_id).unwrap_err();
        assert!(format!("{refused}").contains("before its draft was edited"));
    }

    /// Approved and sent again, the new text goes out, and the notice about
    /// the old one goes with the row it was on.
    #[tokio::test]
    async fn an_edited_draft_sent_again_replaces_its_withdrawn_row() {
        let waiting = Waiting::new().await;
        std::fs::write(&waiting.path, offer("2000 EUR")).unwrap();
        waiting.drain().await;

        crate::draft::mark_as_approved(&waiting.path).unwrap();
        let again = build_from(&waiting.path);
        let store = &waiting.outbox.store;
        outbox::refuse_a_finished_draft(store, &waiting.outbox.account, "id:offer", None).unwrap();
        let new_row = waiting.outbox.enqueue(&again);

        assert!(outbox::load(store, waiting.row_id).unwrap().is_none());
        assert_eq!(waiting.drain().await.len(), 1);
        assert_eq!(waiting.outbox.row(new_row).state, OutboxState::Done);
        assert!(!waiting.path.exists());
    }

    /// Everything a recipient would notice counts as an edit, not the body
    /// alone.
    #[tokio::test]
    async fn every_part_a_recipient_would_notice_withdraws_the_queued_mail() {
        type Edit = Box<dyn Fn(&Path)>;
        let replaced = |from: &str, to: &str| {
            let text = offer("1000 EUR").replace(from, to);
            Box::new(move |path: &Path| std::fs::write(path, &text).unwrap()) as Edit
        };
        let edits: [(&str, Edit); 7] = [
            ("to", replaced("to: bob@", "to: rob@")),
            (
                "bcc",
                replaced("subject:", "bcc: eve@example.com\nsubject:"),
            ),
            ("cc", replaced("cc: ann@example.com\n", "")),
            ("subject", replaced("subject: Offer", "subject: New offer")),
            ("attachments", replaced("attachments:\n  - plan.pdf\n", "")),
            (
                "companion",
                Box::new(|path| std::fs::write(path.with_extension("html"), "<p>x</p>").unwrap()),
            ),
            (
                "attachment bytes",
                Box::new(|path| std::fs::write(path.with_file_name("plan.pdf"), "new").unwrap()),
            ),
        ];
        for (what, edit) in edits {
            let waiting = Waiting::new().await;
            edit(&waiting.path);
            assert!(
                waiting.drain().await.is_empty(),
                "{what}: the old mail left"
            );
            assert!(waiting.row().is_withdrawn(), "{what}");
            assert_eq!(waiting.draft().frontmatter.status, EmailStatus::Draft);
        }
    }

    /// An attachment that cannot be read says nothing about an edit, and hides
    /// none of another attachment: the message in the outbox has its own copy
    /// of the files.
    #[tokio::test]
    async fn an_attachment_that_is_gone_is_no_edit_and_hides_none() {
        type Edit = fn(&Path);
        let gone: Edit = |drafts| std::fs::remove_file(drafts.join("plan.pdf")).unwrap();
        let folder_gone: Edit = |drafts| std::fs::remove_dir_all(drafts.join("plans")).unwrap();
        let cases: [(&str, &str, Edit, bool); 6] = [
            ("one gone", "plan.pdf terms.txt", gone, true),
            ("a folder gone", "plans terms.txt", folder_gone, true),
            (
                "one gone, the next changed",
                "plan.pdf terms.txt",
                |drafts| {
                    std::fs::remove_file(drafts.join("plan.pdf")).unwrap();
                    std::fs::write(drafts.join("terms.txt"), "new").unwrap();
                },
                false,
            ),
            (
                "a folder gone, the next changed",
                "plans terms.txt",
                |drafts| {
                    std::fs::remove_dir_all(drafts.join("plans")).unwrap();
                    std::fs::write(drafts.join("terms.txt"), "new").unwrap();
                },
                false,
            ),
            (
                "one taken out of a folder",
                "plans terms.txt",
                |drafts| std::fs::remove_file(drafts.join("plans/a.pdf")).unwrap(),
                false,
            ),
            (
                "one gone, and another file named that is not there",
                "plan.pdf terms.txt",
                |drafts| {
                    let path = drafts.join("offer.md");
                    let text = std::fs::read_to_string(&path).unwrap();
                    std::fs::write(&path, text.replace("- plan.pdf", "- missing.pdf")).unwrap();
                },
                false,
            ),
        ];
        for (what, entries, edit, sent) in cases {
            let waiting = Waiting::with(entries).await;
            edit(waiting.path.parent().unwrap());
            assert_eq!(waiting.drain().await.len(), usize::from(sent), "{what}");
            assert_eq!(waiting.row().is_withdrawn(), !sent, "{what}");
        }
    }

    /// What mp writes into a draft for itself is no edit, and neither is the
    /// drafts mirror writing the same draft with other line ends and spacing.
    #[tokio::test]
    async fn a_draft_mp_rewrote_itself_is_sent_and_retired() {
        let waiting = Waiting::new().await;
        crate::draft::mark_as_draft(&waiting.path).unwrap();
        crate::draft::mark_as_approved(&waiting.path).unwrap();
        crate::draft::set_draft_server_message_id(&waiting.path, "<copy@example.com>").unwrap();
        let text = std::fs::read_to_string(&waiting.path).unwrap();
        let (front, body) = text.split_at(text.rfind("---\n").unwrap() + 4);
        let front = front.replace("to: bob@example.com", "to: 'bob@example.com'");
        std::fs::write(
            &waiting.path,
            format!("{front}{}", body.replace('\n', "\r\n")),
        )
        .unwrap();

        assert_eq!(waiting.drain().await.len(), 1);
        assert_eq!(waiting.row().state, OutboxState::Done);
        assert!(!waiting.path.exists());
    }

    /// The edit came too late to stop the old text, so the file is not that
    /// message: it stays as an unapproved draft of its own, the row tells the
    /// user, and the draft that was sent leaves a tombstone for the mirror.
    #[tokio::test]
    async fn a_draft_edited_during_its_submission_stays_in_drafts_unapproved() {
        let waiting = Waiting::new().await;
        crate::draft::set_draft_server_message_id(&waiting.path, "<copy@example.com>").unwrap();
        let edit = std::fs::read_to_string(&waiting.path)
            .unwrap()
            .replace("1000", "2000");
        waiting.resume(&EditingSmtp(&waiting.path, edit)).await;

        let row = waiting.row();
        assert_eq!(row.state, OutboxState::Done);
        assert_eq!(row.last_error.as_deref(), Some(outbox::DRAFT_KEPT));
        let listed = outbox::unfinished_rows(&waiting.outbox.store, &waiting.outbox.account);
        assert_eq!(listed.unwrap().len(), 1, "every client lists the notice");
        let counts = outbox::counts(&waiting.outbox.store, &waiting.outbox.account).unwrap();
        assert_eq!(
            (counts.failed, counts.partial),
            (1, 0),
            "a client that starts reads the outbox for a failed row, and nobody missed this mail"
        );
        let draft = waiting.draft();
        assert!(draft.body_markdown.contains("2000 EUR"));
        assert_eq!(draft.frontmatter.status, EmailStatus::Draft);
        assert_eq!(draft.frontmatter.server_message_id, None);
        let id = draft.frontmatter.id.unwrap();
        assert_ne!(
            id, "offer",
            "the sent draft's id is refused as sent already"
        );
        assert!(waiting.path.with_extension("html").is_file());
        let retired = waiting.retired();
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].frontmatter.id.as_deref(), Some("offer"));
    }

    /// Withdrawing a mail one recipient has, or may have, would make the next
    /// send of its draft reach them twice, so such a row is sent as before.
    #[tokio::test]
    async fn an_edit_never_withdraws_a_mail_somebody_may_have() {
        let waiting = Waiting::new().await;
        let store = &waiting.outbox.store;
        outbox::mark_submission_started(store, waiting.row_id).unwrap();
        // The backoff puts the next pass later than the one that recorded
        // itself as unreached.
        store
            .conn()
            .execute(
                "UPDATE outbox SET submission_started_at = submission_started_at + 60 WHERE id = ?1",
                [waiting.row_id],
            )
            .unwrap();
        outbox::sweep_pending_sends(store, &waiting.outbox.account).unwrap();
        assert!(waiting.row().may_be_delivered());
        outbox::retry(store, waiting.row_id).unwrap();
        std::fs::write(&waiting.path, offer("2000 EUR")).unwrap();

        assert_eq!(waiting.drain().await.len(), 1);
        assert_eq!(waiting.row().state, OutboxState::Done);
        assert_eq!(waiting.draft().frontmatter.status, EmailStatus::Draft);
        assert!(waiting.draft().body_markdown.contains("2000 EUR"));
    }

    /// A row an older mp queued carries no hash, and a draft whose file is
    /// gone says nothing: both go out as they always did.
    #[tokio::test]
    async fn a_row_without_a_hash_or_without_its_draft_is_sent() {
        let waiting = Waiting::new().await;
        std::fs::remove_file(&waiting.path).unwrap();
        assert_eq!(waiting.drain().await.len(), 1);
        assert_eq!(waiting.row().state, OutboxState::Done);

        let waiting = Waiting::new().await;
        outbox::discard(&waiting.outbox.store, &waiting.outbox.blobs, waiting.row_id).unwrap();
        let old = waiting.outbox.enqueue(&BuiltMessage {
            draft_hash: None,
            ..waiting.built.clone()
        });
        std::fs::write(&waiting.path, offer("2000 EUR")).unwrap();
        assert_eq!(waiting.drain().await.len(), 1);
        assert_eq!(waiting.outbox.row(old).state, OutboxState::Done);
        assert!(!waiting.path.exists());
    }

    /// A draft that does not parse, half typed or half saved, neither lets the
    /// old text out nor gives the row up.
    #[tokio::test]
    async fn a_queued_mail_waits_while_its_draft_does_not_parse() {
        let waiting = Waiting::new().await;
        let broken = offer("1000 EUR").replace("subject: Offer", "subject: [Offer");
        std::fs::write(&waiting.path, broken).unwrap();
        assert!(waiting.drain().await.is_empty());
        assert_eq!(waiting.row().state, OutboxState::PendingSend);
        assert!(waiting.row().last_error.unwrap().contains("cannot be read"));

        std::fs::write(&waiting.path, offer("1000 EUR")).unwrap();
        assert_eq!(waiting.drain().await.len(), 1);
        assert_eq!(waiting.row().state, OutboxState::Done);
    }
}
