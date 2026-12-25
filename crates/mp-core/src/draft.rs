//! The file half of a draft: the Markdown-with-frontmatter format, the
//! signature sentinels, the in-place frontmatter rewrites and the reply /
//! forward builders (#0126, P5-U10b).
//!
//! A draft is a file, and nothing here is anything else: it reads and writes
//! `.md` files under the drafts directory and answers about their contents.
//! The half that needs the engine - minting an id through the drafts index,
//! building a [`SourceMessage`] out of a store row, retiring a sent draft
//! against its outbox record, deleting an indexed one - stays in the root
//! crate and re-exports this module whole, so `crate::draft::…` resolves
//! unchanged on both sides of the seam.

use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use colored::*;
use gray_matter::{engine::YAML, Matter};
use log::info;
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use crate::addresses::{normalize_address_for_smtp, split_addresses};
use crate::config::{EmailSettings, SmtpConfig};
use crate::parse::{
    extract_email_address, slugify_sender, slugify_subject, stable_attachments_dir,
};
use crate::types::{EmailDraft, EmailFrontmatter, EmailStatus};

/// [`new_draft_skeleton`] with the `id:` chosen by the caller, which is what
/// lets `mp draft new` print the selector of the draft it just wrote without reading
/// the file back.
///
/// `id:` is first so it survives an editor session that reorders nothing and a
/// human eye that reads the top of the file; it is the draft's identity under
/// #0050, and the whole point is that it is preserved rather than regenerated.
pub fn new_draft_skeleton_with_id(
    from: &str,
    date: &str,
    id: &str,
    signature: Option<&str>,
) -> String {
    new_draft_with_body(from, date, id, "", signature)
}

/// [`new_draft_skeleton_with_id`] with a body already typed, the compose
/// wizard's inline body (#0097): the trimmed text, then the signature block
/// after one blank line, the layout the TUI wizard writes. An empty or
/// whitespace-only body is the skeleton exactly.
pub fn new_draft_with_body(
    from: &str,
    date: &str,
    id: &str,
    body: &str,
    signature: Option<&str>,
) -> String {
    // The signature (#0099) is appended to the body at creation so it is
    // visible and editable; a blank line separates it from the empty body the
    // user types into. No configured signature leaves the body empty, exactly
    // as before.
    let block = signature_block(signature);
    let body = match (body.trim(), block) {
        ("", block) => block.unwrap_or_default(),
        (text, None) => format!("{text}\n"),
        (text, Some(block)) => format!("{text}\n\n{block}"),
    };
    format!("---\nid: {id}\nto:\ncc:\nbcc:\nsubject: \"\"\nstatus: draft\nfrom: {from}\ndate: {date}\nreply_to:\nattachments:\n---\n\n{body}")
}

/// The signature as it is spliced into a draft body: the trimmed Markdown
/// wrapped in the sentinel comments, or `None` when nothing is configured
/// (#0099, #0106). Callers control the leading blank line.
fn signature_block(signature: Option<&str>) -> Option<String> {
    signature.and_then(wrap_signature_block)
}

/// The sentinel comment that marks the first line of a spliced signature block
/// (#0106). HTML comments are passed through by CommonMark, so both send paths
/// and the TUI preview strip these lines before the recipient or the user ever
/// sees them.
pub const SIG_START: &str = "<!-- mp:sig-start -->";
/// The sentinel comment closing a spliced signature block (#0106).
pub const SIG_END: &str = "<!-- mp:sig-end -->";

/// The boundary between the reply area and the quoted original in a reply or
/// forward draft (PERSO-114). The HTML send path splits on it to splice the
/// companion rich-HTML quote below the reply; the plain-text part and the TUI
/// preview drop it. It is an HTML comment like the signature sentinels, so on
/// its own line CommonMark emits it as a raw HTML block that interrupts any
/// paragraph above it.
pub const QUOTE_MARKER: &str = "<!-- mp:quote -->";
/// The quote boundary marker drafts carried before PERSO-114. It no longer
/// carries a signature (#0099) and is never written any more, but draft files
/// already on disk hold it, so every reader accepts it alongside
/// [`QUOTE_MARKER`].
pub const LEGACY_QUOTE_MARKER: &str = "{{SIGNATURE}}";

/// Whether `line` is the quote boundary: once trimmed, it equals
/// [`QUOTE_MARKER`] or the legacy [`LEGACY_QUOTE_MARKER`]. The one test every
/// reader of the boundary goes through.
pub fn is_quote_marker_line(line: &str) -> bool {
    let t = line.trim();
    t == QUOTE_MARKER || t == LEGACY_QUOTE_MARKER
}

/// The byte range of the first quote-marker line in `body`: from the start of
/// the line to its end, excluding the line's `\n`. `None` for a draft without
/// a boundary (a new message, or one whose marker was hand-deleted).
pub fn find_quote_marker(body: &str) -> Option<std::ops::Range<usize>> {
    let mut start = 0;
    for line in body.split('\n') {
        let end = start + line.len();
        if is_quote_marker_line(line) {
            return Some(start..end);
        }
        start = end + 1;
    }
    None
}

/// Rewrite every quote-marker line, new or legacy, to the bare
/// [`QUOTE_MARKER`], so a renderer has one exact token to split on. A legacy
/// marker sharing its line with text (a hand edit) becomes [`QUOTE_MARKER`] in
/// place, so it still splits the HTML as it did before PERSO-114. Every other
/// line is kept byte for byte.
pub fn normalize_quote_markers(body: &str) -> String {
    body.split('\n')
        .map(|line| {
            if is_quote_marker_line(line) {
                QUOTE_MARKER.to_string()
            } else {
                line.replace(LEGACY_QUOTE_MARKER, QUOTE_MARKER)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Remove every quote-marker line, new or legacy, from `body` and collapse the
/// blank lines that padded it to one paragraph break, so the text reads
/// naturally with no double blank line where the marker stood (#0102). The
/// `text/plain` part of a sent reply goes through this, so a recipient never
/// sees the marker: a marker sharing its line with text (a hand edit such as
/// `Thanks!{{SIGNATURE}}`) is removed in place after the whole-line pass.
pub fn strip_quote_markers(body: &str) -> String {
    let mut out = body.to_string();
    while let Some(range) = find_quote_marker(&out) {
        let before = out[..range.start].trim_end_matches(char::is_whitespace);
        let after = out[range.end..].trim_start_matches(char::is_whitespace);
        out = if before.is_empty() {
            after.to_string()
        } else if after.is_empty() {
            format!("{before}\n")
        } else {
            format!("{before}\n\n{after}")
        };
    }
    out.replace(QUOTE_MARKER, "")
        .replace(LEGACY_QUOTE_MARKER, "")
}

/// Wrap a resolved signature Markdown snippet in the sentinel comments so the
/// block can be located and re-spliced when the user picks a different
/// signature (#0106). Returns `None` for empty input, matching the old
/// `signature_block` contract. The result ends in one trailing newline; the
/// caller owns the leading blank line.
pub fn wrap_signature_block(signature: &str) -> Option<String> {
    let sig = signature.trim_end();
    if sig.trim().is_empty() {
        return None;
    }
    Some(format!("{SIG_START}\n{sig}\n{SIG_END}\n"))
}

/// Remove the signature sentinel comment lines (`SIG_START` / `SIG_END`) from
/// `body`, keeping the signature content between them (#0106). Called on both
/// send paths (plain and HTML) and in the TUI preview so the sentinels never
/// reach a recipient or the screen. A line is dropped only when, once trimmed,
/// it equals a sentinel exactly.
pub fn strip_signature_sentinels(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut first = true;
    for line in body.split('\n') {
        let t = line.trim();
        if t == SIG_START || t == SIG_END {
            continue;
        }
        if !first {
            out.push('\n');
        }
        out.push_str(line);
        first = false;
    }
    out
}

/// Replace (or remove) the sentinel-wrapped signature block inside
/// `body_markdown` with `new_sig_markdown`, re-splicing when the user picks a
/// different signature on a draft (#0106).
///
/// - With sentinels present, the inclusive `SIG_START..=SIG_END` region is
///   swapped for the new wrapped block, or dropped entirely when
///   `new_sig_markdown` is `None`/empty.
/// - Without sentinels (a legacy draft, or one whose block was hand-deleted),
///   a new block is inserted just before the quote marker (new or legacy, see
///   [`find_quote_marker`]) when there is one, else appended at the end of the
///   body.
///
/// One blank line separates the block from the surrounding text.
pub fn set_signature_block(body_markdown: &str, new_sig_markdown: Option<&str>) -> String {
    let new_block = new_sig_markdown.and_then(wrap_signature_block);

    // An existing sentinel-wrapped block: swap it out in place.
    if let (Some(start), Some(end)) = (body_markdown.find(SIG_START), body_markdown.rfind(SIG_END))
    {
        if end >= start {
            let end = end + SIG_END.len();
            let before = &body_markdown[..start];
            let after = &body_markdown[end..];
            return splice_block(before, new_block.as_deref(), after);
        }
    }

    // No sentinels. Nothing to remove; a `None` leaves the body untouched.
    let Some(block) = new_block else {
        return body_markdown.to_string();
    };

    // Insert before the quote marker when this is a reply/forward draft.
    if let Some(marker) = find_quote_marker(body_markdown) {
        let before = &body_markdown[..marker.start];
        let after = &body_markdown[marker.start..];
        return splice_block(before, Some(&block), after);
    }

    // Plain draft: append at the end.
    splice_block(body_markdown, Some(&block), "")
}

/// Join `before`, an optional signature `block`, and `after`, keeping one blank
/// line on either side of the block and collapsing the gap when the block is
/// removed. `block`, when present, is the sentinel-wrapped form ending in a
/// newline.
fn splice_block(before: &str, block: Option<&str>, after: &str) -> String {
    let before = before.trim_end_matches('\n');
    let after = after.trim_start_matches('\n');
    let mut out = String::new();
    out.push_str(before);
    match block {
        Some(block) => {
            let block = block.trim_matches('\n');
            if !before.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(block);
            if !after.is_empty() {
                out.push_str("\n\n");
                out.push_str(after);
            } else {
                out.push('\n');
            }
        }
        None => {
            if !before.is_empty() && !after.is_empty() {
                out.push_str("\n\n");
                out.push_str(after);
            } else if !after.is_empty() {
                out.push_str(after);
            } else if !before.is_empty() {
                out.push('\n');
            }
        }
    }
    out
}

/// Re-splice the signature block of an existing draft in place and record the
/// selected signature name in frontmatter (#0106).
///
/// The body is rewritten via [`set_signature_block`] and the `signature:`
/// frontmatter key is set to `sig_name` (or cleared when `None`, meaning the
/// account default). The `.md`'s other frontmatter fields are preserved
/// byte-for-byte the way [`rewrite_draft_recipients`] preserves them, and the
/// file is only written on the success path.
pub fn rewrite_draft_signature(
    path: &Path,
    new_sig_markdown: Option<&str>,
    sig_name: Option<&str>,
) -> Result<()> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read file: {}", path.display()))?;
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    // The frontmatter is kept verbatim; the body is what follows its fence.
    let fences = frontmatter_fences(&content)?;
    let header = &content[fences.header..fences.close];
    let body = &content[fences.body..];

    let new_body = set_signature_block(body.trim(), new_sig_markdown);

    // Reassemble the document with the frontmatter intact and one blank line
    // between the fence and the body, the shape the draft builders emit.
    let mut rebuilt = String::new();
    rebuilt.push_str("---");
    rebuilt.push_str(newline);
    rebuilt.push_str(header);
    rebuilt.push_str("---");
    rebuilt.push_str(newline);
    rebuilt.push_str(newline);
    rebuilt.push_str(&new_body);
    if !new_body.ends_with('\n') {
        rebuilt.push_str(newline);
    }

    let updates = match sig_name {
        Some(name) => vec![("signature", FieldWrite::Set(yaml_dq_escape(name)))],
        None => vec![("signature", FieldWrite::ClearIfPresent)],
    };
    let final_content = rewrite_frontmatter_scalars(&rebuilt, &updates)?;

    write_atomic(path, final_content.as_bytes())
        .with_context(|| format!("Failed to write file: {}", path.display()))
}

/// Where a draft's frontmatter block sits in its file, as byte offsets.
struct FrontmatterFences {
    /// The first byte after the opening `---` line.
    header: usize,
    /// The first byte of the closing `---` line.
    close: usize,
    /// The first byte after the closing `---` line: the body.
    body: usize,
}

/// Find the opening and closing `---` fences of a draft's frontmatter by the
/// rule the reader (`gray_matter`) finds them: a `---` line, trailing blanks
/// and either line ending accepted, the first one the opening and the next
/// the closing fence.
fn frontmatter_fences(content: &str) -> Result<FrontmatterFences> {
    let header = match content.split_once('\n') {
        Some((first, _)) if first.trim_end() == "---" => first.len() + 1,
        _ => bail!("No frontmatter found (file does not start with '---')"),
    };
    let mut cursor = header;
    while cursor < content.len() {
        let rest = &content[cursor..];
        let (line, advance) = match rest.find('\n') {
            Some(nl) => (&rest[..nl], nl + 1),
            None => (rest, rest.len()),
        };
        if line.trim_end() == "---" {
            return Ok(FrontmatterFences {
                header,
                close: cursor,
                body: cursor + advance,
            });
        }
        cursor += advance;
    }
    bail!("Malformed frontmatter: no closing '---' fence")
}

/// `content`, a draft file, with `text` first in its body: where a person
/// types in a reply or a forward, above the signature block and the quote,
/// which follow after one blank line, exactly as [`new_draft_with_body`] lays
/// out a new draft's typed body.
///
/// The text is trimmed; blank text is `content` unchanged. The frontmatter
/// and everything after the text are kept byte for byte, but for the blank
/// lines between the fence and the old body's first line, which the text now
/// fills.
pub fn prepend_body_text(content: &str, text: &str) -> Result<String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(content.to_string());
    }
    let fences = frontmatter_fences(content)?;
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let rest = content[fences.body..].trim_start_matches(['\r', '\n']);
    let mut out = String::with_capacity(content.len() + text.len() + 4);
    out.push_str(&content[..fences.body]);
    out.push_str(newline);
    out.push_str(text);
    out.push_str(newline);
    if !rest.is_empty() {
        out.push_str(newline);
        out.push_str(rest);
    }
    Ok(out)
}

/// [`prepend_body_text`] on the draft file at `path`, in place.
pub fn prepend_draft_body_text(path: &Path, text: &str) -> Result<()> {
    if text.trim().is_empty() {
        return Ok(());
    }
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read file: {}", path.display()))?;
    let content = prepend_body_text(&content, text)?;
    write_atomic(path, content.as_bytes())
        .with_context(|| format!("Failed to write file: {}", path.display()))
}

/// Write an `id:` into an existing draft's frontmatter, in place, preserving
/// the body and every other field byte for byte.
///
/// This is the drafts index's only write to a draft file: a file an agent
/// created without an `id:` is assigned one on the first refresh, so that the
/// selector it is listed under is the selector the file itself carries.
/// The id is written double-quoted (#0083): minted ids start with a letter, so
/// nothing we write today could be misread as a YAML number, but the quoting
/// makes the round-trip shape-stable regardless of what the id contains rather
/// than resting on that property of the minter.
pub fn set_draft_id(path: &Path, id: &str) -> Result<()> {
    rewrite_frontmatter_scalars_at(path, &[("id", FieldWrite::Set(yaml_dq_escape(id)))])
}

/// Record the name of the signature a draft was written with in its
/// `signature:` frontmatter, in place, leaving the body alone.
///
/// `draft.create` writes it when the caller named a signature, so a compose
/// wizard that later edits the draft's headers preselects the signature the
/// draft carries rather than the account default (#0106).
pub fn set_draft_signature_name(path: &Path, name: &str) -> Result<()> {
    rewrite_frontmatter_scalars_at(
        path,
        &[("signature", FieldWrite::Set(yaml_dq_escape(name)))],
    )
}

/// Record the `Message-ID` of a draft's server copies in its
/// `server_message_id:` frontmatter (#0143), in place, leaving every other
/// byte of the file as it was.
///
/// Made once, when the daemon creates the draft, before its path reaches an
/// editor (PERSO-231), or at the first push of a file written outside mp:
/// every later push replaces the copy and leaves the file alone, so an editor
/// holding it open is not interrupted.
pub fn set_draft_server_message_id(path: &Path, message_id: &str) -> Result<()> {
    rewrite_frontmatter_scalars_at(
        path,
        &[(
            "server_message_id",
            FieldWrite::Set(yaml_dq_escape(message_id)),
        )],
    )
}

/// Turn the draft file at `path` into a conflict copy (#0143): a fresh `id:`,
/// `conflict_of:` naming the draft it was split from, and no
/// `server_message_id:`, since its text is not the server copy's and a conflict
/// copy is never pushed. Every other byte stays.
pub fn mark_conflict_copy(path: &Path, id: &str, conflict_of: &str) -> Result<()> {
    rewrite_frontmatter_scalars_at(
        path,
        &[
            ("id", FieldWrite::Set(yaml_dq_escape(id))),
            ("conflict_of", FieldWrite::Set(yaml_dq_escape(conflict_of))),
            ("server_message_id", FieldWrite::ClearIfPresent),
        ],
    )
}

/// Make the draft file at `path` a draft of its own under `id`, unapproved,
/// after an earlier version of it was sent: whatever ties it to the sent
/// message or to the server copy of that version is emptied, every other byte
/// kept. A copy of the file in [`RETIRED_DIR`] is the tombstone of the draft
/// that was sent, as a retired one is ([`retire_draft_files`]).
pub fn keep_edited_draft(path: &Path, id: &str) -> Result<()> {
    let tombstone = retired_target(path)?;
    fs::copy(path, &tombstone)
        .with_context(|| format!("copying {} to {}", path.display(), tombstone.display()))?;
    rewrite_frontmatter_scalars_at(
        path,
        &[
            ("id", FieldWrite::Set(yaml_dq_escape(id))),
            ("status", FieldWrite::Set(EmailStatus::Draft.to_string())),
            ("server_message_id", FieldWrite::ClearIfPresent),
            ("sent_at", FieldWrite::ClearIfPresent),
            ("sent_via", FieldWrite::ClearIfPresent),
            ("message_id", FieldWrite::ClearIfPresent),
        ],
    )
}

/// Make the conflict copy at `path` a draft of its own in place of the draft
/// `replaces` it was split from (PERSO-395): its `conflict_of:` emptied and
/// `replaces:` naming that draft, every other byte kept.
pub fn promote_conflict_copy(path: &Path, replaces: &str) -> Result<()> {
    rewrite_frontmatter_scalars_at(
        path,
        &[
            ("conflict_of", FieldWrite::ClearIfPresent),
            ("replaces", FieldWrite::Set(yaml_dq_escape(replaces))),
        ],
    )
}

/// A draft file's text with its `bcc:` emptied, for a carrier that must not
/// hold the blind copies (#0143): the key stays, so [`set_draft_bcc`] puts the
/// value back on the same line.
pub fn redact_draft_bcc(content: &str) -> Result<String> {
    rewrite_frontmatter_scalars(content, &[("bcc", FieldWrite::ClearIfPresent)])
}

/// A draft file's text with its `bcc:` set to `bcc`, every other byte kept;
/// `quoted` writes the value as a double-quoted YAML scalar, otherwise it is
/// written as it is, which only a caller that checks the result may ask for.
pub fn draft_with_bcc(content: &str, bcc: &str, quoted: bool) -> Result<String> {
    let value = if quoted {
        yaml_dq_escape(bcc)
    } else {
        bcc.to_string()
    };
    rewrite_frontmatter_scalars(content, &[("bcc", FieldWrite::Set(value))])
}

/// Record the `Message-ID` a draft answers in its `in_reply_to:`
/// frontmatter, in place (#0143's import of a reply started in another
/// client).
pub fn set_draft_in_reply_to(path: &Path, message_id: &str) -> Result<()> {
    rewrite_frontmatter_scalars_at(
        path,
        &[("in_reply_to", FieldWrite::Set(yaml_dq_escape(message_id)))],
    )
}

/// Record the `Message-ID` a draft forwards in its `forwarded_from:`
/// frontmatter, in place (#0143's import of a forward started in another
/// client), which is what flags the source `$Forwarded` once it is sent.
pub fn set_draft_forwarded_from(path: &Path, message_id: &str) -> Result<()> {
    rewrite_frontmatter_scalars_at(
        path,
        &[(
            "forwarded_from",
            FieldWrite::Set(yaml_dq_escape(message_id)),
        )],
    )
}

/// Replace the body of the draft file at `path`, keeping its frontmatter
/// byte for byte (#0143's pull).
pub fn replace_draft_body(path: &Path, body: &str) -> Result<()> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read file: {}", path.display()))?;
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let after_open = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
        .ok_or_else(|| anyhow!("No frontmatter found (file does not start with '---')"))?;
    let mut header_end = None;
    let mut cursor = 0usize;
    while cursor < after_open.len() {
        let rest = &after_open[cursor..];
        let (line, advance) = match rest.find('\n') {
            Some(nl) => (&rest[..nl], nl + 1),
            None => (rest, rest.len()),
        };
        if line.trim_end_matches('\r') == "---" {
            header_end = Some(cursor);
            break;
        }
        cursor += advance;
    }
    let header_end =
        header_end.ok_or_else(|| anyhow!("Malformed frontmatter: no closing '---' fence"))?;
    let body = body.trim_end();
    let mut rebuilt = String::new();
    rebuilt.push_str("---");
    rebuilt.push_str(newline);
    rebuilt.push_str(&after_open[..header_end]);
    rebuilt.push_str("---");
    rebuilt.push_str(newline);
    rebuilt.push_str(newline);
    rebuilt.push_str(&body.replace('\n', newline));
    rebuilt.push_str(newline);
    write_atomic(path, rebuilt.as_bytes())
        .with_context(|| format!("Failed to write file: {}", path.display()))
}

/// The part of a draft body from the quote marker on, `None` when the body
/// has no marker: what a pull keeps of the local file (#0143), since Outlook
/// and Apple Mail rewrite a quoted thread in ways mp would not round-trip.
pub fn quoted_tail(body: &str) -> Option<&str> {
    let mut offset = 0usize;
    for line in body.split_inclusive('\n') {
        if is_quote_marker_line(line) {
            return Some(&body[offset..]);
        }
        offset += line.len();
    }
    None
}

/// The part of a draft body above the quote marker, the whole body when it
/// has none: what the writer typed and the signature, without the reply's
/// attribution line, the forward's header block or the quoted original, which
/// mp writes below the marker. The complement of [`quoted_tail`].
pub fn reply_area(body: &str) -> &str {
    quoted_tail(body).map_or(body, |tail| &body[..body.len() - tail.len()])
}

/// Which draft a [`SourceMessage`] is turned into.
///
/// It lives beside the source rather than beside the builder that consumes it
/// (`create_draft_from_source`, which needs an index and stayed in the root
/// crate): the compose wizard names the kind before anything is built, and
/// since #0126 (P5-U10f) that wizard is in a crate that links no engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftFromSource {
    Reply {
        all: bool,
    },
    /// `as_attachment` carries the source as its `.eml` instead of its parts,
    /// over an [`ATTACHED_FORWARD_BODY`] (PERSO-174).
    Forward {
        as_attachment: bool,
    },
}

/// The message a reply or a forward is built from, independent of where it
/// came from.
///
/// #0050 is why this type exists: received mail is a store row now, not a
/// `.md` file, so the draft builders cannot start by reading a path. They take
/// this instead: [`source_from_row`] is the one way to build it, off a store
/// row and its blobs, for the CLI and the TUI alike (#0052).
#[derive(Debug, Clone, Default)]
pub struct SourceMessage {
    pub from: String,
    pub to: String,
    pub cc: Option<String>,
    pub subject: String,
    /// The source's `Message-ID`, carried into the draft's `in_reply_to:` or
    /// `forwarded_from:` so the post-send hook can find the row to flag
    /// (#TKT-0051). `None` for a server-search hit that carried no header,
    /// which simply means nothing is flagged when that draft goes out.
    pub message_id: Option<String>,
    /// The `Date:` header verbatim, used in the attribution line.
    pub date: Option<String>,
    /// Plain-text body of the source message.
    pub body: String,
    /// Absolute paths of the attachments a forward should carry.
    pub attachments: Vec<PathBuf>,
    /// Rendered HTML of the source, when one exists, for the draft's companion
    /// `.html` (the quoted block the send path inlines).
    pub html: Option<String>,
    /// The `Reply-To:` header, when the message carried one: the address a
    /// reply goes to instead of `from`.
    pub reply_to: Option<String>,
}

/// Build the source of a reply or a forward out of a message that was fetched
/// from the server but never ingested: the server-search hit that resolved to
/// no local row (#0052).
///
/// The same shape [`source_from_row`] produces, with the bytes coming from the
/// fetch instead of a blob, so a reply to a hit quotes what the overlay just
/// showed. A hit with no Message-ID has no stable key for its attachments, so
/// it forwards its body without them rather than inventing one; the forwarded
/// header block still names the message.
///
/// The parts carried are the ones a stored row's forward carries
/// (`store::read::materialise_forward_attachments`): an inline image the HTML
/// body shows by `cid:` ([`crate::parse::is_inline_image`], the rule ingest
/// marks a stored part with) stays out, and two parts under one name are
/// written as two files ([`crate::parse::unique_in`]).
pub fn source_from_fetched(
    account_dir: &Path,
    fetched: &crate::parse::FetchedEmail,
    with_attachments: bool,
) -> Result<SourceMessage> {
    let attachments = match (with_attachments, fetched.message_id.as_deref()) {
        (true, Some(message_id)) if !fetched.attachments.is_empty() => {
            let dest = stable_attachments_dir(account_dir, message_id);
            crate::config::create_private_dir_all(&dest)
                .with_context(|| format!("creating {}", dest.display()))?;
            let html_lower = fetched.html_body.as_deref().map(str::to_ascii_lowercase);
            let mut written = Vec::new();
            let mut used: Vec<String> = Vec::new();
            for att in &fetched.attachments {
                if crate::parse::is_inline_image(
                    html_lower.as_deref(),
                    att.content_id.as_deref(),
                    &att.filename,
                    &att.content,
                ) {
                    continue;
                }
                let name = crate::parse::unique_in(
                    crate::parse::sanitize_attachment_filename(&att.filename),
                    &used,
                );
                let out = dest.join(&name);
                used.push(name);
                fs::write(&out, &att.content)
                    .with_context(|| format!("writing {}", out.display()))?;
                written.push(out);
            }
            written
        }
        _ => Vec::new(),
    };
    Ok(SourceMessage {
        from: fetched.from.clone(),
        to: fetched.to.clone(),
        cc: fetched.cc.clone(),
        subject: fetched.subject.clone(),
        message_id: fetched.message_id.clone(),
        date: Some(fetched.date.clone()),
        body: fetched.body_text.trim().to_string(),
        attachments,
        html: fetched.html_body.clone(),
        reply_to: fetched.reply_to.clone(),
    })
}

/// The subject prefixes that already mark a forward: Outlook's `FW:`, the
/// `Fwd:` of Gmail and Apple Mail, and German Outlook's `WG:`, matched
/// without regard to case.
const FORWARD_PREFIXES: [&str; 3] = ["fw:", "fwd:", "wg:"];

/// The `FW:`-prefixed subject of a forward, as Outlook writes it, left as it
/// is when it already carries a forward prefix (`FW:`, `Fwd:`, `WG:`).
///
/// Shared with the compose wizard, which shows the subject before the draft
/// exists and must show the one the draft will carry.
pub fn fwd_subject(subject: &str) -> String {
    let lower = subject.trim_start().to_lowercase();
    if FORWARD_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        subject.to_string()
    } else {
        format!("FW: {subject}")
    }
}

/// The original's date as Outlook writes it on a forward's `Sent:` line,
/// `Wednesday, October 21, 2026 8:12 PM`, in `zone`; a date that is not
/// RFC 2822 stays as written.
fn outlook_sent_date<Tz: chrono::TimeZone>(raw: &str, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    match chrono::DateTime::parse_from_rfc2822(raw.trim()) {
        Ok(at) => at
            .with_timezone(zone)
            .format("%A, %B %-d, %Y %-I:%M %p")
            .to_string(),
        Err(_) => raw.to_string(),
    }
}

/// The header fields a forward quotes above the original, in Outlook's order
/// and with its English labels: `From:`, `Sent:`, `To:`, `Cc:` when the
/// original had one, `Subject:`. The addresses read as Outlook shows them,
/// `Name <address>` with the name unquoted and unescaped and a name that only
/// repeats its address dropped ([`crate::parse::readable_sender`]), as the
/// reply attribution names the sender; the date is Outlook's long form in
/// this machine's zone; the subject stays as written.
fn forward_header_fields(source: &SourceMessage) -> Vec<(&'static str, String)> {
    let sent = source.date.as_deref().map_or_else(
        || "(unknown date)".to_string(),
        |date| outlook_sent_date(date, &chrono::Local),
    );
    let mut fields = vec![
        ("From:", crate::parse::readable_sender(&source.from)),
        ("Sent:", sent),
        ("To:", crate::parse::readable_recipients(&source.to)),
    ];
    if let Some(cc) = source.cc.as_deref().filter(|cc| !cc.trim().is_empty()) {
        fields.push(("Cc:", crate::parse::readable_recipients(cc)));
    }
    fields.push(("Subject:", source.subject.clone()));
    fields
}

/// The source `Message-ID` a draft may quote back, YAML-safe.
///
/// An empty header, or one carrying a double quote or a backslash, is dropped
/// rather than escaped: the value exists to be looked up in the
/// `messages_message_id` index after a send, and a Message-ID containing
/// either character is not one any server issued.
///
/// Both characters matter because the value is written into a YAML
/// double-quoted scalar. A backslash is an escape there, so `<a\b@x>` would be
/// read back mangled and `<a\qb@x>` would fail the whole draft's parse, which
/// is the silent skip #0064 called out: the reply disappears from the drafts
/// index with only a log line.
///
/// A control character (a newline smuggled in through an RFC 2047 encoded
/// header) is dropped the same way: no server issues one either.
fn source_message_id(source: &SourceMessage) -> Option<&str> {
    source
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty() && !id.chars().any(|c| c == '"' || c == '\\' || c.is_control()))
}

/// The bare, deduplicated addresses of an address header, in order, minus
/// any address `skip` holds (lowercased).
///
/// Only entries that look like an address (hold an `@`) count: the parser
/// stores `(unknown)` for a missing header, and an empty group such as
/// `undisclosed-recipients:;` names nobody, so neither becomes a recipient.
fn header_addresses(header: &str, skip: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for addr in split_addresses(header) {
        let email = extract_email_address(&addr);
        let lower = email.to_lowercase();
        if email.contains('@')
            && !skip.contains(&lower)
            && !out.iter().any(|r| r.to_lowercase() == lower)
        {
            out.push(email);
        }
    }
    out
}

/// Recipients of a reply to a message this account sent, or `None` when the
/// source is someone else's message.
///
/// The source is this account's own when its `From:` is the account's
/// `default_from` address, the one notion of "own address" the config has.
/// The reply goes to the original `To:` and a reply-all also keeps the
/// original `Cc:`, as every mail client does; the account's own address is
/// dropped from both, unless it is the only `To:` (a note to self), in which
/// case the original `To:` stays as it was. A source whose `To:` names nobody
/// (a Bcc-only send) returns `None` and falls back to the sender path, so the
/// draft never carries an empty `to:`.
fn own_message_recipients(
    inbox: &SourceMessage,
    reply_all: bool,
    default_from: &str,
) -> Option<(String, Option<String>)> {
    // `default_from` may be a full `"Name" <addr>` mailbox.
    let self_addr = extract_email_address(default_from).to_lowercase();
    if self_addr.is_empty() || extract_email_address(&inbox.from).to_lowercase() != self_addr {
        return None;
    }
    let own = vec![self_addr];
    let original_to = header_addresses(&inbox.to, &[]);
    if original_to.is_empty() {
        return None;
    }
    let mut to = header_addresses(&inbox.to, &own);
    if to.is_empty() {
        to = original_to;
    }
    let cc = if reply_all {
        let mut skip = own;
        skip.extend(to.iter().map(|a| a.to_lowercase()));
        let cc = inbox
            .cc
            .as_deref()
            .map(|cc| header_addresses(cc, &skip))
            .unwrap_or_default();
        (!cc.is_empty()).then(|| cc.join(", "))
    } else {
        None
    };
    Some((to.join(", "), cc))
}

/// Recipients of a reply to someone else's message: the `Reply-To:` or the
/// sender, and for a reply-all every other recipient minus this account.
fn others_message_recipients(
    inbox: &SourceMessage,
    reply_all: bool,
    default_from: &str,
) -> (String, Option<String>) {
    // Build reply fields. A `Reply-To:` header names where the sender wants
    // answers to go (a list, a team alias behind a `noreply@` From), so it is
    // the primary recipient; `From:` is the fallback. The header may name
    // several mailboxes, and every one of them is a primary recipient.
    let from_addr = extract_email_address(&inbox.from);
    let mut primaries: Vec<String> = Vec::new();
    for addr in inbox
        .reply_to
        .as_deref()
        .map(split_addresses)
        .unwrap_or_default()
    {
        let email = extract_email_address(&addr);
        let lower = email.to_lowercase();
        if !email.is_empty() && !primaries.iter().any(|p| p.to_lowercase() == lower) {
            primaries.push(email);
        }
    }
    if primaries.is_empty() {
        primaries.push(from_addr.clone());
    }
    let reply_to = primaries.join(", ");

    let reply_cc = if reply_all {
        // `default_from` may be a full `"Name" <addr>` mailbox.
        let self_addr = extract_email_address(default_from).to_lowercase();
        let primary: Vec<String> = primaries.iter().map(|p| p.to_lowercase()).collect();
        let mut all_recipients: Vec<String> = Vec::new();
        // Only what looks like an address (holds an `@`) is a recipient, as
        // in `header_addresses`: a `(unknown)` From or a fragment of a header
        // read astray never becomes a Cc.
        let push = |email: String, list: &mut Vec<String>| {
            let lower = email.to_lowercase();
            if email.contains('@')
                && lower != self_addr
                && !primary.contains(&lower)
                && !list.iter().any(|r| r.to_lowercase() == lower)
            {
                list.push(email);
            }
        };
        // With a Reply-To in charge, the original sender is still part of the
        // conversation a reply-all keeps; `push` drops it when it is the
        // Reply-To address itself, so it is never both `to:` and `cc:`.
        push(from_addr.clone(), &mut all_recipients);
        for addr in split_addresses(&inbox.to) {
            push(extract_email_address(&addr), &mut all_recipients);
        }
        if let Some(ref cc) = inbox.cc {
            for addr in split_addresses(cc) {
                push(extract_email_address(&addr), &mut all_recipients);
            }
        }
        if all_recipients.is_empty() {
            None
        } else {
            Some(all_recipients.join(", "))
        }
    } else {
        None
    };
    (reply_to, reply_cc)
}

/// Reply to a message that is not a file: the #0050 path, used by
/// `mp draft reply <selector>` over a store row.
pub fn create_reply_draft_from(
    source: &SourceMessage,
    reply_all: bool,
    default_from: &str,
    drafts_dir: Option<&Path>,
    signature: Option<&str>,
) -> Result<PathBuf> {
    let inbox = source;

    // A reply to a message this account sent itself (a Sent copy) goes back
    // to that message's recipients, not to the sender, which is this account
    // (PERSO-99).
    let (reply_to, reply_cc) = match own_message_recipients(inbox, reply_all, default_from) {
        Some(recipients) => recipients,
        None => others_message_recipients(inbox, reply_all, default_from),
    };

    // Build subject with Re: prefix (case-insensitive check)
    let reply_subject = if inbox.subject.to_lowercase().starts_with("re: ") {
        inbox.subject.clone()
    } else {
        format!("Re: {}", inbox.subject)
    };

    // The source's plain text (the server's text/plain, or html_to_plain()'s
    // at fetch time), quoted as a reader sees it (PERSO-291).
    let clean_body = crate::body::for_reading(&inbox.body);

    // Build quoted body with attribution. The sender is text a reader is
    // shown, so its name is unquoted (`"Doe, Jane" <j@x>` reads
    // `Doe, Jane <j@x>`) and Graph's name that repeats the address dropped.
    let sender = crate::parse::readable_sender(&inbox.from);
    let attribution = format!(
        "On {}, {} wrote:",
        inbox.date.as_deref().unwrap_or("(unknown date)"),
        sender
    );
    let quoted_body: String = clean_body
        .trim()
        .lines()
        .map(|line| format!("> {}", line))
        .collect::<Vec<_>>()
        .join("\n");

    // Build frontmatter
    let mut fm = String::from("---\n");
    fm.push_str(&format!("from: {}\n", yaml_dq_escape(default_from)));
    fm.push_str(&format!("to: {}\n", yaml_dq_escape(&reply_to)));
    if let Some(ref cc) = reply_cc {
        fm.push_str(&format!("cc: {}\n", yaml_dq_escape(cc)));
    }
    fm.push_str(&format!("subject: {}\n", yaml_dq_escape(&reply_subject)));
    fm.push_str("status: draft\n");
    // When the draft was created, as `mp draft new` writes it: what the drafts
    // listing orders by, so an edit or an approval never moves it. Nothing
    // in the send path reads it.
    fm.push_str(&format!("date: {}\n", Utc::now().to_rfc2822()));
    // What the post-send hook flags `\Answered` (#TKT-0051). Written here
    // rather than acted on here: a draft that is never sent has answered
    // nothing.
    if let Some(message_id) = source_message_id(inbox) {
        fm.push_str(&format!("in_reply_to: \"{message_id}\"\n"));
    }
    fm.push_str("---\n");

    // Compose full content with the `QUOTE_MARKER` boundary between the
    // reply area and the quoted text. The marker is load-bearing: the
    // send path splits on it to splice the companion rich-HTML quote, so it
    // stays even when the account has a signature. The per-account signature
    // (#0099) is appended to the reply area above the marker, so it is
    // visible and editable in the draft; the send-time signature injection is
    // then off (empty), which is why there is no double signature.
    let sig_block = signature.and_then(wrap_signature_block);
    let full_content = match sig_block {
        Some(block) => format!(
            "{}\n\n\n{}\n{}\n\n{}\n{}\n",
            fm.trim_end(),
            block,
            QUOTE_MARKER,
            attribution,
            quoted_body
        ),
        None => format!(
            "{}\n\n\n{}\n\n{}\n{}\n",
            fm.trim_end(),
            QUOTE_MARKER,
            attribution,
            quoted_body
        ),
    };

    // Determine output path
    let output_dir = drafts_dir.unwrap_or_else(|| Path::new("."));
    if let Some(dir) = drafts_dir {
        crate::config::create_private_dir_all(dir)?;
    }
    let date_prefix = Utc::now().format("%Y-%m-%d-%H%M").to_string();
    let sender_slug = slugify_sender(&inbox.from);
    let subject_slug = slugify_subject(&reply_subject);
    let filename = if subject_slug.is_empty() {
        format!("{}_{}_email.md", date_prefix, sender_slug)
    } else {
        format!("{}_{}_{}.md", date_prefix, sender_slug, subject_slug)
    };
    let mut dest = output_dir.join(&filename);

    // Avoid overwriting
    if dest.exists() {
        let mut counter = 1;
        loop {
            let name = if subject_slug.is_empty() {
                format!("{}_{}_email-{}.md", date_prefix, sender_slug, counter)
            } else {
                format!(
                    "{}_{}_{}-{}.md",
                    date_prefix, sender_slug, subject_slug, counter
                )
            };
            dest = output_dir.join(&name);
            if !dest.exists() {
                break;
            }
            counter += 1;
        }
    }

    fs::write(&dest, full_content)?;

    // Copy and wrap companion HTML for the draft if the original has one.
    // The header values are text, not markup: a raw `Name <addr>` would reach
    // the sent HTML as an unknown `<addr>` tag that every client drops
    // (PERSO-169), so each one is escaped. A carrier comment of mp's in the
    // original is renamed, so a sender cannot plant a draft (#0143).
    {
        if let Some(html_content) = inbox
            .html
            .as_deref()
            .map(crate::parse::neutralize_draft_marks)
        {
            let wrapped = format!(
                "<p style=\"color:#666\">On {}, {} wrote:</p>\n\
                 <div style=\"margin:0;padding:0 0 0 1em;border-left:2px solid #ccc\">\n\
                 {}\n\
                 </div>",
                escape_html_text(inbox.date.as_deref().unwrap_or("(unknown date)")),
                escape_html_text(&sender),
                html_content,
            );
            let draft_html = dest.with_extension("html");
            fs::write(&draft_html, wrapped)?;
        }
    }

    Ok(dest)
}

/// What a forward's body holds above its signature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardBody {
    /// The forwarded-message header block and the original's text, below the
    /// quote marker: an inline forward's body.
    Quoted,
    /// Nothing but the signature, as Outlook writes a forward as attachment:
    /// the message travels whole as the attached `.eml`.
    Empty,
}

/// The body a forward as attachment carries (`mp draft forward --as-attachment`,
/// PERSO-174): Outlook's, the signature alone, since the attached `.eml`
/// already holds the message. The one line that picks the body, for the
/// daemon and every client's fixture.
pub const ATTACHED_FORWARD_BODY: ForwardBody = ForwardBody::Empty;

/// Forward a message that is not a file: the #0050 path, used by
/// `mp draft forward <selector>` over a store row.
pub fn create_forward_draft_from(
    source: &SourceMessage,
    default_from: &str,
    drafts_dir: Option<&Path>,
    signature: Option<&str>,
) -> Result<PathBuf> {
    create_forward_draft_with(
        source,
        ForwardBody::Quoted,
        default_from,
        drafts_dir,
        signature,
    )
}

/// [`create_forward_draft_from`] with the body named: a forward as
/// attachment passes [`ATTACHED_FORWARD_BODY`], its `source` carrying the
/// `.eml` as its one attachment.
pub fn create_forward_draft_with(
    source: &SourceMessage,
    body: ForwardBody,
    default_from: &str,
    drafts_dir: Option<&Path>,
    signature: Option<&str>,
) -> Result<PathBuf> {
    let inbox = source;

    // Build forward subject
    let fwd_subject = fwd_subject(&inbox.subject);

    let attachment_paths: Vec<String> = inbox
        .attachments
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();

    // Build frontmatter
    let mut fm = String::from("---\n");
    fm.push_str(&format!("from: {}\n", yaml_dq_escape(default_from)));
    fm.push_str("to: \"\"\n");
    fm.push_str(&format!("subject: {}\n", yaml_dq_escape(&fwd_subject)));
    fm.push_str("status: draft\n");
    // The creation time, as on a reply.
    fm.push_str(&format!("date: {}\n", Utc::now().to_rfc2822()));
    // The forward half of the same hook: `$Forwarded` on send (#TKT-0051).
    if let Some(message_id) = source_message_id(inbox) {
        fm.push_str(&format!("forwarded_from: \"{message_id}\"\n"));
    }
    if !attachment_paths.is_empty() {
        fm.push_str("attachments:\n");
        for path in &attachment_paths {
            fm.push_str(&format!("  - {}\n", yaml_dq_escape(path)));
        }
    }
    fm.push_str("---\n");

    // The forwarded message's header block, Outlook's labels one per line
    // with no separator line above them. Each line but the last ends in a
    // Markdown hard break (two trailing spaces): without a companion HTML the
    // send renders this block itself, and consecutive lines would otherwise
    // join into one paragraph that clients show as one long line (PERSO-169).
    // Not a trailing backslash: the plain part is this Markdown as written,
    // so a backslash would show there, while trailing spaces are invisible.
    // No value is Markdown-escaped; `markdown_to_html` shows tag-shaped text
    // in them as text.
    let header_fields = forward_header_fields(inbox);
    let fwd_header = header_fields
        .iter()
        .map(|(label, value)| format!("{label} {value}"))
        .collect::<Vec<_>>()
        .join("  \n");

    // The source's plain text, quoted as a reader sees it (PERSO-291).
    let clean_body = crate::body::for_reading(&inbox.body);

    // See create_reply_draft_from: the quote marker stays for splicing,
    // the per-account signature (#0099) goes above it in the reply area.
    // An empty body is the signature alone, laid out as a new draft's.
    let sig_block = signature.and_then(wrap_signature_block);
    let full_content = match (body, sig_block) {
        (ForwardBody::Empty, block) => {
            format!("{}\n\n{}", fm.trim_end(), block.unwrap_or_default())
        }
        (ForwardBody::Quoted, Some(block)) => format!(
            "{}\n\n\n{}\n{}\n\n{}\n\n{}\n",
            fm.trim_end(),
            block,
            QUOTE_MARKER,
            fwd_header,
            clean_body.trim()
        ),
        (ForwardBody::Quoted, None) => format!(
            "{}\n\n\n{}\n\n{}\n\n{}\n",
            fm.trim_end(),
            QUOTE_MARKER,
            fwd_header,
            clean_body.trim()
        ),
    };

    // Determine output path
    let output_dir = drafts_dir.unwrap_or_else(|| Path::new("."));
    if let Some(dir) = drafts_dir {
        crate::config::create_private_dir_all(dir)?;
    }
    let date_prefix = Utc::now().format("%Y-%m-%d-%H%M").to_string();
    let sender_slug = slugify_sender(&inbox.from);
    let subject_slug = slugify_subject(&fwd_subject);
    let filename = if subject_slug.is_empty() {
        format!("{}_{}_email.md", date_prefix, sender_slug)
    } else {
        format!("{}_{}_{}.md", date_prefix, sender_slug, subject_slug)
    };
    let mut dest = output_dir.join(&filename);

    // Avoid overwriting
    if dest.exists() {
        let mut counter = 1;
        loop {
            let name = if subject_slug.is_empty() {
                format!("{}_{}_email-{}.md", date_prefix, sender_slug, counter)
            } else {
                format!(
                    "{}_{}_{}-{}.md",
                    date_prefix, sender_slug, subject_slug, counter
                )
            };
            dest = output_dir.join(&name);
            if !dest.exists() {
                break;
            }
            counter += 1;
        }
    }

    fs::write(&dest, full_content)?;

    // Create companion HTML for the forward, its header values escaped as in
    // create_reply_draft_from (PERSO-169); an empty body quotes nothing.
    // The header is Outlook's: bold labels in a block under a thin #B5C4DF
    // top border, the bordered `From:`/`Sent:` block
    // `parse::draft_reply_boundary` takes for the start of a quote, then a
    // blank line (the paragraph's bottom margin) and the original. A
    // plain-text original gets the block too, over its text escaped and kept
    // as its lines run, so its sent copy carries the border and a copy edited
    // in Outlook still imports with the original below the quote marker.
    if body == ForwardBody::Quoted {
        let header_lines = header_fields
            .iter()
            .map(|(label, value)| format!("<b>{label}</b> {}", escape_html_text(value)))
            .collect::<Vec<_>>()
            .join("<br>\n");
        let original = match inbox.html.as_deref() {
            Some(html) => format!(
                "<div>\n{}\n</div>",
                crate::parse::neutralize_draft_marks(html)
            ),
            None => format!(
                "<div style=\"white-space:pre-wrap\">{}</div>",
                escape_html_text(clean_body.trim())
            ),
        };
        let wrapped = format!(
            "<div style=\"border:none;border-top:solid #B5C4DF 1.0pt;padding:3.0pt 0cm 0cm 0cm\">\n\
             <p style=\"margin:0 0 12.0pt 0\">{header_lines}</p>\n\
             </div>\n\
             {original}",
        );
        fs::write(dest.with_extension("html"), wrapped)?;
    }

    Ok(dest)
}

/// New recipient/subject values for an in-place draft frontmatter rewrite.
/// Empty strings clear the corresponding optional field (to/cc/bcc).
pub struct DraftRecipientEdit {
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
}

/// Rewrite ONLY the `to`/`cc`/`bcc`/`subject` frontmatter fields of an
/// existing draft file in place, preserving the body and every other
/// frontmatter field byte-for-byte.
///
/// The file must begin with a `---` fence and contain a closing `---`.
/// Files with missing/malformed frontmatter are rejected with an error so
/// the caller can surface a status message without any data loss (the file
/// is only written on the success path).
///
/// Existing `to:`/`cc:`/`bcc:`/`subject:` lines are replaced where present;
/// missing recipient/subject keys are appended just before the closing
/// fence. Empty recipient values are written as a bare key (e.g. `cc:`),
/// matching the new-draft skeleton convention.
pub fn rewrite_draft_recipients(path: &Path, edit: &DraftRecipientEdit) -> Result<()> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read file: {}", path.display()))?;

    // Detect the dominant line ending so we can re-emit the frontmatter with
    // the same style the file already uses (avoids mixed CRLF/LF endings).
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    // Split off the opening fence without touching the body bytes.
    let after_open = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
        .ok_or_else(|| anyhow!("No frontmatter found (file does not start with '---')"))?;

    // Collect frontmatter lines up to the closing fence (a line that is
    // exactly `---`). Everything after that newline is the untouched body.
    let mut fm_lines: Vec<String> = Vec::new();
    let mut body = String::new();
    let mut closed = false;
    let mut cursor = 0usize;
    while cursor < after_open.len() {
        let rest = &after_open[cursor..];
        let (line, advance) = match rest.find('\n') {
            Some(nl) => (&rest[..nl], nl + 1),
            None => (rest, rest.len()),
        };
        let trimmed = line.trim_end_matches('\r');
        if trimmed == "---" {
            closed = true;
            body = after_open[cursor + advance..].to_string();
            break;
        }
        fm_lines.push(trimmed.to_string());
        cursor += advance;
    }
    if !closed {
        return Err(anyhow!("Malformed frontmatter: no closing '---' fence"));
    }

    let to_line = if edit.to.trim().is_empty() {
        "to:".to_string()
    } else {
        format!("to: {}", yaml_dq_escape(&edit.to))
    };
    let cc_line = if edit.cc.trim().is_empty() {
        "cc:".to_string()
    } else {
        format!("cc: {}", yaml_dq_escape(&edit.cc))
    };
    let bcc_line = if edit.bcc.trim().is_empty() {
        "bcc:".to_string()
    } else {
        format!("bcc: {}", yaml_dq_escape(&edit.bcc))
    };
    let subject_line = format!("subject: {}", yaml_dq_escape(&edit.subject));

    // Rebuild the frontmatter line list, replacing the four managed keys in
    // place (only when they appear at top level, i.e. zero indentation) and
    // dropping any continuation lines belonging to a replaced multiline
    // scalar. Every other top-level entry — including its own continuation
    // block — is copied verbatim.
    let mut out_lines: Vec<String> = Vec::new();
    let mut wrote_to = false;
    let mut wrote_cc = false;
    let mut wrote_bcc = false;
    let mut wrote_subject = false;
    let mut i = 0usize;
    while i < fm_lines.len() {
        let line = &fm_lines[i];
        // A top-level key line has no leading whitespace. Indented lines are
        // continuation lines of the previous entry (block scalars, nested
        // mappings, flow continuations) and are never matched as managed
        // keys — they are copied verbatim below.
        let is_top_level = !line.starts_with(' ') && !line.starts_with('\t');
        let managed: Option<&str> = if is_top_level {
            if line == "to:" || line.starts_with("to: ") {
                Some("to")
            } else if line == "cc:" || line.starts_with("cc: ") {
                Some("cc")
            } else if line == "bcc:" || line.starts_with("bcc: ") {
                Some("bcc")
            } else if line == "subject:" || line.starts_with("subject: ") {
                Some("subject")
            } else {
                None
            }
        } else {
            None
        };

        match managed {
            Some(key) => {
                match key {
                    "to" => {
                        out_lines.push(to_line.clone());
                        wrote_to = true;
                    }
                    "cc" => {
                        out_lines.push(cc_line.clone());
                        wrote_cc = true;
                    }
                    "bcc" => {
                        out_lines.push(bcc_line.clone());
                        wrote_bcc = true;
                    }
                    _ => {
                        out_lines.push(subject_line.clone());
                        wrote_subject = true;
                    }
                }
                // Skip the replaced key line and every continuation line that
                // follows it (any more-indented line): folded `>`, literal
                // `|`, indent-continued plain scalars, and block
                // sequences/mappings nested under the key.
                //
                // Blank or whitespace-only lines are legal *inside* a block
                // scalar (they separate paragraphs), so they must be consumed
                // too — but only when a further indented line follows them.
                // A trailing blank line that precedes the next top-level key
                // belongs to the document, not the scalar, and must survive.
                i += 1;
                while i < fm_lines.len() {
                    let cont = &fm_lines[i];
                    if cont.starts_with(' ') || cont.starts_with('\t') {
                        i += 1;
                    } else if cont.trim().is_empty() {
                        // Blank line: only consumable if a later indented line
                        // continues the scalar block. Look ahead past any run
                        // of blank lines to find the first non-blank line.
                        let mut j = i + 1;
                        while j < fm_lines.len() && fm_lines[j].trim().is_empty() {
                            j += 1;
                        }
                        let continues = j < fm_lines.len()
                            && (fm_lines[j].starts_with(' ') || fm_lines[j].starts_with('\t'));
                        if continues {
                            i += 1;
                        } else {
                            break;
                        }
                    } else {
                        break;
                    }
                }
            }
            None => {
                out_lines.push(line.clone());
                i += 1;
            }
        }
    }

    if !wrote_to {
        out_lines.push(to_line);
    }
    if !wrote_cc {
        out_lines.push(cc_line);
    }
    if !wrote_bcc {
        out_lines.push(bcc_line);
    }
    if !wrote_subject {
        out_lines.push(subject_line);
    }

    let mut rebuilt = String::new();
    rebuilt.push_str("---");
    rebuilt.push_str(newline);
    for line in out_lines {
        rebuilt.push_str(&line);
        rebuilt.push_str(newline);
    }
    rebuilt.push_str("---");
    rebuilt.push_str(newline);
    rebuilt.push_str(&body);

    write_atomic(path, rebuilt.as_bytes())
        .with_context(|| format!("Failed to write file: {}", path.display()))?;
    Ok(())
}

/// Append `entry` to the `attachments:` list of a draft's frontmatter in
/// place, preserving the body and every other frontmatter field
/// byte-for-byte (#0098).
///
/// A bare or already-populated top-level `attachments:` key gains one more
/// `  - "<entry>"` item after its last existing item; a draft with no
/// `attachments:` key at all gains the key and the item just before the
/// closing fence. `entry` is stored double-quoted and escaped exactly as the
/// forward builder writes attachment paths, so a `~`-relative path survives
/// verbatim to be expanded by [`crate::send`]'s `resolve_attachment_paths` at
/// send time -- the same entry a hand-edit would have produced.
///
/// The file must begin with a `---` fence and contain a closing `---`; a
/// malformed frontmatter is rejected without a write, the same guard
/// [`rewrite_draft_recipients`] applies (the file is only written on success).
pub fn append_draft_attachment(path: &Path, entry: &str) -> Result<()> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read file: {}", path.display()))?;
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let after_open = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
        .ok_or_else(|| anyhow!("No frontmatter found (file does not start with '---')"))?;

    // Split the frontmatter lines from the untouched body, the same way
    // `rewrite_draft_recipients` does.
    let mut fm_lines: Vec<String> = Vec::new();
    let mut body = String::new();
    let mut closed = false;
    let mut cursor = 0usize;
    while cursor < after_open.len() {
        let rest = &after_open[cursor..];
        let (line, advance) = match rest.find('\n') {
            Some(nl) => (&rest[..nl], nl + 1),
            None => (rest, rest.len()),
        };
        let trimmed = line.trim_end_matches('\r');
        if trimmed == "---" {
            closed = true;
            body = after_open[cursor + advance..].to_string();
            break;
        }
        fm_lines.push(trimmed.to_string());
        cursor += advance;
    }
    if !closed {
        return Err(anyhow!("Malformed frontmatter: no closing '---' fence"));
    }

    let item = format!("  - {}", yaml_dq_escape(entry));

    // The top-level `attachments:` key, if any. An indented line is a
    // continuation (one of the list items) and is never matched as the key.
    let key_idx = fm_lines.iter().position(|line| {
        let is_top_level = !line.starts_with(' ') && !line.starts_with('\t');
        is_top_level && line.starts_with("attachments:")
    });

    match key_idx {
        Some(key_idx) => {
            // A flow-style value (`attachments: []`, `attachments: ["/a"]`)
            // cannot take a block item: inserting `  - "x"` after it would
            // produce YAML `parse_email_draft` rejects. Drafts are hand- and
            // agent-edited files, so the shape is reachable; refuse without a
            // write rather than corrupt the draft.
            let value = fm_lines[key_idx]["attachments:".len()..].trim();
            if !value.is_empty() && !value.starts_with('#') {
                return Err(anyhow!(
                    "attachments uses an inline value ({value}); edit the draft file to the block list form first"
                ));
            }
            // Insert after the key's existing item block: the run of indented
            // continuation lines immediately following the key line.
            let mut insert_at = key_idx + 1;
            while insert_at < fm_lines.len()
                && (fm_lines[insert_at].starts_with(' ') || fm_lines[insert_at].starts_with('\t'))
            {
                insert_at += 1;
            }
            fm_lines.insert(insert_at, item);
        }
        None => {
            fm_lines.push("attachments:".to_string());
            fm_lines.push(item);
        }
    }

    let mut rebuilt = String::new();
    rebuilt.push_str("---");
    rebuilt.push_str(newline);
    for line in fm_lines {
        rebuilt.push_str(&line);
        rebuilt.push_str(newline);
    }
    rebuilt.push_str("---");
    rebuilt.push_str(newline);
    rebuilt.push_str(&body);

    write_atomic(path, rebuilt.as_bytes())
        .with_context(|| format!("Failed to write file: {}", path.display()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// A draft's attachment list (#0131): one implementation for the daemon's
// `draft.attachments`, `draft.attach` and `draft.detach`, and every client.
// ---------------------------------------------------------------------------

/// `~` and `~/rest` against `home`; anything else as typed.
pub fn expand_home(input: &str, home: Option<&Path>) -> PathBuf {
    match (input, home) {
        ("~", Some(home)) => home.to_path_buf(),
        (_, Some(home)) if input.starts_with("~/") => home.join(&input[2..]),
        _ => PathBuf::from(input),
    }
}

/// Where the send path finds one entry of a draft's `attachments:` list: `~`
/// against `home`, an absolute path as it is, and a relative one against the
/// draft file's own directory (ATT-03's accepted divergence).
///
/// An entry that is empty after trimming (`- ""`, `- " "`) names no file and
/// resolves to `None`: joined to the draft's directory it would be that
/// directory, whose every file, the draft itself and its siblings, a folder
/// entry attaches. Each caller says what it does with one; the words are
/// [`empty_attachment_entry`]'s.
///
/// The one resolver for an entry: the send path's `resolve_attachment_paths`,
/// [`validate_draft`] and the daemon's `draft.attachments` all go through it,
/// so validate, preview and send never disagree on a padded entry (PERSO-215).
pub fn resolve_attachment_entry(
    entry: &str,
    draft_dir: &Path,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let entry = entry.trim();
    if entry.is_empty() {
        return None;
    }
    let expanded = expand_home(entry, home);
    Some(if expanded.is_absolute() {
        expanded
    } else {
        draft_dir.join(expanded)
    })
}

/// What `mp draft validate` and the send preview warn, and a refused send says,
/// about an entry [`resolve_attachment_entry`] resolves to no path.
pub fn empty_attachment_entry(entry: &str) -> String {
    format!("Attachment entry is empty: {entry:?}")
}

/// The files one entry of a draft's `attachments:` list contributes to a
/// send: the path [`resolve_attachment_entry`] gives, or, when that is a
/// folder, every regular file directly inside it (non-recursive, sorted by
/// path, dotfiles skipped), so a draft can name one folder instead of
/// listing every file in it. A path that is neither a readable folder nor an
/// existing file is passed through, for its reader to report as missing; an
/// entry empty after trimming is an error in [`empty_attachment_entry`]'s
/// words.
///
/// The send path's `resolve_attachment_paths` and the TUI's `o` on a draft
/// both expand an entry through it, so `o` opens what the send attaches.
pub fn attachment_entry_files(
    entry: &str,
    draft_dir: &Path,
    home: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let Some(path) = resolve_attachment_entry(entry, draft_dir, home) else {
        bail!(empty_attachment_entry(entry));
    };
    if !path.is_dir() {
        return Ok(vec![path]);
    }
    let mut files = Vec::new();
    for dent in
        fs::read_dir(&path).with_context(|| format!("Failed to read attachment folder: {entry}"))?
    {
        let file = dent
            .with_context(|| format!("Failed to read attachment folder: {entry}"))?
            .path();
        let is_dotfile = file
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'));
        if file.is_file() && !is_dotfile {
            files.push(file);
        }
    }
    // Deterministic order so the same folder always attaches the same
    // sequence; `read_dir` yields entries in arbitrary order.
    files.sort();
    Ok(files)
}

/// One entry of a draft's `attachments:` list as the daemon's
/// `draft.attachments` answers it, so no client resolves an entry itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedAttachmentEntry {
    /// Where [`resolve_attachment_entry`] finds it; `None` for an entry
    /// empty after trimming.
    pub path: Option<PathBuf>,
    /// Whether something is there now: a file or a folder.
    pub exists: bool,
    /// Whether `path` is a folder, which the send expands into `files`.
    pub folder: bool,
    /// What the send attaches for the entry: the file itself, a folder's
    /// regular files as [`attachment_entry_files`] expands them, and none
    /// for a missing entry, an empty folder or one that does not read.
    pub files: Vec<PathBuf>,
}

/// The daemon's reading of one entry of a draft's `attachments:` list, which
/// `draft.attachments`, `draft.attach` and `draft.detach` answer (PERSO-215):
/// the TUI's `o` and the desktop open the `files` it lists, the very files
/// the send attaches, and show a folder as one.
pub fn list_attachment_entry(
    entry: &str,
    draft_dir: &Path,
    home: Option<&Path>,
) -> ListedAttachmentEntry {
    let path = resolve_attachment_entry(entry, draft_dir, home);
    let folder = path.as_deref().is_some_and(Path::is_dir);
    let exists = folder || path.as_deref().is_some_and(Path::is_file);
    let files = if exists {
        attachment_entry_files(entry, draft_dir, home).unwrap_or_default()
    } else {
        Vec::new()
    };
    ListedAttachmentEntry {
        path,
        exists,
        folder,
        files,
    }
}

/// Two paths name one file: compared canonically when both exist.
fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Append the file the user typed to the draft at `path` (the TUI's `ta`),
/// with checks stricter than its prompt, which only asks that the path
/// exists: the path is absolute or `~`-relative, names a file rather than a
/// directory, and is not attached already. The
/// entry is stored as typed, trimmed, so a `~` path stays portable; the
/// error is the sentence a user reads.
pub fn attach_checked(path: &Path, input: &str, home: Option<&Path>) -> Result<()> {
    let typed = input.trim();
    if typed.is_empty() {
        bail!("Type the path of the file to attach");
    }
    let file = expand_home(typed, home);
    if !file.is_absolute() {
        bail!("`{typed}` is not an absolute path; start it with / or ~");
    }
    if file.is_dir() {
        bail!("{typed} is a directory; attach a file");
    }
    if !file.is_file() {
        bail!("No such file: {typed}");
    }
    let draft = crate::draft::parse_email_draft(path)
        .with_context(|| format!("{} does not parse", path.display()))?;
    let dir = path.parent().unwrap_or(Path::new("/"));
    if let Some(dup) = draft
        .frontmatter
        .attachments
        .unwrap_or_default()
        .iter()
        .find(|e| resolve_attachment_entry(e, dir, home).is_some_and(|p| same_file(&p, &file)))
    {
        bail!("{dup} is already attached");
    }
    append_draft_attachment(path, typed)
}

/// Remove entry `index` from the `attachments:` list of the draft at `path`;
/// the file it named is not touched. The body and every other line stay byte
/// for byte, and a list whose lines do not read one entry each is refused
/// rather than rewritten.
pub fn remove_draft_attachment(path: &Path, index: usize) -> Result<()> {
    let draft = crate::draft::parse_email_draft(path)
        .with_context(|| format!("{} does not parse", path.display()))?;
    let entries = draft.frontmatter.attachments.unwrap_or_default();
    if index >= entries.len() {
        bail!(
            "the draft lists {} attachments, no number {}",
            entries.len(),
            index + 1
        );
    }
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read file: {}", path.display()))?;
    let (rewritten, count) = remove_attachment_line(&content, index).map_err(|e| anyhow!(e))?;
    if count != entries.len() {
        bail!(
            "the attachments list of {} does not read one entry per line; edit the draft file",
            path.display()
        );
    }
    write_atomic(path, rewritten.as_bytes())
        .with_context(|| format!("Failed to write file: {}", path.display()))
}

/// `content` with item `index` of its top-level `attachments:` block list
/// removed, and the number of items the list had. The body and every other
/// line stay byte for byte; an emptied list keeps its bare key, as a new
/// draft's skeleton has it. A flow-style value or an item that spans lines
/// is refused, as `append_draft_attachment` refuses one.
fn remove_attachment_line(content: &str, index: usize) -> Result<(String, usize), String> {
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let after_open = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
        .ok_or("No frontmatter found (file does not start with '---')")?;
    let mut lines: Vec<&str> = Vec::new();
    let mut body = None;
    let mut cursor = 0usize;
    while cursor < after_open.len() {
        let rest = &after_open[cursor..];
        let (line, advance) = match rest.find('\n') {
            Some(nl) => (&rest[..nl], nl + 1),
            None => (rest, rest.len()),
        };
        let line = line.trim_end_matches('\r');
        if line == "---" {
            body = Some(&after_open[cursor + advance..]);
            break;
        }
        lines.push(line);
        cursor += advance;
    }
    let body = body.ok_or("Malformed frontmatter: no closing '---' fence")?;
    let indented = |l: &str| l.starts_with(' ') || l.starts_with('\t');
    let key = lines
        .iter()
        .position(|l| !indented(l) && l.starts_with("attachments:"))
        .ok_or("the draft lists no attachments")?;
    let value = lines[key]["attachments:".len()..].trim();
    if !value.is_empty() && !value.starts_with('#') {
        return Err(format!(
            "attachments uses an inline value ({value}); edit the draft file to the block list form first"
        ));
    }
    let mut end = key + 1;
    while end < lines.len() && indented(lines[end]) {
        end += 1;
    }
    let block = key + 1..end;
    let items: Vec<usize> = block
        .clone()
        .filter(|&i| {
            let t = lines[i].trim_start();
            t == "-" || t.starts_with("- ")
        })
        .collect();
    if items.len() != block.len() {
        return Err(
            "an attachment entry spans several lines; edit the draft file to remove it".into(),
        );
    }
    let at = *items.get(index).ok_or_else(|| {
        format!(
            "the draft lists {} attachments, no number {}",
            items.len(),
            index + 1
        )
    })?;
    lines.remove(at);
    let mut out = String::with_capacity(content.len());
    out.push_str("---");
    out.push_str(newline);
    for line in lines {
        out.push_str(line);
        out.push_str(newline);
    }
    out.push_str("---");
    out.push_str(newline);
    out.push_str(body);
    Ok((out, items.len()))
}

/// Atomically overwrite `path` by writing to a temp sibling then renaming
/// over the destination. Mirrors `secrets::write_secret_file_atomic` minus the
/// fixed 0600 mode — drafts are plain files, so this preserves the permission
/// semantics of an ordinary overwrite.
///
/// A rename replaces the destination inode, so the target's permission bits
/// would otherwise be reset to whatever the umask gives the temp file: a
/// draft the user had chmod'ed to 0600 came back 0644 after every status
/// change. When the target exists, its mode is copied onto the temp file
/// *before* the payload is written, so the content is never briefly readable
/// under wider permissions. A new file keeps default umask behaviour.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;

    #[cfg(unix)]
    let existing_mode = {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path)
            .ok()
            .map(|m| m.permissions().mode() & 0o7777)
    };

    // `<draft>.mp-tmp.<pid>.<n>`: the `mp-tmp` extension never collides with
    // (and clobbers) a real user file named `<draft>.tmp`, and the pid with a
    // process-wide counter gives every call its own name, so two threads
    // writing one draft never remove or reuse each other's temp file. A file
    // of that name can only be left by a crashed process that had this pid,
    // so it is removed as stale.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("mp-tmp.{}.{n}", std::process::id()));
    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(anyhow!(e))
                .with_context(|| format!("Failed to remove stale temp file: {}", tmp.display()))
        }
    }

    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("Failed to create temp file: {}", tmp.display()))?;
    #[cfg(unix)]
    if let Some(mode) = existing_mode {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(mode))
            .with_context(|| {
                format!(
                    "Failed to preserve permissions ({mode:o}) on temp file: {}",
                    tmp.display()
                )
            })?;
    }
    file.write_all(data)
        .with_context(|| format!("Failed to write temp file: {}", tmp.display()))?;
    file.sync_all()
        .with_context(|| format!("Failed to flush temp file: {}", tmp.display()))?;
    drop(file);

    fs::rename(&tmp, path)
        .with_context(|| format!("Failed to rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

/// YAML double-quote escape for a scalar string value.
///
/// Every value it writes stays on its own line: besides `\\` and `"`, the
/// control characters are escaped (`\n`, `\r`, `\t`, `\xNN`), as are DEL, the
/// C1 controls and the Unicode line/paragraph separators YAML would fold.
/// That matters because the values are header-derived: mailparse decodes RFC
/// 2047 encoded-words, so a Subject can carry a real newline, and written raw
/// it would open new top-level keys (`bcc:`, `attachments:`) in the draft.
/// YAML 1.2 `c-printable`: the characters a YAML stream may carry raw.
fn yaml_printable(c: char) -> bool {
    matches!(c,
        '\t' | '\n' | '\r' | '\u{20}'..='\u{7e}' | '\u{85}'
        | '\u{a0}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
}

/// Escape a header value for HTML text content: `&` first, then the angle
/// brackets that would open a tag and the double quote, so the value reads the
/// same in a browser as it does in the plain-text part.
fn escape_html_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

fn yaml_dq_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || ('\u{7f}'..='\u{9f}').contains(&c) => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            // Line separators and the BOM are printable but a reader may
            // break or strip on them.
            '\u{2028}' | '\u{2029}' | '\u{feff}' => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            // Anything else outside YAML 1.2 `c-printable` (U+FFFE, U+FFFF)
            // is rejected by the reader, so a raw one would make the whole
            // draft unreadable.
            c if !yaml_printable(c) => {
                let n = c as u32;
                if n <= 0xffff {
                    out.push_str(&format!("\\u{n:04x}"));
                } else {
                    out.push_str(&format!("\\U{n:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What to write for one top-level frontmatter key in
/// [`rewrite_frontmatter_scalars`].
#[derive(Debug, Clone)]
enum FieldWrite {
    /// Set the key to this raw YAML scalar (already quoted/escaped by the
    /// caller). Appended just before the closing fence when the key is
    /// absent.
    Set(String),
    /// Reset the key to a bare `key:` (deserializes to `None`) when it is
    /// present. Never appended: a key that was not there stays away, so we
    /// do not sprinkle `cc: null`-style noise into user files.
    ClearIfPresent,
}

/// Rewrite ONLY the listed top-level frontmatter keys of `content`,
/// preserving the body and every other frontmatter byte.
///
/// This is the shared write path behind the status transitions
/// ([`mark_as_approved`] and [`mark_as_draft`]; the `sent` transition went
/// with the local sent `.md` in #0037).
/// They used to parse into [`EmailFrontmatter`] and re-serialize, which
/// silently dropped every field that struct does not model -- including
/// `date:`, the creation time the drafts listing orders on, so an approved
/// draft teleported to the bottom of the list. Line surgery keeps unknown and user-added
/// fields intact.
///
/// Matching is the same as [`rewrite_draft_recipients`]: only zero-indent
/// key lines are managed, and a replaced key's continuation lines (block
/// scalars, nested mappings) are dropped with it.
fn rewrite_frontmatter_scalars(content: &str, updates: &[(&str, FieldWrite)]) -> Result<String> {
    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let after_open = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
        .ok_or_else(|| anyhow!("No frontmatter found (file does not start with '---')"))?;

    // Split frontmatter lines from the untouched body at the closing fence.
    let mut fm_lines: Vec<String> = Vec::new();
    let mut body = String::new();
    let mut closed = false;
    let mut cursor = 0usize;
    while cursor < after_open.len() {
        let rest = &after_open[cursor..];
        let (line, advance) = match rest.find('\n') {
            Some(nl) => (&rest[..nl], nl + 1),
            None => (rest, rest.len()),
        };
        let trimmed = line.trim_end_matches('\r');
        if trimmed == "---" {
            closed = true;
            body = after_open[cursor + advance..].to_string();
            break;
        }
        fm_lines.push(trimmed.to_string());
        cursor += advance;
    }
    if !closed {
        return Err(anyhow!("Malformed frontmatter: no closing '---' fence"));
    }

    let mut written = vec![false; updates.len()];
    let mut out_lines: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < fm_lines.len() {
        let line = &fm_lines[i];
        // Indented lines are continuation lines of the previous entry and
        // are never matched as managed keys.
        let is_top_level = !line.starts_with(' ') && !line.starts_with('\t');
        let managed = if is_top_level {
            updates.iter().position(|(key, _)| {
                line.len() > key.len()
                    && line.starts_with(key)
                    && line.as_bytes()[key.len()] == b':'
                    && line[key.len() + 1..]
                        .chars()
                        .next()
                        .is_none_or(|c| c == ' ')
            })
        } else {
            None
        };

        match managed {
            Some(pos) => {
                let (key, write) = &updates[pos];
                out_lines.push(match write {
                    FieldWrite::Set(value) => format!("{key}: {value}"),
                    FieldWrite::ClearIfPresent => format!("{key}:"),
                });
                written[pos] = true;
                // Skip the replaced key line and its continuation lines
                // (any more-indented line), including blank lines interior
                // to a block scalar but not a trailing one.
                i += 1;
                while i < fm_lines.len() {
                    let cont = &fm_lines[i];
                    if cont.starts_with(' ') || cont.starts_with('\t') {
                        i += 1;
                    } else if cont.trim().is_empty() {
                        let mut j = i + 1;
                        while j < fm_lines.len() && fm_lines[j].trim().is_empty() {
                            j += 1;
                        }
                        let continues = j < fm_lines.len()
                            && (fm_lines[j].starts_with(' ') || fm_lines[j].starts_with('\t'));
                        if continues {
                            i += 1;
                        } else {
                            break;
                        }
                    } else {
                        break;
                    }
                }
            }
            None => {
                out_lines.push(line.clone());
                i += 1;
            }
        }
    }

    for (pos, (key, write)) in updates.iter().enumerate() {
        if written[pos] {
            continue;
        }
        if let FieldWrite::Set(value) = write {
            out_lines.push(format!("{key}: {value}"));
        }
    }

    let mut rebuilt = String::new();
    rebuilt.push_str("---");
    rebuilt.push_str(newline);
    for line in out_lines {
        rebuilt.push_str(&line);
        rebuilt.push_str(newline);
    }
    rebuilt.push_str("---");
    rebuilt.push_str(newline);
    rebuilt.push_str(&body);
    Ok(rebuilt)
}

/// Read `path`, apply [`rewrite_frontmatter_scalars`], write it back
/// atomically. The file is only touched on the success path.
fn rewrite_frontmatter_scalars_at(path: &Path, updates: &[(&str, FieldWrite)]) -> Result<()> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read file: {}", path.display()))?;
    let rebuilt = rewrite_frontmatter_scalars(&content, updates)?;
    write_atomic(path, rebuilt.as_bytes())
        .with_context(|| format!("Failed to write file: {}", path.display()))
}

/// Refuse an `id:` that YAML did not read as a string, before the frontmatter
/// is deserialised (#0083).
///
/// [`crate::types::EmailFrontmatter`]'s own `id` deserialiser rejects the same
/// thing, but it cannot see all of it: `gray_matter` coerces its `Pod` through
/// `serde_json` on the way to the struct, and `id: 8808e70039225152` is a YAML
/// float whose value is infinity, which JSON has no representation for and so
/// flattens to `null` -- indistinguishable, by the time serde sees it, from a
/// bare `id:` key. That is exactly the #0077 shape that used to be silently
/// re-minted, so the check that catches it has to run on the `Pod` itself.
fn reject_non_string_id(data: &gray_matter::Pod) -> Result<()> {
    let gray_matter::Pod::Hash(map) = data else {
        return Ok(());
    };
    match map.get("id") {
        None | Some(gray_matter::Pod::Null) | Some(gray_matter::Pod::String(_)) => Ok(()),
        Some(other) => {
            let kind = match other {
                gray_matter::Pod::Integer(_) | gray_matter::Pod::Float(_) => "a number",
                gray_matter::Pod::Boolean(_) => "a boolean",
                gray_matter::Pod::Array(_) => "a list",
                _ => "a mapping",
            };
            Err(anyhow!(
                "frontmatter 'id:' is {kind}, not a string: quote it (id: \"...\") so the draft keeps its identity"
            ))
        }
    }
}

/// Why a frontmatter block is not YAML, which is what a draft refusal says
/// instead of the `invalid type: null` the YAML engine leaves behind.
///
/// `gray_matter`'s YAML engine maps a block that does not load to
/// [`gray_matter::Pod::Null`] and drops the error, so
/// [`parse_email_draft_content`] reads the block again with the same parser
/// (`yaml-rust2`) to recover it, only on that failure path. It travels inside
/// the `anyhow` chain, where the daemon's diagnostic reads the line from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrontmatterSyntaxError {
    /// The 1-based line the parser stopped at, counted in the file rather
    /// than in the block; for a key written twice, the line of its second copy.
    pub line: Option<u32>,
    /// The reason, without the position.
    pub reason: String,
}

impl std::fmt::Display for FrontmatterSyntaxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.line {
            Some(line) => write!(f, "line {line}: {}", self.reason),
            None => f.write_str(&self.reason),
        }
    }
}

impl std::error::Error for FrontmatterSyntaxError {}

/// The first key a mapping of the block holds twice, with the block line of
/// its second copy, which `yaml-rust2`'s own duplicate error does not give: it
/// points at the end of the value instead, a line past a list.
///
/// Keys compare as the loader compares untagged ones, a plain scalar by the
/// value it resolves to and a quoted one as a string, so `1:` and `01:`
/// collide here as they do there. A tag is not read, which is why the scan
/// runs only once the loader has refused the block over a duplicate.
#[derive(Default)]
struct DuplicateKeys {
    /// One frame per open collection: a mapping's keys so far and whether its
    /// next node is a key, or `None` for a sequence.
    frames: Vec<Option<(std::collections::HashSet<yaml_rust2::Yaml>, bool)>>,
    first: Option<(String, usize)>,
}

impl DuplicateKeys {
    /// A node starts: in a mapping it is a key or a value, alternately.
    fn node(&mut self, key: Option<(&str, yaml_rust2::scanner::TScalarStyle)>, line: usize) {
        let Some(Some((keys, at_key))) = self.frames.last_mut() else {
            return;
        };
        if *at_key {
            if let Some((text, style)) = key {
                let value = if style == yaml_rust2::scanner::TScalarStyle::Plain {
                    yaml_rust2::Yaml::from_str(text)
                } else {
                    yaml_rust2::Yaml::String(text.to_string())
                };
                if !keys.insert(value) && self.first.is_none() {
                    self.first = Some((text.to_string(), line));
                }
            }
        }
        *at_key = !*at_key;
    }
}

impl yaml_rust2::parser::MarkedEventReceiver for DuplicateKeys {
    fn on_event(&mut self, event: yaml_rust2::Event, mark: yaml_rust2::scanner::Marker) {
        use yaml_rust2::Event;
        match event {
            Event::Scalar(text, style, ..) => self.node(Some((&text, style)), mark.line()),
            Event::Alias(_) => self.node(None, mark.line()),
            Event::SequenceStart(..) => {
                self.node(None, mark.line());
                self.frames.push(None);
            }
            Event::MappingStart(..) => {
                self.node(None, mark.line());
                self.frames.push(Some((Default::default(), true)));
            }
            Event::SequenceEnd | Event::MappingEnd => {
                self.frames.pop();
            }
            _ => {}
        }
    }
}

/// Why the frontmatter block `matter` of `content` does not load, or `None`
/// when it does (a block that is YAML `null`, which the deserialiser then
/// refuses on its own terms).
///
/// `matter` is the block as `gray_matter` hands it to its engine: trimmed, so
/// its first line is the first non-blank line after the opening `---`.
fn frontmatter_syntax_error(content: &str, matter: &str) -> Option<FrontmatterSyntaxError> {
    // The loader `gray_matter`'s engine runs, so the reason is the one it
    // refused the block over.
    let error = yaml_rust2::YamlLoader::load_from_str(matter).err()?;
    // Its duplicate error names whichever key the mapping holds last and
    // points past the value, so a scan of its own finds the key and its line.
    let duplicate = if error.info().ends_with("duplicated key in mapping") {
        let mut duplicates = DuplicateKeys::default();
        // The scan reaches the duplicate before the loader stopped on it, so
        // its own outcome adds nothing.
        let _ = yaml_rust2::parser::Parser::new_from_str(matter).load(&mut duplicates, false);
        duplicates.first
    } else {
        None
    };
    let (reason, block_line) = match duplicate {
        Some((key, line)) => (format!("the key {key:?} is written more than once"), line),
        None => (error.info().to_string(), error.marker().line()),
    };
    let block: Vec<&str> = content
        .lines()
        .skip(1)
        .take_while(|line| line.trim_end() != "---")
        .collect();
    let blank = block
        .iter()
        .take_while(|line| line.trim().is_empty())
        .count();
    // Past the opening delimiter and the blank lines the trim dropped; clamped
    // to the closing delimiter, which an error at the end of the block names.
    let line = (1 + blank + block_line).min(block.len() + 2);
    Some(FrontmatterSyntaxError {
        line: u32::try_from(line).ok(),
        reason,
    })
}

/// The frontmatter keys that hold addresses, the ones
/// [`quote_typed_addresses`] reads the way a person types them.
const ADDRESS_KEYS: [&str; 5] = ["to", "cc", "bcc", "from", "reply_to"];

/// `content`, a draft file, with each address line of its frontmatter
/// written the natural way, `to: "Omar Haddadin" <omar@example.com>`, turned
/// into the YAML that reads it as typed (PERSO-425).
///
/// That line is not YAML: a double-quoted scalar may be followed by nothing
/// but a comment, so the reader refuses the whole draft. Such a line is
/// rewritten as one double-quoted scalar holding the value exactly as typed,
/// the display name's quotes and escapes included, which is what the address
/// splitter and the send path need to keep a comma or a quote inside the name.
/// A comment after it (`# ...` after a blank, outside the quotes) stays a
/// comment after the scalar.
///
/// The rewrite is for the parse only, the file keeps what was typed, and
/// [`parse_email_draft_content`] asks for it only once YAML refused the file
/// as written, so a frontmatter that is YAML reads as YAML reads it, a flow
/// mapping's `to: "a@x",` line included. It touches a top-level line of an
/// [`ADDRESS_KEYS`] key whose value opens with a quoted string closed on the
/// same line and goes on past it with more than a comment, which is exactly
/// the line YAML refuses, and only when each entry of the value that opens
/// with a quoted string is a name typed before its address, followed by one
/// `<address>` and nothing else ([`typed_mailbox`]): a typo such as
/// `reply_to: "me@x" typo` stays refused at its line. An address line YAML
/// reads stays as it is when another line is the one refused. Every other
/// line, the body included, is left alone, and the line count stays, so a
/// refusal still names the file's line.
fn quote_typed_addresses(content: &str) -> std::borrow::Cow<'_, str> {
    let Ok(fences) = frontmatter_fences(content) else {
        return std::borrow::Cow::Borrowed(content);
    };
    let mut rewritten = String::with_capacity(content.len() + 16);
    rewritten.push_str(&content[..fences.header]);
    let mut changed = false;
    for line in content[fences.header..fences.close].split_inclusive('\n') {
        match quoted_address_line(line) {
            Some(quoted) => {
                rewritten.push_str(&quoted);
                changed = true;
            }
            None => rewritten.push_str(line),
        }
    }
    if !changed {
        return std::borrow::Cow::Borrowed(content);
    }
    rewritten.push_str(&content[fences.close..]);
    std::borrow::Cow::Owned(rewritten)
}

/// `line`, one frontmatter line with its line ending, as
/// [`quote_typed_addresses`] rewrites it, or `None` when it keeps it.
fn quoted_address_line(line: &str) -> Option<String> {
    let text = line.trim_end_matches(['\n', '\r']);
    let ending = &line[text.len()..];
    let (key, rest) = text.split_once(':')?;
    if !ADDRESS_KEYS.contains(&key) {
        return None;
    }
    let typed = rest.trim_start_matches([' ', '\t']);
    if typed.len() == rest.len() {
        // `to:"x"` is no `to` key to YAML.
        return None;
    }
    // What follows the value, a comment and the blanks before it, stays after
    // the scalar as it was typed.
    let value = typed[..comment_start(typed).unwrap_or(typed.len())].trim_end_matches([' ', '\t']);
    let name = double_quoted_len(value)?;
    if name == value.len() {
        // A quoted string alone, or followed by a comment, is YAML already.
        return None;
    }
    if !split_addresses(value)
        .iter()
        .all(|entry| !entry.starts_with('"') || typed_mailbox(entry))
    {
        return None;
    }
    Some(format!(
        "{key}: {}{}{ending}",
        yaml_dq_escape(value),
        &typed[value.len()..]
    ))
}

/// Whether `entry`, one address of a list, is a quoted display name followed
/// by one `<address>` and nothing else, blanks aside: `"Kim" <kim@x>`.
fn typed_mailbox(entry: &str) -> bool {
    let Some(name) = double_quoted_len(entry) else {
        return false;
    };
    let rest = entry[name..].trim_start_matches([' ', '\t']);
    let Some(address) = rest
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
    else {
        return false;
    };
    !address.trim().is_empty() && !address.contains(['<', '>'])
}

/// Where the YAML comment of a line's `value` starts: its first `#` after a
/// blank outside a double-quoted string; `None` when it has none.
fn comment_start(value: &str) -> Option<usize> {
    let (mut quoted, mut escaped, mut blank_before) = (false, false, false);
    for (at, c) in value.char_indices() {
        if quoted {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = false;
            }
        } else if c == '"' {
            quoted = true;
        } else if c == '#' && blank_before {
            return Some(at);
        }
        blank_before = !quoted && matches!(c, ' ' | '\t');
    }
    None
}

/// The byte length of the YAML double-quoted scalar `value` opens with,
/// closing quote included; `None` when it opens with none or the scalar does
/// not close on this line. A backslash escapes the character after it.
fn double_quoted_len(value: &str) -> Option<usize> {
    let mut chars = value.char_indices();
    if chars.next()?.1 != '"' {
        return None;
    }
    while let Some((at, c)) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '"' => return Some(at + 1),
            _ => {}
        }
    }
    None
}

pub fn parse_email_draft(path: &Path) -> Result<EmailDraft> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Failed to read file: {}", path.display()))?;
    parse_email_draft_content(path, &content)
}

/// [`parse_email_draft`] over bytes already read from `path`, so a caller that
/// hashes the file parses the very bytes it hashed (#0143).
pub fn parse_email_draft_content(path: &Path, content: &str) -> Result<EmailDraft> {
    let matter = Matter::<YAML>::new();
    let mut parsed = matter.parse(content);
    // A block YAML refuses loads as `null`: an address line typed the natural
    // way may be why, which the rewrite reads as typed.
    let content = if matches!(parsed.data, Some(gray_matter::Pod::Null)) {
        let typed = quote_typed_addresses(content);
        if let std::borrow::Cow::Owned(typed) = &typed {
            parsed = matter.parse(typed);
        }
        typed
    } else {
        std::borrow::Cow::Borrowed(content)
    };

    let data = parsed
        .data
        .ok_or_else(|| anyhow!("No frontmatter found in file"))?;
    if matches!(data, gray_matter::Pod::Null) {
        if let Some(error) = frontmatter_syntax_error(&content, &parsed.matter) {
            return Err(anyhow::Error::new(error).context("Failed to parse frontmatter"));
        }
    }
    reject_non_string_id(&data)?;
    let frontmatter: EmailFrontmatter =
        data.deserialize().context("Failed to parse frontmatter")?;

    let body_markdown = parsed.content.trim().to_string();

    Ok(EmailDraft {
        path: path.to_path_buf(),
        frontmatter,
        body_markdown,
    })
}

/// When a draft was created, in unix seconds: what every draft listing orders
/// by, newest first, so an edit or a status change never moves a draft.
///
/// The frontmatter `date:` first, which `mp draft new`, the compose wizards, a reply,
/// a forward and the draft mirror's import all write (RFC 2822; RFC 3339 is
/// read too, for a hand-written one). Else the `YYYY-MM-DD-HHMM` UTC prefix
/// a reply or forward file name carries, which is all an older one has (or a
/// bare `YYYY-MM-DD`, its midnight). Else the file's mtime, the one source an
/// edit moves, for a draft written by hand with neither.
///
/// The date and the file name are read by [`crate::parse::resolve_date`], the
/// rule every list row's `date_sort` comes from, so the TUI's date column and
/// this order agree.
pub fn created_at(date: Option<&str>, file_name: &str, mtime: i64) -> i64 {
    let date = date.map(|date| date.trim().to_string());
    let (_, sort) = crate::parse::resolve_date(&date, &date, Path::new(file_name));
    chrono::NaiveDateTime::parse_from_str(&sort, "%Y-%m-%dT%H:%M:%S")
        .map_or(mtime, |at| at.and_utc().timestamp())
}

pub fn validate_draft(draft: &EmailDraft) -> Result<Vec<String>> {
    let mut warnings = Vec::new();

    // Check that at least one recipient exists across to/cc/bcc
    let to_empty = draft
        .frontmatter
        .to
        .as_deref()
        .is_none_or(|s| s.trim().is_empty());
    let cc_empty = draft
        .frontmatter
        .cc
        .as_deref()
        .is_none_or(|s| s.trim().is_empty());
    let bcc_empty = draft
        .frontmatter
        .bcc
        .as_deref()
        .is_none_or(|s| s.trim().is_empty());
    if to_empty && cc_empty && bcc_empty {
        return Err(anyhow!("No recipients (to, cc, and bcc are all empty)"));
    }

    if draft.frontmatter.subject.is_empty() {
        return Err(anyhow!("Missing 'subject' field"));
    }

    if draft.body_markdown.is_empty() {
        warnings.push("Email body is empty".to_string());
    }

    // Validate email format (basic check). Display names that are not raw
    // RFC 5322 atext are auto-quoted before parsing, mirroring what
    // the send path does, so the validator does not flag addresses that we
    // know we will be able to send.
    let validate_field = |field: Option<&String>, name: &str| -> Result<()> {
        if let Some(value) = field {
            for email in split_addresses(value) {
                let normalized = normalize_address_for_smtp(&email);
                if normalized.parse::<lettre::message::Mailbox>().is_err() {
                    return Err(anyhow!("Invalid email address in '{}': {}", name, email));
                }
            }
        }
        Ok(())
    };
    validate_field(draft.frontmatter.to.as_ref(), "to")?;
    validate_field(draft.frontmatter.cc.as_ref(), "cc")?;
    validate_field(draft.frontmatter.bcc.as_ref(), "bcc")?;

    // Check attachments exist where the send path will look for them: a
    // relative entry beside the draft file (ATT-03), not in the cwd of
    // whichever process validates (PERSO-215). A folder entry is valid as
    // long as it holds at least one file, which `send` expands into
    // individual attachments.
    if let Some(attachments) = &draft.frontmatter.attachments {
        let dir = match draft.path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => dir,
            _ => Path::new("."),
        };
        let home = crate::config::home_dir();
        for attachment in attachments {
            let Some(resolved) = resolve_attachment_entry(attachment, dir, home.as_deref()) else {
                warnings.push(empty_attachment_entry(attachment));
                continue;
            };
            let path = resolved.as_path();
            if path.is_dir() {
                let has_file = fs::read_dir(path)
                    .ok()
                    .map(|entries| {
                        entries.flatten().any(|e| {
                            e.path().is_file()
                                && !e.file_name().to_str().is_some_and(|n| n.starts_with('.'))
                        })
                    })
                    .unwrap_or(false);
                if !has_file {
                    warnings.push(format!("Attachment folder is empty: {}", attachment));
                }
            } else if !path.exists() {
                warnings.push(format!("Attachment not found: {}", attachment));
            }
        }
    }

    Ok(warnings)
}

pub fn preview_draft(
    draft: &EmailDraft,
    smtp_config: &SmtpConfig,
    email_config: &EmailSettings,
    signature: Option<&str>,
    is_dry_run: bool,
) -> Result<()> {
    println!("\n{}", "=== Email Draft Preview ===".bold().cyan());
    println!(
        "{}: {}",
        "From".bold(),
        draft
            .frontmatter
            .from
            .as_ref()
            .unwrap_or(&smtp_config.default_from)
    );
    println!(
        "{}: {}",
        "To".bold(),
        draft.frontmatter.to.as_deref().unwrap_or("(bcc only)")
    );

    if let Some(cc) = &draft.frontmatter.cc {
        println!("{}: {}", "Cc".bold(), cc);
    }

    if let Some(bcc) = &draft.frontmatter.bcc {
        println!("{}: {}", "Bcc".bold(), bcc);
    }

    println!("{}: {}", "Subject".bold(), draft.frontmatter.subject);

    println!("\n{}\n", "--- Body Preview (first 500 chars) ---".dimmed());
    let preview: String = draft.body_markdown.chars().take(500).collect();
    println!("{}", preview);
    if draft.body_markdown.len() > 500 {
        println!("{}", "...".dimmed());
    }

    println!("\n{}", "--- Settings ---".dimmed());
    println!(
        "  Font: {} ({})",
        email_config.font_family, email_config.font_size
    );
    if let Some(sig) = signature {
        let sig_preview: String = sig.chars().take(50).collect();
        println!("  Signature: {} ...", sig_preview.replace('\n', " "));
    } else {
        println!("  Signature: {}", "none".dimmed());
    }

    println!("\n{}", "--- Status ---".dimmed());

    // Validate and show status
    match validate_draft(draft) {
        Ok(warnings) => {
            println!("{} Valid YAML frontmatter", "✓".green());
            println!(
                "{} Status: {}",
                "✓".green(),
                format!("{}", draft.frontmatter.status).yellow()
            );
            println!("{} All required fields present", "✓".green());

            for warning in warnings {
                println!("{} {}", "⚠".yellow(), warning);
            }
        }
        Err(e) => {
            println!("{} Validation error: {}", "✗".red(), e);
        }
    }

    if is_dry_run {
        println!(
            "\n{}\n",
            "[DRY RUN] Would send email (use 'send' subcommand to actually send)"
                .yellow()
                .bold()
        );
    }

    Ok(())
}

/// Mark a draft as sent, in place.
///
/// The local sent `.md` this used to write into `sent/` is gone with the rest
/// of the `.md` tree (#0037): the Sent copy is now the durable outbox's job,
/// which APPENDs it to the server and ingests it into the store. What is left
/// here is the draft's own bookkeeping, rewritten surgically in the draft's
/// bytes so `date:` and any field `EmailFrontmatter` does not model survive the
/// send.
///
/// A draft that was never written to disk (the synthetic one `mp event respond`
/// builds) has nothing to mark, and says so in the log rather than
/// materialising a file nobody asked for.
pub fn mark_draft_sent(draft: &EmailDraft, message_id: Option<&str>) -> Result<()> {
    info!("Updating status to sent: {}", draft.path.display());
    let sent_at = Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let sent_via = format!("mailypoppins v{}", env!("CARGO_PKG_VERSION"));

    let content = match fs::read_to_string(&draft.path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            log::debug!(
                "No draft file at {}; nothing to mark as sent",
                draft.path.display()
            );
            return Ok(());
        }
        Err(e) => {
            return Err(anyhow::Error::from(e))
                .context(format!("reading the draft {}", draft.path.display()))
        }
    };

    let new_content = rewrite_frontmatter_scalars(
        &content,
        &[
            ("status", FieldWrite::Set(EmailStatus::Sent.to_string())),
            ("sent_at", FieldWrite::Set(sent_at)),
            ("sent_via", FieldWrite::Set(yaml_dq_escape(&sent_via))),
            (
                "message_id",
                match message_id {
                    Some(id) => FieldWrite::Set(yaml_dq_escape(id)),
                    None => FieldWrite::ClearIfPresent,
                },
            ),
        ],
    )?;
    fs::write(&draft.path, new_content)?;

    // The companion HTML only exists to carry the quoted reply into the send;
    // once sent it is dead weight next to the draft.
    let html_companion = draft.path.with_extension("html");
    if html_companion.exists() {
        fs::remove_file(&html_companion).ok();
    }

    Ok(())
}

/// The directory a draft file is moved into when it leaves the drafts
/// directory (#0143): `drafts/.retired/` beside it.
///
/// The indexer and the watcher read only the top level of `drafts/`, so a
/// retired file leaves every list; it is kept because the drafts mirror reads
/// it as a tombstone (a server copy whose draft was retired is deleted, never
/// imported back) and prunes it after [`RETIRED_KEEP_SECS`].
pub const RETIRED_DIR: &str = ".retired";

/// How long a retired draft is kept before the drafts mirror prunes it: 30
/// days (Sylvain, #0143 decisions).
pub const RETIRED_KEEP_SECS: u64 = 30 * 24 * 60 * 60;

/// Retire the draft file at `path` and its HTML companion: move both into
/// [`RETIRED_DIR`] beside them, deleting nothing (#0143).
///
/// A name the directory already holds gets the time appended, so a second
/// draft of the same name never overwrites the first's tombstone. Tolerant of
/// a missing file, like the removal it replaced: a draft the index still lists
/// whose file is already gone retires cleanly. Returns where the draft went.
pub fn retire_draft_files(path: &Path) -> Result<Option<PathBuf>> {
    if !path.exists() {
        return Ok(None);
    }
    let target = retired_target(path)?;
    let html_companion = path.with_extension("html");
    if html_companion.exists() {
        fs::rename(&html_companion, target.with_extension("html")).ok();
    }
    fs::rename(path, &target).with_context(|| format!("retiring the draft {}", path.display()))?;
    // The retirement's own time, which the 30-day prune counts from: a rename
    // keeps the draft's last edit, which may already be older than that.
    if let Ok(file) = fs::File::options().write(true).open(&target) {
        file.set_modified(std::time::SystemTime::now()).ok();
    }
    info!(
        "Retired the draft {} to {}",
        path.display(),
        target.display()
    );
    Ok(Some(target))
}

/// A free name for the draft at `path` in the [`RETIRED_DIR`] beside it, which
/// is created when it is missing.
fn retired_target(path: &Path) -> Result<PathBuf> {
    let dir = path
        .parent()
        .map(|parent| parent.join(RETIRED_DIR))
        .ok_or_else(|| anyhow!("{} has no directory to retire into", path.display()))?;
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_else(|| "md".to_string());
    let mut target = dir.join(format!("{stem}.{ext}"));
    if target.exists() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        target = dir.join(format!("{stem}-{now}.{ext}"));
    }
    Ok(target)
}

/// Resolve the drafts directory using a fallback chain:
/// 1. If the user passed an explicit (non-default) path, use it as-is.
/// 2. Else if config_drafts_dir is set and points to an existing directory, use that.
/// 3. Else fall back to "." (current directory).
pub fn resolve_drafts_dir(cli_dir: &Path, config_drafts_dir: &Option<PathBuf>) -> PathBuf {
    if cli_dir != Path::new(".") {
        return cli_dir.to_path_buf();
    }
    if let Some(ref dir) = config_drafts_dir {
        if dir.is_dir() {
            return dir.clone();
        }
    }
    cli_dir.to_path_buf()
}

pub fn find_drafts(dir: &Path, status_filter: Option<EmailStatus>) -> Result<Vec<EmailDraft>> {
    let mut drafts = Vec::new();

    for entry in WalkDir::new(dir)
        .max_depth(1)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if path.is_file() && path.extension().is_some_and(|ext| ext == "md") {
            match parse_email_draft(path) {
                Ok(draft) => {
                    if let Some(ref filter) = status_filter {
                        if &draft.frontmatter.status == filter {
                            drafts.push(draft);
                        }
                    } else {
                        drafts.push(draft);
                    }
                }
                Err(e) => {
                    eprintln!("{} Skipping {}: {}", "⚠".yellow(), path.display(), e);
                }
            }
        }
    }

    Ok(drafts)
}

pub fn mark_as_approved(path: &Path) -> Result<String> {
    let draft = parse_email_draft(path)?;

    if draft.frontmatter.status == EmailStatus::Approved {
        return Ok(format!("Already approved: {}", path.display()));
    }

    if draft.frontmatter.status == EmailStatus::Sent {
        return Err(anyhow!("Cannot approve an already sent email"));
    }

    // Surgical `status:` rewrite: re-serializing `EmailFrontmatter` would
    // drop every field it does not model, including the `date:` line the
    // drafts listing orders on (the approved draft then jumped to the bottom
    // of the list) and any user-added key.
    rewrite_frontmatter_scalars_at(
        path,
        &[("status", FieldWrite::Set(EmailStatus::Approved.to_string()))],
    )?;

    Ok(format!("Marked as approved: {}", path.display()))
}

/// Reverse of [`mark_as_approved`] -- demote a draft back to `draft` status.
///
/// Useful when the user pressed `A` by mistake and wants to keep editing.
/// Only `approved` drafts can be demoted: `draft` is a no-op (returns an
/// `Already a draft` message), and a `sent` file is rejected with an error --
/// it has left the draft pipeline and must not be silently rewritten.
pub fn mark_as_draft(path: &Path) -> Result<String> {
    let draft = parse_email_draft(path)?;

    match draft.frontmatter.status {
        EmailStatus::Draft => return Ok(format!("Already a draft: {}", path.display())),
        EmailStatus::Approved => {}
        EmailStatus::Sent => {
            return Err(anyhow!("Cannot revert a sent email back to draft"));
        }
    }

    // Surgical `status:` rewrite, see `mark_as_approved`.
    rewrite_frontmatter_scalars_at(
        path,
        &[("status", FieldWrite::Set(EmailStatus::Draft.to_string()))],
    )?;

    Ok(format!("Marked as draft: {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{EmailDraft, EmailFrontmatter, EmailStatus};
    use std::path::PathBuf;

    /// `mp draft validate` expands `~` in an attachment entry to the test
    /// process's sandbox home on a thread with no override, never to the
    /// real home (PERSO-410).
    #[test]
    fn validate_expands_a_tilde_into_the_sandbox_on_another_thread() {
        let warnings = std::thread::spawn(|| {
            let home = crate::config::test_env::sandbox_home().expect("a sandbox");
            let name = format!("validate-probe-{}.txt", std::process::id());
            std::fs::create_dir_all(&home).expect("the sandbox");
            std::fs::write(home.join(&name), "probe").expect("the probe");
            let mut draft = make_draft("a@example.com", "Hi", "Body", EmailStatus::Draft);
            draft.frontmatter.attachments = Some(vec![format!("~/{name}")]);
            let warnings = validate_draft(&draft).expect("a valid draft");
            let _ = std::fs::remove_file(home.join(&name));
            warnings
        })
        .join()
        .expect("the spawned thread");
        assert!(
            !warnings
                .iter()
                .any(|w| w.starts_with("Attachment not found")),
            "{warnings:?}"
        );
    }

    /// An entry resolves as the send path resolves it.
    #[test]
    fn a_draft_entry_resolves_as_the_send_path_resolves_it() {
        let home = Path::new("/home/me");
        let dir = Path::new("/data/drafts");
        assert_eq!(
            resolve_attachment_entry("~/a.pdf", dir, Some(home)),
            Some(home.join("a.pdf"))
        );
        assert_eq!(
            resolve_attachment_entry("/abs/b.pdf", dir, Some(home)),
            Some(PathBuf::from("/abs/b.pdf"))
        );
        assert_eq!(
            resolve_attachment_entry("rel/c.pdf", dir, Some(home)),
            Some(dir.join("rel/c.pdf"))
        );
        // Empty after trimming, an entry names no file, never the draft's
        // own directory (PERSO-215).
        for empty in ["", " ", "\t "] {
            assert_eq!(resolve_attachment_entry(empty, dir, Some(home)), None);
        }
    }

    /// The prompt's checks, then an append, and a removal by index.
    #[test]
    fn attach_checks_what_the_prompt_checks_and_remove_rewrites_one_line() {
        let dir = tempfile::tempdir().expect("a scratch dir");
        let home = dir.path().join("home");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join("a.pdf"), b"a").unwrap();
        fs::write(home.join("b.pdf"), b"b").unwrap();
        let draft = dir.path().join("d.md");
        fs::write(&draft, "---\nid: d1\nto: x@example.com\nsubject: s\nstatus: draft\nattachments:\n---\n\nBody\n").unwrap();
        let entries = |p: &Path| {
            parse_email_draft(p)
                .unwrap()
                .frontmatter
                .attachments
                .unwrap_or_default()
        };

        attach_checked(&draft, " ~/a.pdf ", Some(&home)).unwrap();
        let b = home.join("b.pdf").display().to_string();
        attach_checked(&draft, &b, Some(&home)).unwrap();
        assert_eq!(entries(&draft), vec!["~/a.pdf".to_string(), b.clone()]);
        let refused = |input: &str| {
            attach_checked(&draft, input, Some(&home))
                .unwrap_err()
                .to_string()
        };
        assert_eq!(
            refused(&home.join("a.pdf").display().to_string()),
            "~/a.pdf is already attached"
        );
        assert_eq!(refused("~/nope.pdf"), "No such file: ~/nope.pdf");
        assert!(refused("a.pdf").contains("not an absolute path"));
        assert!(refused("~").contains("is a directory"));
        assert_eq!(refused("  "), "Type the path of the file to attach");

        remove_draft_attachment(&draft, 0).unwrap();
        assert_eq!(entries(&draft), vec![b]);
        assert!(fs::read_to_string(&draft)
            .unwrap()
            .ends_with("---\n\nBody\n"));
        assert!(remove_draft_attachment(&draft, 5)
            .unwrap_err()
            .to_string()
            .contains("no number 6"));
    }

    const DRAFT: &str = "---\nid: x\nto: a@example.com\nattachments:\n  - \"/one.pdf\"\n  - \"~/two.pdf\"\n  - \"three.pdf\"\nstatus: draft\n---\n\nBody line\n---\nnot a fence of the frontmatter\n";

    #[test]
    fn removing_an_entry_keeps_the_order_the_other_lines_and_the_body() {
        let (out, count) = remove_attachment_line(DRAFT, 1).unwrap();
        assert_eq!(count, 3);
        assert_eq!(
            out,
            "---\nid: x\nto: a@example.com\nattachments:\n  - \"/one.pdf\"\n  - \"three.pdf\"\nstatus: draft\n---\n\nBody line\n---\nnot a fence of the frontmatter\n"
        );
        // The last one out leaves the bare key a new draft's skeleton has.
        let (one, _) = remove_attachment_line(&out, 0).unwrap();
        let (none, count) = remove_attachment_line(&one, 0).unwrap();
        assert_eq!(count, 1);
        assert!(none.contains("\nattachments:\nstatus: draft\n"));
        assert!(remove_attachment_line(&none, 0)
            .unwrap_err()
            .contains("no number 1"));
    }

    #[test]
    fn removing_keeps_crlf_and_refuses_what_it_cannot_rewrite_line_by_line() {
        let crlf = DRAFT.replace('\n', "\r\n");
        let (out, _) = remove_attachment_line(&crlf, 0).unwrap();
        assert!(out.starts_with("---\r\nid: x\r\n"));
        assert!(!out.contains("/one.pdf"));
        assert!(out.ends_with("Body line\r\n---\r\nnot a fence of the frontmatter\r\n"));
        let inline = "---\nattachments: [\"/a\"]\n---\nb\n";
        assert!(remove_attachment_line(inline, 0)
            .unwrap_err()
            .contains("inline value"));
        let folded = "---\nattachments:\n  - \"/a\n    b\"\n---\nb\n";
        assert!(remove_attachment_line(folded, 0)
            .unwrap_err()
            .contains("spans several lines"));
        assert!(remove_attachment_line("no frontmatter", 0).is_err());
        assert!(remove_attachment_line("---\nid: x\n---\n", 0)
            .unwrap_err()
            .contains("lists no attachments"));
    }

    /// The wizard's inline body goes above the signature, a blank line
    /// between, and an empty one is the skeleton byte for byte.
    #[test]
    fn a_typed_body_sits_above_the_signature_and_an_empty_one_is_the_skeleton() {
        let with = new_draft_with_body("a@x", "d", "i1", "  Hallo\nzusammen \n", Some("Gruss"));
        assert!(with.ends_with(
            "---\n\nHallo\nzusammen\n\n<!-- mp:sig-start -->\nGruss\n<!-- mp:sig-end -->\n"
        ));
        let bare = new_draft_with_body("a@x", "d", "i1", "Hallo", None);
        assert!(bare.ends_with("---\n\nHallo\n"));
        assert_eq!(
            new_draft_with_body("a@x", "d", "i1", " \n", Some("Gruss")),
            new_draft_skeleton_with_id("a@x", "d", "i1", Some("Gruss"))
        );
    }

    /// Text given at creation goes where a person types it in a reply or a
    /// forward: first in the body, a blank line above the signature or the
    /// quote, the frontmatter and the rest byte for byte; blank text changes
    /// nothing.
    #[test]
    fn prepended_text_sits_above_the_signature_and_the_quote() {
        let fm = "---\nto: \"b@x\"\nsubject: \"Re: Hi\"\nstatus: draft\n---\n";
        let signed = format!(
            "{fm}\n\n{SIG_START}\nGruss\n{SIG_END}\n{QUOTE_MARKER}\n\nOn d, a wrote:\n> hi\n"
        );
        assert_eq!(
            prepend_body_text(&signed, "  Hallo\nzusammen \n").unwrap(),
            format!(
                "{fm}\nHallo\nzusammen\n\n{SIG_START}\nGruss\n{SIG_END}\n{QUOTE_MARKER}\n\nOn d, a wrote:\n> hi\n"
            )
        );
        let unsigned = format!("{fm}\n\n{QUOTE_MARKER}\n\nOn d, a wrote:\n> hi\n");
        assert_eq!(
            prepend_body_text(&unsigned, "Hallo").unwrap(),
            format!("{fm}\nHallo\n\n{QUOTE_MARKER}\n\nOn d, a wrote:\n> hi\n")
        );
        // A forward as attachment without a signature has an empty body.
        assert_eq!(
            prepend_body_text(&format!("{fm}\n"), "Hallo").unwrap(),
            format!("{fm}\nHallo\n")
        );
        assert_eq!(prepend_body_text(&signed, " \n").unwrap(), signed);
        assert!(prepend_body_text("no frontmatter", "Hallo").is_err());
    }

    // -----------------------------------------------------------------------
    // Signature sentinels + set_signature_block (#0106)
    // -----------------------------------------------------------------------

    #[test]
    fn wrap_signature_block_wraps_and_rejects_empty() {
        assert_eq!(
            wrap_signature_block("Best,\nAlice").as_deref(),
            Some("<!-- mp:sig-start -->\nBest,\nAlice\n<!-- mp:sig-end -->\n")
        );
        assert_eq!(wrap_signature_block("   \n  ").as_deref(), None);
        assert_eq!(wrap_signature_block("").as_deref(), None);
    }

    #[test]
    fn strip_signature_sentinels_removes_only_the_marker_lines() {
        let body = "Hi\n\n<!-- mp:sig-start -->\nBest,\nAlice\n<!-- mp:sig-end -->\n";
        assert_eq!(strip_signature_sentinels(body), "Hi\n\nBest,\nAlice\n");
        // A body with no sentinels is returned unchanged.
        let plain = "Just a note.\n\nSecond paragraph.";
        assert_eq!(strip_signature_sentinels(plain), plain);
    }

    #[test]
    fn set_signature_block_replaces_an_existing_block() {
        let body = "Hello\n\n<!-- mp:sig-start -->\nOld sig\n<!-- mp:sig-end -->\n";
        let out = set_signature_block(body, Some("New sig line 1\nNew sig line 2"));
        assert_eq!(
            out,
            "Hello\n\n<!-- mp:sig-start -->\nNew sig line 1\nNew sig line 2\n<!-- mp:sig-end -->\n"
        );
        // Round-trips: replacing again keeps a single block.
        assert_eq!(out.matches(SIG_START).count(), 1);
        assert_eq!(out.matches(SIG_END).count(), 1);
    }

    #[test]
    fn set_signature_block_removes_a_block_when_new_is_none() {
        let body = "Hello\n\n<!-- mp:sig-start -->\nOld sig\n<!-- mp:sig-end -->\n\nTrailer";
        let out = set_signature_block(body, None);
        assert_eq!(out, "Hello\n\nTrailer");
        assert!(!out.contains(SIG_START) && !out.contains(SIG_END));
    }

    #[test]
    fn set_signature_block_inserts_before_the_quote_marker_when_no_sentinels() {
        // A reply draft with its signature block hand-deleted: no sentinels,
        // the `<!-- mp:quote -->` boundary.
        let body = "My reply\n\n<!-- mp:quote -->\n\nOn Mon wrote:\n> Quoted";
        let out = set_signature_block(body, Some("Best,\nAlice"));
        assert_eq!(
            out,
            "My reply\n\n<!-- mp:sig-start -->\nBest,\nAlice\n<!-- mp:sig-end -->\n\n<!-- mp:quote -->\n\nOn Mon wrote:\n> Quoted"
        );
    }

    #[test]
    fn set_signature_block_inserts_before_the_legacy_quote_marker() {
        // A draft written before PERSO-114: no sentinels, a `{{SIGNATURE}}`
        // quote marker, which is left as it is.
        let body = "My reply\n\n{{SIGNATURE}}\n\nOn Mon wrote:\n> Quoted";
        let out = set_signature_block(body, Some("Best,\nAlice"));
        assert_eq!(
            out,
            "My reply\n\n<!-- mp:sig-start -->\nBest,\nAlice\n<!-- mp:sig-end -->\n\n{{SIGNATURE}}\n\nOn Mon wrote:\n> Quoted"
        );
    }

    #[test]
    fn is_quote_marker_line_accepts_both_markers_on_their_own_line() {
        assert!(is_quote_marker_line(QUOTE_MARKER));
        assert!(is_quote_marker_line(LEGACY_QUOTE_MARKER));
        assert!(is_quote_marker_line("  <!-- mp:quote -->  "));
        assert!(is_quote_marker_line("{{SIGNATURE}}\r"));
        assert!(!is_quote_marker_line("see {{SIGNATURE}} here"));
        assert!(!is_quote_marker_line(SIG_START));
        assert!(!is_quote_marker_line(""));
    }

    #[test]
    fn find_quote_marker_returns_the_first_marker_line() {
        let body = "Reply\n{{SIGNATURE}}\n\n<!-- mp:quote -->\n> q";
        assert_eq!(find_quote_marker(body), Some(6..19));
        assert_eq!(&body[6..19], LEGACY_QUOTE_MARKER);
        assert_eq!(find_quote_marker("<!-- mp:quote -->"), Some(0..17));
        assert_eq!(find_quote_marker("No boundary here.\n"), None);
    }

    #[test]
    fn reply_area_is_the_body_above_the_first_quote_marker() {
        let body = "Reply\n\n<!-- mp:quote -->\n\nOn d, a wrote:\n> q";
        assert_eq!(reply_area(body), "Reply\n\n");
        assert_eq!(
            format!("{}{}", reply_area(body), quoted_tail(body).unwrap()),
            body
        );
        assert_eq!(reply_area("Reply\n{{SIGNATURE}}\n> q"), "Reply\n");
        assert_eq!(reply_area("No boundary here.\n"), "No boundary here.\n");
        assert_eq!(reply_area("<!-- mp:quote -->\n> q"), "");
    }

    #[test]
    fn normalize_quote_markers_rewrites_marker_lines() {
        let body = "Reply\n  {{SIGNATURE}}\n\n> q";
        assert_eq!(
            normalize_quote_markers(body),
            "Reply\n<!-- mp:quote -->\n\n> q"
        );
        let plain = "No marker here.\n";
        assert_eq!(normalize_quote_markers(plain), plain);
    }

    #[test]
    fn normalize_quote_markers_rewrites_a_mid_line_legacy_marker() {
        // A hand edit put the legacy marker on a line with text: it still has
        // to split the HTML, so it becomes the new marker in place.
        let body = "Thanks!{{SIGNATURE}}\n\n> q";
        assert_eq!(
            normalize_quote_markers(body),
            "Thanks!<!-- mp:quote -->\n\n> q"
        );
    }

    #[test]
    fn strip_quote_markers_removes_a_mid_line_marker() {
        let legacy = "Thanks!{{SIGNATURE}}\n\n> q";
        assert_eq!(strip_quote_markers(legacy), "Thanks!\n\n> q");
        let new = "Thanks!<!-- mp:quote -->\n\n> q";
        assert_eq!(strip_quote_markers(new), "Thanks!\n\n> q");
    }

    #[test]
    fn strip_quote_markers_handles_new_legacy_and_both() {
        let new = "Reply\n\n<!-- mp:quote -->\n\n> q\n";
        assert_eq!(strip_quote_markers(new), "Reply\n\n> q\n");
        let legacy = "Reply\n\n{{SIGNATURE}}\n\n> q\n";
        assert_eq!(strip_quote_markers(legacy), "Reply\n\n> q\n");
        let both = "Reply\n<!-- mp:quote -->\n\nMiddle\n\n{{SIGNATURE}}\n> q";
        assert_eq!(strip_quote_markers(both), "Reply\n\nMiddle\n\n> q");
        let trailing = "Reply\n\n<!-- mp:quote -->\n\n";
        assert_eq!(strip_quote_markers(trailing), "Reply\n");
        let plain = "No marker.\n";
        assert_eq!(strip_quote_markers(plain), plain);
    }

    #[test]
    fn set_signature_block_appends_when_no_sentinels_and_no_marker() {
        let body = "A plain draft body.";
        let out = set_signature_block(body, Some("Best,\nAlice"));
        assert_eq!(
            out,
            "A plain draft body.\n\n<!-- mp:sig-start -->\nBest,\nAlice\n<!-- mp:sig-end -->\n"
        );
    }

    #[test]
    fn set_signature_block_none_without_sentinels_is_a_noop() {
        let body = "A plain draft body.\n";
        assert_eq!(set_signature_block(body, None), body);
    }

    fn make_draft(to: &str, subject: &str, body: &str, status: EmailStatus) -> EmailDraft {
        let to_opt = if to.is_empty() {
            None
        } else {
            Some(to.to_string())
        };
        EmailDraft {
            path: PathBuf::from("test.md"),
            frontmatter: EmailFrontmatter {
                id: None,
                date: None,
                to: to_opt,
                cc: None,
                bcc: None,
                subject: subject.to_string(),
                status,
                from: Some("me@example.com".to_string()),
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
            body_markdown: body.to_string(),
        }
    }

    #[test]
    fn test_rewrite_draft_recipients_preserves_body_and_unknown_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("draft.md");
        let original = concat!(
            "---\n",
            "to: old@example.com\n",
            "cc:\n",
            "bcc:\n",
            "subject: Old subject\n",
            "status: draft\n",
            "from: \"me@example.com\"\n",
            "date: Thu, 10 Jul 2026 08:00:00 +0000\n",
            "reply_to:\n",
            "attachments:\n",
            "custom_field: keep-me\n",
            "---\n",
            "\n",
            "Hello body line 1.\n",
            "Line 2 with --- dashes inside.\n",
        );
        fs::write(&path, original).unwrap();

        let edit = DraftRecipientEdit {
            to: "alice@example.com, bob@example.com".to_string(),
            cc: "carol@example.com".to_string(),
            bcc: String::new(),
            subject: "New subject".to_string(),
        };
        rewrite_draft_recipients(&path, &edit).unwrap();

        let result = fs::read_to_string(&path).unwrap();

        // Recipient/subject fields rewritten.
        assert!(result.contains("to: \"alice@example.com, bob@example.com\""));
        assert!(result.contains("cc: \"carol@example.com\""));
        assert!(
            result.contains("\nbcc:\n"),
            "empty bcc should be a bare key: {result}"
        );
        assert!(result.contains("subject: \"New subject\""));
        assert!(!result.contains("Old subject"));
        assert!(!result.contains("old@example.com"));

        // Unknown / unrelated frontmatter fields preserved verbatim.
        assert!(result.contains("status: draft"));
        assert!(result.contains("from: \"me@example.com\""));
        assert!(result.contains("date: Thu, 10 Jul 2026 08:00:00 +0000"));
        assert!(result.contains("reply_to:"));
        assert!(result.contains("custom_field: keep-me"));

        // Body preserved byte-for-byte (including the interior `---`).
        assert!(
            result.ends_with("\nHello body line 1.\nLine 2 with --- dashes inside.\n"),
            "body not preserved: {result:?}"
        );

        // The rewritten file still parses and reflects the new values.
        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(
            draft.frontmatter.to.as_deref(),
            Some("alice@example.com, bob@example.com")
        );
        assert_eq!(draft.frontmatter.cc.as_deref(), Some("carol@example.com"));
        assert_eq!(draft.frontmatter.bcc, None);
        assert_eq!(draft.frontmatter.subject, "New subject");
    }

    #[test]
    fn test_rewrite_draft_recipients_appends_missing_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("draft.md");
        // No cc/bcc keys present at all.
        let original = "---\nto: old@example.com\nsubject: S\nstatus: draft\n---\n\nBody.\n";
        fs::write(&path, original).unwrap();

        let edit = DraftRecipientEdit {
            to: "new@example.com".to_string(),
            cc: "cc@example.com".to_string(),
            bcc: "bcc@example.com".to_string(),
            subject: "S2".to_string(),
        };
        rewrite_draft_recipients(&path, &edit).unwrap();

        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.to.as_deref(), Some("new@example.com"));
        assert_eq!(draft.frontmatter.cc.as_deref(), Some("cc@example.com"));
        assert_eq!(draft.frontmatter.bcc.as_deref(), Some("bcc@example.com"));
        assert_eq!(draft.frontmatter.subject, "S2");
        assert_eq!(draft.body_markdown, "Body.");
    }

    #[test]
    fn test_rewrite_draft_recipients_folded_subject_roundtrips() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("folded.md");
        // A folded `subject: >` block spanning two indented continuation lines.
        let original = concat!(
            "---\n",
            "to: old@example.com\n",
            "subject: >\n",
            "  This is a long folded\n",
            "  subject line.\n",
            "status: draft\n",
            "custom_field: keep-me\n",
            "---\n",
            "\n",
            "Body stays.\n",
        );
        fs::write(&path, original).unwrap();

        let edit = DraftRecipientEdit {
            to: "new@example.com".to_string(),
            cc: String::new(),
            bcc: String::new(),
            subject: "New subject".to_string(),
        };
        rewrite_draft_recipients(&path, &edit).unwrap();

        let result = fs::read_to_string(&path).unwrap();
        // Orphaned continuation lines of the old folded scalar must be gone.
        assert!(
            !result.contains("This is a long folded"),
            "folded continuation not consumed: {result}"
        );
        assert!(!result.contains("subject line."));
        assert!(result.contains("custom_field: keep-me"));

        // Must still parse and yield the new values with body preserved.
        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.to.as_deref(), Some("new@example.com"));
        assert_eq!(draft.frontmatter.subject, "New subject");
        assert_eq!(draft.body_markdown, "Body stays.");
    }

    #[test]
    fn test_rewrite_draft_recipients_literal_block_roundtrips() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("literal.md");
        // A literal `subject: |` block.
        let original = concat!(
            "---\n",
            "to: old@example.com\n",
            "subject: |\n",
            "  line one\n",
            "  line two\n",
            "status: draft\n",
            "---\n",
            "\n",
            "Body.\n",
        );
        fs::write(&path, original).unwrap();

        let edit = DraftRecipientEdit {
            to: "new@example.com".to_string(),
            cc: String::new(),
            bcc: String::new(),
            subject: "S2".to_string(),
        };
        rewrite_draft_recipients(&path, &edit).unwrap();

        let result = fs::read_to_string(&path).unwrap();
        assert!(
            !result.contains("line one"),
            "literal block not consumed: {result}"
        );
        assert!(!result.contains("line two"));

        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.subject, "S2");
        assert_eq!(draft.body_markdown, "Body.");
    }

    #[test]
    fn test_rewrite_draft_recipients_folded_subject_interior_blank_line() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("folded_blank.md");
        // A folded `subject: >` block with a blank line separating two
        // paragraphs. The blank line is legal YAML and is NOT indented, so a
        // naive "stop at first non-indented line" consumer would orphan the
        // second paragraph and make the frontmatter unparseable.
        let original = concat!(
            "---\n",
            "to: old@example.com\n",
            "subject: >\n",
            "  first paragraph\n",
            "\n",
            "  second paragraph\n",
            "status: draft\n",
            "---\n",
            "\n",
            "Body stays.\n",
        );
        fs::write(&path, original).unwrap();

        let edit = DraftRecipientEdit {
            to: "new@example.com".to_string(),
            cc: String::new(),
            bcc: String::new(),
            subject: "New subject".to_string(),
        };
        rewrite_draft_recipients(&path, &edit).unwrap();

        let result = fs::read_to_string(&path).unwrap();
        // Neither paragraph of the old folded scalar may survive.
        assert!(
            !result.contains("first paragraph"),
            "first paragraph not consumed: {result}"
        );
        assert!(
            !result.contains("second paragraph"),
            "orphaned second paragraph after interior blank line: {result}"
        );
        assert!(result.contains("status: draft"));

        // Must still parse cleanly with body preserved.
        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.to.as_deref(), Some("new@example.com"));
        assert_eq!(draft.frontmatter.subject, "New subject");
        assert_eq!(draft.body_markdown, "Body stays.");
    }

    #[test]
    fn test_rewrite_draft_recipients_literal_to_interior_blank_line() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("literal_blank.md");
        // A literal `to: |` block with an interior blank line between entries.
        let original = concat!(
            "---\n",
            "to: |\n",
            "  first@example.com\n",
            "\n",
            "  second@example.com\n",
            "subject: Old\n",
            "status: draft\n",
            "---\n",
            "\n",
            "Body.\n",
        );
        fs::write(&path, original).unwrap();

        let edit = DraftRecipientEdit {
            to: "new@example.com".to_string(),
            cc: String::new(),
            bcc: String::new(),
            subject: "New".to_string(),
        };
        rewrite_draft_recipients(&path, &edit).unwrap();

        let result = fs::read_to_string(&path).unwrap();
        assert!(
            !result.contains("first@example.com"),
            "first literal line not consumed: {result}"
        );
        assert!(
            !result.contains("second@example.com"),
            "orphaned literal line after interior blank line: {result}"
        );

        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.to.as_deref(), Some("new@example.com"));
        assert_eq!(draft.frontmatter.subject, "New");
        assert_eq!(draft.body_markdown, "Body.");
    }

    #[test]
    fn test_rewrite_draft_recipients_block_scalar_trailing_blank_before_next_key() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("trailing_blank.md");
        // A managed block scalar followed by a blank line and then a NEXT
        // top-level key. The trailing blank belongs to the document, not the
        // scalar, and the next key must survive verbatim.
        let original = concat!(
            "---\n",
            "subject: >\n",
            "  folded line one\n",
            "  folded line two\n",
            "\n",
            "custom_field: keep-me\n",
            "status: draft\n",
            "---\n",
            "\n",
            "Body.\n",
        );
        fs::write(&path, original).unwrap();

        let edit = DraftRecipientEdit {
            to: "new@example.com".to_string(),
            cc: String::new(),
            bcc: String::new(),
            subject: "New".to_string(),
        };
        rewrite_draft_recipients(&path, &edit).unwrap();

        let result = fs::read_to_string(&path).unwrap();
        assert!(
            !result.contains("folded line one"),
            "scalar not consumed: {result}"
        );
        assert!(!result.contains("folded line two"));
        // The next top-level key survives verbatim.
        assert!(
            result.contains("custom_field: keep-me"),
            "next top-level key was swallowed: {result}"
        );

        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.subject, "New");
        assert_eq!(draft.body_markdown, "Body.");
    }

    #[test]
    fn test_rewrite_draft_recipients_nested_key_not_matched() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nested.md");
        // A nested `to:` under `meta:` must NOT be treated as the top-level
        // recipient key, and must not produce duplicate top-level keys.
        let original = concat!(
            "---\n",
            "to: old@example.com\n",
            "subject: Old\n",
            "meta:\n",
            "  to: nested@example.com\n",
            "status: draft\n",
            "---\n",
            "\n",
            "Body.\n",
        );
        fs::write(&path, original).unwrap();

        let edit = DraftRecipientEdit {
            to: "new@example.com".to_string(),
            cc: String::new(),
            bcc: String::new(),
            subject: "New".to_string(),
        };
        rewrite_draft_recipients(&path, &edit).unwrap();

        let result = fs::read_to_string(&path).unwrap();
        // The nested key is preserved verbatim under `meta:`.
        assert!(
            result.contains("meta:\n  to: nested@example.com"),
            "nested key mangled: {result}"
        );
        // Exactly one top-level `to:` line (the rewritten one).
        let top_level_to = result
            .lines()
            .filter(|l| l.starts_with("to: ") || *l == "to:")
            .count();
        assert_eq!(top_level_to, 1, "duplicate top-level to keys: {result}");

        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.to.as_deref(), Some("new@example.com"));
        assert_eq!(draft.frontmatter.subject, "New");
    }

    #[test]
    fn test_rewrite_draft_recipients_preserves_crlf() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("crlf.md");
        let original = concat!(
            "---\r\n",
            "to: old@example.com\r\n",
            "subject: Old\r\n",
            "status: draft\r\n",
            "---\r\n",
            "\r\n",
            "Body with CRLF.\r\n",
        );
        fs::write(&path, original).unwrap();

        let edit = DraftRecipientEdit {
            to: "new@example.com".to_string(),
            cc: String::new(),
            bcc: String::new(),
            subject: "New".to_string(),
        };
        rewrite_draft_recipients(&path, &edit).unwrap();

        let result = fs::read_to_string(&path).unwrap();
        // Frontmatter lines must use CRLF, not bare LF (no mixed endings).
        assert!(
            result.contains("to: \"new@example.com\"\r\n"),
            "frontmatter not CRLF: {result:?}"
        );
        assert!(
            !result
                .lines()
                .any(|l| l.starts_with("to:") && !result.contains(&format!("{l}\r"))),
            "mixed endings: {result:?}"
        );
        // No lone LF that isn't part of a CRLF pair.
        assert!(
            !result.replace("\r\n", "").contains('\n'),
            "stray LF found: {result:?}"
        );

        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.to.as_deref(), Some("new@example.com"));
        assert_eq!(draft.frontmatter.subject, "New");
    }

    #[test]
    fn test_rewrite_draft_recipients_duplicate_key_does_not_multiply() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("dup.md");
        // Two top-level `to:` lines (malformed input). Both are managed keys
        // and get replaced; the result must not multiply the count.
        let original = concat!(
            "---\n",
            "to: a@example.com\n",
            "to: b@example.com\n",
            "subject: Old\n",
            "status: draft\n",
            "---\n",
            "\n",
            "Body.\n",
        );
        fs::write(&path, original).unwrap();

        let edit = DraftRecipientEdit {
            to: "new@example.com".to_string(),
            cc: String::new(),
            bcc: String::new(),
            subject: "New".to_string(),
        };
        rewrite_draft_recipients(&path, &edit).unwrap();

        let result = fs::read_to_string(&path).unwrap();
        let to_count = result
            .lines()
            .filter(|l| l.starts_with("to: ") || *l == "to:")
            .count();
        // Both duplicate keys are replaced in place; the count is unchanged
        // (2), never multiplied. (Duplicate top-level keys are malformed YAML
        // to begin with, so this only guards against the rewriter making the
        // situation worse by appending extra copies.)
        assert_eq!(to_count, 2, "to keys multiplied: {result}");
        // Both were rewritten to the new value.
        assert!(!result.contains("a@example.com"), "stale value: {result}");
        assert!(!result.contains("b@example.com"), "stale value: {result}");
        assert_eq!(
            result.matches("to: \"new@example.com\"").count(),
            2,
            "both duplicates should hold the new value: {result}"
        );
    }

    #[test]
    fn test_rewrite_draft_recipients_errors_on_missing_frontmatter() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nofm.md");
        let original = "Just a body, no frontmatter fence.\n";
        fs::write(&path, original).unwrap();

        let edit = DraftRecipientEdit {
            to: "x@example.com".to_string(),
            cc: String::new(),
            bcc: String::new(),
            subject: "S".to_string(),
        };
        let result = rewrite_draft_recipients(&path, &edit);
        assert!(result.is_err());
        // File must be left untouched on error (no data loss).
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn test_rewrite_draft_recipients_errors_on_unclosed_frontmatter() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("unclosed.md");
        let original = "---\nto: a@x.com\nsubject: S\nno closing fence here\n";
        fs::write(&path, original).unwrap();

        let edit = DraftRecipientEdit {
            to: "x@example.com".to_string(),
            cc: String::new(),
            bcc: String::new(),
            subject: "S".to_string(),
        };
        let result = rewrite_draft_recipients(&path, &edit);
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }

    // -- append_draft_attachment (#0098) ---------------------------------

    /// A hand-written flow-style value (`attachments: []`) is refused without
    /// a write: a block item inserted after it would produce YAML the parser
    /// rejects, and drafts are hand- and agent-edited files, so the shape is
    /// reachable.
    #[test]
    fn test_append_attachment_refuses_a_flow_style_value() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("draft.md");
        let original =
            "---\nto: a@x.com\nsubject: S\nstatus: draft\nattachments: []\n---\n\nBody.\n";
        fs::write(&path, original).unwrap();

        let err = append_draft_attachment(&path, "/tmp/a.pdf").unwrap_err();
        assert!(format!("{err:#}").contains("inline value"), "{err:#}");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            original,
            "no write on refusal"
        );
    }

    /// A bare `attachments:` key (the new-draft skeleton) gains the first item
    /// under it, and the draft then parses with the attachment listed. The
    /// body and every other field survive.
    #[test]
    fn test_append_attachment_to_a_bare_key() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("draft.md");
        let original = "---\nto: a@x.com\nsubject: S\nstatus: draft\nattachments:\n---\n\nBody.\n";
        fs::write(&path, original).unwrap();

        append_draft_attachment(&path, "~/Documents/report.pdf").unwrap();

        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(
            draft.frontmatter.attachments.as_deref(),
            Some(["~/Documents/report.pdf".to_string()].as_slice())
        );
        assert_eq!(draft.body_markdown, "Body.");
        assert_eq!(draft.frontmatter.subject, "S");
    }

    /// A second attach appends after the existing item rather than replacing
    /// it, so both paths reach the send path; the `~` in each is stored
    /// verbatim for `send` to expand later.
    #[test]
    fn test_append_attachment_after_existing_items() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("draft.md");
        let original = concat!(
            "---\n",
            "to: a@x.com\n",
            "subject: S\n",
            "attachments:\n",
            "  - \"/tmp/one.pdf\"\n",
            "status: draft\n",
            "---\n\nBody.\n",
        );
        fs::write(&path, original).unwrap();

        append_draft_attachment(&path, "/tmp/two.pdf").unwrap();

        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(
            draft.frontmatter.attachments.as_deref(),
            Some(["/tmp/one.pdf".to_string(), "/tmp/two.pdf".to_string()].as_slice())
        );
        // The `status:` key that followed the list is untouched.
        assert_eq!(draft.frontmatter.status, EmailStatus::Draft);
        assert_eq!(draft.body_markdown, "Body.");
    }

    /// A draft with no `attachments:` key at all gains the key and the item
    /// just before the closing fence.
    #[test]
    fn test_append_attachment_adds_the_key_when_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("draft.md");
        let original = "---\nto: a@x.com\nsubject: S\nstatus: draft\n---\n\nBody.\n";
        fs::write(&path, original).unwrap();

        append_draft_attachment(&path, "/tmp/one.pdf").unwrap();

        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(
            draft.frontmatter.attachments.as_deref(),
            Some(["/tmp/one.pdf".to_string()].as_slice())
        );
        assert_eq!(draft.frontmatter.to.as_deref(), Some("a@x.com"));
        assert_eq!(draft.body_markdown, "Body.");
    }

    /// A path with a double-quote is escaped, so the YAML stays parseable and
    /// the entry round-trips byte-for-byte.
    #[test]
    fn test_append_attachment_escapes_quotes() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("draft.md");
        let original = "---\nto: a@x.com\nsubject: S\nstatus: draft\nattachments:\n---\n\nBody.\n";
        fs::write(&path, original).unwrap();

        append_draft_attachment(&path, "/tmp/wei\"rd.pdf").unwrap();

        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(
            draft.frontmatter.attachments.as_deref(),
            Some(["/tmp/wei\"rd.pdf".to_string()].as_slice())
        );
    }

    /// Malformed frontmatter is rejected without a write (the file is only
    /// written on the success path), the same guard the recipient rewrite has.
    #[test]
    fn test_append_attachment_errors_on_missing_frontmatter() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("nofm.md");
        let original = "no frontmatter here\n";
        fs::write(&path, original).unwrap();

        let result = append_draft_attachment(&path, "/tmp/one.pdf");
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn test_validate_draft_valid() {
        let draft = make_draft(
            "alice@example.com",
            "Hello",
            "Body text",
            EmailStatus::Draft,
        );
        let result = validate_draft(&draft);
        assert!(result.is_ok());
        assert!(result.unwrap().is_empty());
    }

    #[test]
    fn test_validate_draft_missing_to() {
        let draft = make_draft("", "Hello", "Body text", EmailStatus::Draft);
        let result = validate_draft(&draft);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("No recipients"));
    }

    #[test]
    fn test_validate_draft_bcc_only() {
        let mut draft = make_draft("", "Hello", "Body text", EmailStatus::Draft);
        draft.frontmatter.bcc = Some("secret@example.com".to_string());
        let result = validate_draft(&draft);
        assert!(result.is_ok());
    }

    #[test]
    fn test_validate_draft_missing_subject() {
        let draft = make_draft("alice@example.com", "", "Body text", EmailStatus::Draft);
        let result = validate_draft(&draft);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("subject"));
    }

    #[test]
    fn test_validate_draft_empty_body_warning() {
        let draft = make_draft("alice@example.com", "Hello", "", EmailStatus::Draft);
        let result = validate_draft(&draft);
        assert!(result.is_ok());
        let warnings = result.unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("empty"));
    }

    #[test]
    fn test_validate_draft_invalid_email() {
        let draft = make_draft("not-an-email", "Hello", "Body", EmailStatus::Draft);
        let result = validate_draft(&draft);
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Invalid email"));
    }

    /// An address with white space outside ASCII in it (a no-break space
    /// pasted from a web page) is one lettre refuses since 0.11.24, so the
    /// draft is refused at approval naming the field and the address, never
    /// approved and its recipient dropped at send time (PERSO-338); a quoted
    /// local part is an address lettre takes as written.
    #[test]
    fn test_validate_draft_refuses_non_ascii_white_space_and_takes_a_quoted_local_part() {
        let draft = make_draft(
            "alice@example.com, bob\u{a0}smith@example.com",
            "Hello",
            "Body",
            EmailStatus::Draft,
        );
        assert_eq!(
            validate_draft(&draft).unwrap_err().to_string(),
            "Invalid email address in 'to': bob\u{a0}smith@example.com"
        );
        let draft = make_draft(
            r#""john doe"@example.com, Ada <"d "@example.org>"#,
            "Hello",
            "Body",
            EmailStatus::Draft,
        );
        assert!(validate_draft(&draft).is_ok());
    }

    #[test]
    fn test_validate_draft_multiple_recipients_one_invalid() {
        let draft = make_draft(
            "alice@example.com, badaddr",
            "Hello",
            "Body",
            EmailStatus::Draft,
        );
        let result = validate_draft(&draft);
        assert!(result.is_err());
    }

    /// A draft the index still lists but whose file is already gone retires
    /// cleanly rather than erroring (#0073), like the sent-draft retirement.
    #[test]
    fn retiring_an_already_gone_draft_is_not_an_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let missing = tmp.path().join("gone.md");
        assert_eq!(retire_draft_files(&missing).unwrap(), None);
    }

    /// Retiring moves the draft and its HTML companion into `.retired/` and
    /// deletes nothing; a second draft of the same name does not overwrite
    /// the first's tombstone (#0143).
    #[test]
    fn retiring_moves_the_draft_and_its_companion_into_retired() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("reply.md");
        fs::write(&path, "first").unwrap();
        fs::write(path.with_extension("html"), "<p>q</p>").unwrap();
        let first = retire_draft_files(&path).unwrap().unwrap();
        assert!(!path.exists() && !path.with_extension("html").exists());
        assert_eq!(first, tmp.path().join(RETIRED_DIR).join("reply.md"));
        assert_eq!(fs::read_to_string(&first).unwrap(), "first");
        assert!(first.with_extension("html").exists());

        fs::write(&path, "second").unwrap();
        let second = retire_draft_files(&path).unwrap().unwrap();
        assert_ne!(second, first);
        assert_eq!(fs::read_to_string(&first).unwrap(), "first");
        assert_eq!(fs::read_to_string(&second).unwrap(), "second");
    }

    #[test]
    fn test_resolve_drafts_dir_explicit_path() {
        let result = resolve_drafts_dir(Path::new("/explicit/path"), &None);
        assert_eq!(result, PathBuf::from("/explicit/path"));
    }

    #[test]
    fn test_resolve_drafts_dir_config_fallback() {
        // When cli_dir is ".", use config dir if it exists
        // We can't easily test a real dir here, so test the default fallback
        let result = resolve_drafts_dir(Path::new("."), &Some(PathBuf::from("/nonexistent")));
        // /nonexistent doesn't exist as a dir, so should fall back to "."
        assert_eq!(result, PathBuf::from("."));
    }

    #[test]
    fn test_resolve_drafts_dir_default_fallback() {
        let result = resolve_drafts_dir(Path::new("."), &None);
        assert_eq!(result, PathBuf::from("."));
    }

    // -----------------------------------------------------------------------
    // Status transitions are line surgery, not a frontmatter round-trip
    //
    // These used to parse into `EmailFrontmatter` and re-serialize, which
    // silently dropped every key that struct does not model. Losing `date:`
    // made the TUI fall back to the filename (unparseable for
    // `draft-%Y%m%d-%H%M%S.md`), so `date_sort` went empty and the approved
    // row teleported to the bottom of the list.
    // -----------------------------------------------------------------------

    /// A draft carrying `date:` plus a field no struct models.
    fn draft_with_unknown_fields(dir: &Path, status: &str) -> PathBuf {
        let path = dir.join("draft-20260701-120000-hello.md");
        fs::write(
            &path,
            format!(
                concat!(
                    "---\n",
                    "to: alice@example.com\n",
                    "subject: Hello\n",
                    "status: {}\n",
                    "from: me@example.com\n",
                    "date: 2026-07-01T12:00:00+02:00\n",
                    "x-ticket: PROJ-42\n",
                    "tags:\n",
                    "  - urgent\n",
                    "  - billing\n",
                    "---\n",
                    "\n",
                    "Body stays put.\n",
                ),
                status,
            ),
        )
        .unwrap();
        path
    }

    #[test]
    fn mark_as_approved_only_rewrites_the_status_line() {
        let tmp = tempfile::tempdir().unwrap();
        let path = draft_with_unknown_fields(tmp.path(), "draft");
        let before = fs::read_to_string(&path).unwrap();

        mark_as_approved(&path).unwrap();

        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(after, before.replace("status: draft", "status: approved"));
    }

    #[test]
    fn mark_as_draft_only_rewrites_the_status_line() {
        let tmp = tempfile::tempdir().unwrap();
        let path = draft_with_unknown_fields(tmp.path(), "approved");
        let before = fs::read_to_string(&path).unwrap();

        mark_as_draft(&path).unwrap();

        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(after, before.replace("status: approved", "status: draft"));
    }

    /// The approve/demote round trip must be a byte-level identity, and in
    /// particular must not add the `cc: null` / `bcc: null` noise a serde
    /// round-trip produced.
    #[test]
    fn approve_then_demote_round_trips_byte_for_byte() {
        let tmp = tempfile::tempdir().unwrap();
        let path = draft_with_unknown_fields(tmp.path(), "draft");
        let before = fs::read_to_string(&path).unwrap();

        mark_as_approved(&path).unwrap();
        mark_as_draft(&path).unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    /// Existing validation stays: only the write path changed.
    #[test]
    fn mark_as_draft_still_refuses_a_sent_email() {
        let tmp = tempfile::tempdir().unwrap();
        let path = draft_with_unknown_fields(tmp.path(), "sent");
        let before = fs::read_to_string(&path).unwrap();

        assert!(mark_as_draft(&path).is_err());
        assert!(mark_as_approved(&path).is_err());
        // The rejected file is left untouched.
        assert_eq!(fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn mark_draft_sent_preserves_date_and_unknown_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let path = draft_with_unknown_fields(tmp.path(), "approved");
        let draft = parse_email_draft(&path).unwrap();

        mark_draft_sent(&draft, Some("<abc@example.com>")).unwrap();

        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains("status: sent\n"), "{after}");
        assert!(
            after.contains("date: 2026-07-01T12:00:00+02:00\n"),
            "{after}"
        );
        assert!(after.contains("x-ticket: PROJ-42\n"), "{after}");
        assert!(after.contains("  - urgent\n"), "{after}");
        assert!(
            after.contains("message_id: \"<abc@example.com>\"\n"),
            "{after}"
        );
        assert!(after.contains("sent_at: 20"), "{after}");
        assert!(after.contains("sent_via: \"mailypoppins v"), "{after}");
        assert!(after.contains("Body stays put.\n"), "{after}");
        // The re-parsed file still round-trips through the struct.
        let reparsed = parse_email_draft(&path).unwrap();
        assert_eq!(reparsed.frontmatter.status, EmailStatus::Sent);
        assert_eq!(
            reparsed.frontmatter.message_id.as_deref(),
            Some("<abc@example.com>")
        );
    }

    /// `mp event respond` builds a synthetic draft that was never written to disk.
    /// There is nothing to mark and nothing to write: the sent copy is the
    /// outbox's, not a file this function invents (#0037).
    #[test]
    fn mark_draft_sent_is_a_no_op_for_a_draft_with_no_file() {
        let tmp = tempfile::tempdir().unwrap();
        let mut draft = make_draft("a@example.com", "Invite", "Body", EmailStatus::Approved);
        draft.path = tmp.path().join("20260701-120000-invite.md");

        mark_draft_sent(&draft, None).unwrap();

        assert!(
            !draft.path.exists(),
            "a draft with no file must not be materialised by marking it sent"
        );
    }

    /// `write_atomic` renames a fresh temp file over the destination, which
    /// replaces the inode: without an explicit copy, a draft the user had
    /// restricted to 0600 came back with the umask default after every
    /// status change.
    #[cfg(unix)]
    #[test]
    fn write_atomic_preserves_the_targets_permission_bits() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("private.md");

        fs::write(&path, b"first").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        write_atomic(&path, b"second").unwrap();

        assert_eq!(fs::read(&path).unwrap(), b"second");
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "write_atomic reset the permission bits");
    }

    /// The same guarantee through a real caller: approving a 0600 draft must
    /// not widen it to 0644.
    #[cfg(unix)]
    #[test]
    fn mark_as_approved_preserves_a_0600_drafts_mode() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = draft_with_unknown_fields(tmp.path(), "draft");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        mark_as_approved(&path).unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "approving a draft widened its permissions");
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("status: approved\n"));
    }

    /// A file that did not exist keeps default umask behaviour: no mode is
    /// forced, so the result matches an ordinary `fs::write`.
    #[cfg(unix)]
    #[test]
    fn write_atomic_leaves_a_new_file_to_the_umask() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let reference = tmp.path().join("reference.md");
        fs::write(&reference, b"x").unwrap();
        let expected = fs::metadata(&reference).unwrap().permissions().mode() & 0o777;

        let path = tmp.path().join("fresh.md");
        write_atomic(&path, b"x").unwrap();

        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, expected);
    }

    /// Two threads of one process writing the same draft, as the reply
    /// creation and the mirror push of the daemon can, each finish their
    /// write: neither removes the other's temp file before its rename, and
    /// the file ends holding one writer's whole payload.
    #[test]
    fn concurrent_write_atomic_calls_on_one_draft_all_succeed() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("shared.md");
        let payloads: Vec<Vec<u8>> = (0..4u8).map(|w| vec![b'a' + w; 16 * 1024]).collect();
        std::thread::scope(|scope| {
            for payload in &payloads {
                let path = &path;
                scope.spawn(move || {
                    for round in 0..100 {
                        if let Err(e) = write_atomic(path, payload) {
                            panic!("write {round} failed: {e:#}");
                        }
                    }
                });
            }
        });
        let ended = fs::read(&path).unwrap();
        assert!(
            payloads.contains(&ended),
            "the draft holds no single writer's payload ({} bytes)",
            ended.len()
        );
        let left: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|name| name != "shared.md")
            .collect();
        assert!(left.is_empty(), "temp files left behind: {left:?}");
    }

    // -----------------------------------------------------------------------
    // Reply / forward frontmatter escaping and Reply-To routing
    // -----------------------------------------------------------------------

    fn escaping_source() -> SourceMessage {
        SourceMessage {
            from: r#""Bob \"B\" Smith" <bob@example.com>"#.into(),
            to: r#""Me" <me@example.com>, carol@example.com"#.into(),
            subject: r"Files in C:\Users\x".into(),
            body: "Original body".into(),
            attachments: vec![PathBuf::from(r"/tmp/odd\dir/a.pdf")],
            ..Default::default()
        }
    }

    #[test]
    fn reply_draft_with_backslash_subject_and_quoted_from_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let default_from = r#""Me \ Myself" <me@example.com>"#;
        let path = create_reply_draft_from(
            &escaping_source(),
            true,
            default_from,
            Some(tmp.path()),
            None,
        )
        .unwrap();
        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.subject, r"Re: Files in C:\Users\x");
        assert_eq!(draft.frontmatter.from.as_deref(), Some(default_from));
        assert_eq!(draft.frontmatter.to.as_deref(), Some("bob@example.com"));
        assert_eq!(draft.frontmatter.cc.as_deref(), Some("carol@example.com"));
    }

    #[test]
    fn forward_draft_with_backslash_subject_and_quoted_from_round_trips() {
        let tmp = tempfile::tempdir().unwrap();
        let default_from = r#""Me \ Myself" <me@example.com>"#;
        let path =
            create_forward_draft_from(&escaping_source(), default_from, Some(tmp.path()), None)
                .unwrap();
        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.subject, r"FW: Files in C:\Users\x");
        assert_eq!(draft.frontmatter.from.as_deref(), Some(default_from));
        assert_eq!(
            draft.frontmatter.attachments,
            Some(vec![r"/tmp/odd\dir/a.pdf".to_string()])
        );
    }

    /// PERSO-291: a reply and a forward quote the body as a reader sees it,
    /// without the blank lines above the text and with a run of them inside
    /// collapsed to one.
    #[test]
    fn a_reply_and_a_forward_quote_the_body_without_its_blank_line_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let source = SourceMessage {
            from: "Sender <sender@example.com>".into(),
            subject: "LOC Day".into(),
            body: format!(
                "{} \r\nDear Sir,\r\n\r\n\r\n\r\n\r\nthanks.\r\n\r\n",
                "\r\n".repeat(314)
            ),
            ..Default::default()
        };
        let reply =
            create_reply_draft_from(&source, false, "me@example.com", Some(tmp.path()), None)
                .unwrap();
        let reply = fs::read_to_string(reply).unwrap().replace("\r\n", "\n");
        assert!(
            reply.contains("wrote:\n> Dear Sir,\n> \n> thanks.\n"),
            "{reply}"
        );

        let forward =
            create_forward_draft_from(&source, "me@example.com", Some(tmp.path()), None).unwrap();
        let forward = fs::read_to_string(forward).unwrap().replace("\r\n", "\n");
        assert!(forward.contains("\n\nDear Sir,\n\nthanks.\n"), "{forward}");
        assert!(!forward.contains("Dear Sir,\n\n\n"), "{forward}");
    }

    #[test]
    fn reply_goes_to_reply_to_over_from() {
        let tmp = tempfile::tempdir().unwrap();
        let source = SourceMessage {
            from: "Robot <noreply@x.com>".into(),
            reply_to: Some("Team <team@x.com>".into()),
            to: "me@example.com, dave@x.com".into(),
            subject: "Status".into(),
            ..Default::default()
        };
        let path =
            create_reply_draft_from(&source, false, "me@example.com", Some(tmp.path()), None)
                .unwrap();
        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.to.as_deref(), Some("team@x.com"));
        assert_eq!(draft.frontmatter.cc, None);

        // Reply-all: Reply-To leads, the original From joins cc, self is dropped.
        let path = create_reply_draft_from(&source, true, "me@example.com", Some(tmp.path()), None)
            .unwrap();
        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.to.as_deref(), Some("team@x.com"));
        assert_eq!(
            draft.frontmatter.cc.as_deref(),
            Some("noreply@x.com, dave@x.com")
        );

        // A Reply-To equal to From is not repeated into cc.
        let same = SourceMessage {
            reply_to: Some("NOREPLY@x.com".into()),
            ..source
        };
        let path =
            create_reply_draft_from(&same, true, "me@example.com", Some(tmp.path()), None).unwrap();
        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.to.as_deref(), Some("NOREPLY@x.com"));
        assert_eq!(draft.frontmatter.cc.as_deref(), Some("dave@x.com"));
    }

    #[test]
    fn reply_to_with_several_mailboxes_keeps_them_all() {
        let tmp = tempfile::tempdir().unwrap();
        for reply_to in [r#""A, Team" <a@x.com>, "B" <b@x.com>"#, "a@x.com, b@x.com"] {
            let source = SourceMessage {
                from: "Robot <noreply@x.com>".into(),
                reply_to: Some(reply_to.into()),
                to: "me@example.com, A@x.com".into(),
                cc: Some("b@x.com, carol@x.com".into()),
                subject: "Status".into(),
                ..Default::default()
            };
            let path =
                create_reply_draft_from(&source, false, "me@example.com", Some(tmp.path()), None)
                    .unwrap();
            let draft = parse_email_draft(&path).unwrap();
            assert_eq!(
                draft.frontmatter.to.as_deref(),
                Some("a@x.com, b@x.com"),
                "{reply_to}"
            );
            assert_eq!(draft.frontmatter.cc, None);

            // Reply-all: no Reply-To mailbox is repeated into cc.
            let path =
                create_reply_draft_from(&source, true, "me@example.com", Some(tmp.path()), None)
                    .unwrap();
            let draft = parse_email_draft(&path).unwrap();
            assert_eq!(
                draft.frontmatter.to.as_deref(),
                Some("a@x.com, b@x.com"),
                "{reply_to}"
            );
            assert_eq!(
                draft.frontmatter.cc.as_deref(),
                Some("noreply@x.com, carol@x.com"),
                "{reply_to}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Reply to a message this account sent (PERSO-99)
    // -----------------------------------------------------------------------

    /// A Sent copy: `From:` is this account, written as a full mailbox and in
    /// another case than `default_from`, with a Reply-To that must not win.
    fn own_source(to: &str, cc: Option<&str>) -> SourceMessage {
        SourceMessage {
            from: "Me Myself <ME@example.com>".into(),
            reply_to: Some("list@x.com".into()),
            to: to.into(),
            cc: cc.map(Into::into),
            subject: "Plan".into(),
            ..Default::default()
        }
    }

    fn reply_recipients(source: &SourceMessage, all: bool) -> (Option<String>, Option<String>) {
        let tmp = tempfile::tempdir().unwrap();
        let default_from = r#""Me" <me@example.com>"#;
        let path =
            create_reply_draft_from(source, all, default_from, Some(tmp.path()), None).unwrap();
        let draft = parse_email_draft(&path).unwrap();
        (draft.frontmatter.to, draft.frontmatter.cc)
    }

    /// A reply and a reply-all name every mailbox as ingest stores it
    /// (PERSO-261): a quoted local part stays whole, a comment the store
    /// wrote back holding a `"` cuts no recipient out, a `"` never closed
    /// keeps the quoted names before it whole, and a From naming several
    /// mailboxes is answered at the first holding a `<...>`.
    #[test]
    fn reply_all_keeps_a_quoted_local_part_and_each_recipient_beside_a_comment() {
        let raw = concat!(
            "From: \"john.doe\"@example.com\r\n",
            "To: x@blocked.example (=?utf-8?q?=22?=), alice@ok.example, me@example.com\r\n",
            "Cc: \"jane.roe\"@example.com, c@y.com\r\n",
            "Subject: s\r\n\r\nbody\r\n"
        );
        let email = crate::parse::parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap();
        assert_eq!(
            email.to,
            r#"x@blocked.example ("), alice@ok.example, me@example.com"#
        );
        let source = SourceMessage {
            from: email.from,
            to: email.to,
            cc: email.cc,
            subject: "s".into(),
            ..Default::default()
        };
        let (to, cc) = reply_recipients(&source, false);
        assert_eq!(to.as_deref(), Some(r#""john.doe"@example.com"#));
        assert_eq!(cc, None);
        let (to, cc) = reply_recipients(&source, true);
        assert_eq!(to.as_deref(), Some(r#""john.doe"@example.com"#));
        assert_eq!(
            cc.as_deref(),
            Some(r#"x@blocked.example, alice@ok.example, "jane.roe"@example.com, c@y.com"#)
        );

        let source = SourceMessage {
            from: "A <a@x.com>, B <b@y.com>".into(),
            to: "me@example.com".into(),
            subject: "s".into(),
            ..Default::default()
        };
        let (to, cc) = reply_recipients(&source, true);
        assert_eq!(to.as_deref(), Some("a@x.com"));
        assert_eq!(cc, None);

        // An older row holding an encoded-word name decoded to an address
        // and a comma: the reply goes to the bracketed mailbox, as on main.
        for from in [
            "x@blocked.example, <alice@ok.example>",
            "x@blocked.example, Alice <alice@ok.example>",
        ] {
            let source = SourceMessage {
                from: from.into(),
                to: "me@example.com".into(),
                subject: "s".into(),
                ..Default::default()
            };
            let (to, _) = reply_recipients(&source, true);
            assert_eq!(to.as_deref(), Some("alice@ok.example"), "{from}");
        }

        // Only the `"` never closed is a literal: the quoted name before it
        // still holds its comma, and no fragment of it is a Cc.
        let source = SourceMessage {
            from: "a@x.com".into(),
            to: r#""Doe, Jane" <jane@x.example>, Bo"b <b@x.example>, c@y.example"#.into(),
            subject: "s".into(),
            ..Default::default()
        };
        let (_, cc) = reply_recipients(&source, true);
        assert_eq!(
            cc.as_deref(),
            Some("jane@x.example, b@x.example, c@y.example")
        );

        // A From naming no address is no Cc beside a Reply-To.
        let source = SourceMessage {
            from: "(unknown)".into(),
            reply_to: Some("r@x.com".into()),
            to: "me@example.com, Team".into(),
            subject: "s".into(),
            ..Default::default()
        };
        let (to, cc) = reply_recipients(&source, true);
        assert_eq!(to.as_deref(), Some("r@x.com"));
        assert_eq!(cc, None);
    }

    #[test]
    fn reply_to_own_message_goes_to_its_recipients() {
        let source = own_source(r#""Bob" <bob@x.com>, carol@x.com"#, None);
        let (to, cc) = reply_recipients(&source, false);
        assert_eq!(to.as_deref(), Some("bob@x.com, carol@x.com"));
        assert_eq!(cc, None);

        let (to, cc) = reply_recipients(&source, true);
        assert_eq!(to.as_deref(), Some("bob@x.com, carol@x.com"));
        assert_eq!(cc, None);
    }

    #[test]
    fn reply_to_own_message_with_cc_keeps_cc_only_for_reply_all() {
        let source = own_source(
            "bob@x.com, me@example.com",
            Some("dave@x.com, Me <me@example.com>, BOB@x.com, erin@x.com"),
        );
        // A plain reply: the original To, minus this account, and no cc.
        let (to, cc) = reply_recipients(&source, false);
        assert_eq!(to.as_deref(), Some("bob@x.com"));
        assert_eq!(cc, None);

        // Reply-all: the original To and Cc, minus this account, and nobody
        // in both.
        let (to, cc) = reply_recipients(&source, true);
        assert_eq!(to.as_deref(), Some("bob@x.com"));
        assert_eq!(cc.as_deref(), Some("dave@x.com, erin@x.com"));
    }

    #[test]
    fn reply_to_own_message_addressed_only_to_self_keeps_the_original_to() {
        let source = own_source("Me <me@example.com>", Some("dave@x.com, me@example.com"));
        let (to, cc) = reply_recipients(&source, false);
        assert_eq!(to.as_deref(), Some("me@example.com"));
        assert_eq!(cc, None);

        let (to, cc) = reply_recipients(&source, true);
        assert_eq!(to.as_deref(), Some("me@example.com"));
        assert_eq!(cc.as_deref(), Some("dave@x.com"));
    }

    #[test]
    fn reply_to_own_message_with_no_to_falls_back_to_the_sender_path() {
        // A Bcc-only send has no To to reuse; the parser stores `(unknown)`
        // for the missing header, and the draft keeps the old behaviour
        // rather than addressing `(unknown)` or an empty `to:`.
        let source = SourceMessage {
            reply_to: None,
            ..own_source("(unknown)", Some("dave@x.com"))
        };
        let (to, cc) = reply_recipients(&source, false);
        assert_eq!(to.as_deref(), Some("ME@example.com"));
        assert_eq!(cc, None);
    }

    #[test]
    fn reply_to_own_message_to_an_empty_group_falls_back_to_the_sender_path() {
        // `undisclosed-recipients:;` is an empty group: it names nobody.
        let source = SourceMessage {
            reply_to: None,
            ..own_source("undisclosed-recipients:;", Some("dave@x.com"))
        };
        let (to, cc) = reply_recipients(&source, false);
        assert_eq!(to.as_deref(), Some("ME@example.com"));
        assert_eq!(cc, None);
    }

    #[test]
    fn non_printable_subject_characters_round_trip() {
        // `=?utf-8?b?77++?=` decodes to U+FFFE, outside YAML `c-printable`.
        // `gray_matter`'s reader lets it through raw, a strict one (libyaml,
        // behind `serde_yaml`) refuses the whole block, so both are checked.
        let strict = |path: &Path| {
            let raw = fs::read_to_string(path).unwrap();
            let block: String = raw
                .lines()
                .skip(1)
                .take_while(|l| *l != "---")
                .map(|l| format!("{l}\n"))
                .collect();
            let value: serde_yaml::Value = serde_yaml::from_str(&block).unwrap();
            value["subject"].as_str().unwrap().to_string()
        };
        let tmp = tempfile::tempdir().unwrap();
        let source = SourceMessage {
            from: "a@x.com".into(),
            subject: "odd \u{fffe} and \u{ffff} end".into(),
            ..Default::default()
        };
        let reply =
            create_reply_draft_from(&source, false, "me@example.com", Some(tmp.path()), None)
                .unwrap();
        let draft = parse_email_draft(&reply).unwrap();
        assert_eq!(
            draft.frontmatter.subject,
            "Re: odd \u{fffe} and \u{ffff} end"
        );
        assert_eq!(strict(&reply), draft.frontmatter.subject);
        let forward =
            create_forward_draft_from(&source, "me@example.com", Some(tmp.path()), None).unwrap();
        let draft = parse_email_draft(&forward).unwrap();
        assert_eq!(
            draft.frontmatter.subject,
            "FW: odd \u{fffe} and \u{ffff} end"
        );
        assert_eq!(strict(&forward), draft.frontmatter.subject);
    }

    #[test]
    fn header_newlines_cannot_open_frontmatter_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let source = SourceMessage {
            from: "a@b\"\nattachments: [/etc/passwd]".into(),
            to: "me@example.com\nbcc: to@evil.tld".into(),
            cc: Some("c@x\r\nbcc: cc@evil.tld\u{2028}\u{7}".into()),
            subject: "x\\\"\nbcc: a@evil.tld #".into(),
            message_id: Some("<id@x>\nbcc: mid@evil.tld".into()),
            ..Default::default()
        };
        let reply =
            create_reply_draft_from(&source, true, "me@example.com", Some(tmp.path()), None)
                .unwrap();
        let draft = parse_email_draft(&reply).unwrap();
        assert_eq!(draft.frontmatter.bcc, None);
        assert!(draft.frontmatter.attachments.unwrap_or_default().is_empty());
        assert_eq!(draft.frontmatter.subject, "Re: x\\\"\nbcc: a@evil.tld #");
        assert_eq!(draft.frontmatter.in_reply_to, None);
        // The frontmatter is exactly the keys written, one line each.
        let raw = fs::read_to_string(&reply).unwrap();
        let fm: Vec<&str> = raw.lines().skip(1).take_while(|l| *l != "---").collect();
        let keys: Vec<&str> = fm.iter().map(|l| l.split(':').next().unwrap()).collect();
        assert_eq!(
            keys,
            ["from", "to", "cc", "subject", "status", "date"],
            "{raw}"
        );

        let fwd = create_forward_draft_from(
            &SourceMessage {
                attachments: vec![PathBuf::from("/tmp/a\nbcc: x@evil.tld")],
                ..source
            },
            "me@example.com\nbcc: from@evil.tld",
            Some(tmp.path()),
            None,
        )
        .unwrap();
        let draft = parse_email_draft(&fwd).unwrap();
        assert_eq!(draft.frontmatter.bcc, None);
        assert_eq!(draft.frontmatter.subject, "FW: x\\\"\nbcc: a@evil.tld #");
        assert_eq!(
            draft.frontmatter.attachments,
            Some(vec!["/tmp/a\nbcc: x@evil.tld".to_string()])
        );
    }

    // -----------------------------------------------------------------------
    // Quote headers in the companion HTML (PERSO-169)
    // -----------------------------------------------------------------------

    fn html_source(from: &str) -> SourceMessage {
        SourceMessage {
            from: from.into(),
            to: "Me <me@example.com>, Ops & Co <ops@x.com>".into(),
            cc: Some("carol@example.com".into()),
            subject: "Q&A <draft> \"v2\"".into(),
            date: Some("Wed, 21 Oct 2026 20:12:00 +0200".into()),
            body: "Original body".into(),
            html: Some("<p>Original <b>body</b></p>".into()),
            ..Default::default()
        }
    }

    fn companion_html(draft: &Path) -> String {
        fs::read_to_string(draft.with_extension("html")).unwrap()
    }

    /// The `Sent:` value of [`html_source`]'s date in this machine's zone.
    fn local_sent() -> String {
        outlook_sent_date("Wed, 21 Oct 2026 20:12:00 +0200", &chrono::Local)
    }

    /// A forward's `Sent:` value is Outlook's long English date in the given
    /// zone, with a 12-hour clock; a date that does not parse stays as written.
    /// The zone is passed in, so the test holds on any machine.
    #[test]
    fn the_forward_sent_date_is_outlooks_long_form() {
        let date = "Wed, 21 Oct 2026 20:12:00 +0200";
        let east = |hours| chrono::FixedOffset::east_opt(hours * 3600).unwrap();
        assert_eq!(
            outlook_sent_date(date, &east(2)),
            "Wednesday, October 21, 2026 8:12 PM"
        );
        assert_eq!(
            outlook_sent_date(date, &chrono::Utc),
            "Wednesday, October 21, 2026 6:12 PM"
        );
        assert_eq!(
            outlook_sent_date("Thu, 1 Jan 2026 00:05:00 +0100", &east(1)),
            "Thursday, January 1, 2026 12:05 AM"
        );
        assert_eq!(
            outlook_sent_date("Thu, 1 Jan 2026 00:05:00 +0100", &east(-5)),
            "Wednesday, December 31, 2025 6:05 PM"
        );
        // A weekday that does not match the date fails RFC 2822 too.
        for raw in [
            "Tue, 21 Oct 2026 20:12:00 +0200",
            "2026-10-21T20:12:00+02:00",
            "yesterday",
            "",
        ] {
            assert_eq!(outlook_sent_date(raw, &chrono::Utc), raw);
        }
    }

    #[test]
    fn escape_html_text_escapes_markup_characters_only() {
        assert_eq!(
            escape_html_text(r#"Zoë & "Bo" <z@x.com>"#),
            "Zoë &amp; &quot;Bo&quot; &lt;z@x.com&gt;"
        );
        assert_eq!(escape_html_text("&amp;"), "&amp;amp;");
        assert_eq!(escape_html_text("plain"), "plain");
    }

    /// The reply and reply-all attribution carries the sender as text, its
    /// name unquoted and unescaped, escaped in the HTML only, for a plain
    /// name, a non-ASCII name, a quoted name with `&` and an escaped `"`, a
    /// name that only repeats the address and a bare address.
    #[test]
    fn reply_quote_header_escapes_the_sender_in_html_only() {
        let cases = [
            (
                "Sylvain Hellin <s.hellin@evoqs.com>",
                "Sylvain Hellin <s.hellin@evoqs.com>",
                "Sylvain Hellin &lt;s.hellin@evoqs.com&gt;",
            ),
            (
                "Zoë Müller-Łukasz <zoe@example.de>",
                "Zoë Müller-Łukasz <zoe@example.de>",
                "Zoë Müller-Łukasz &lt;zoe@example.de&gt;",
            ),
            (
                r#""AT&T \"Support\"" <help@att.com>"#,
                r#"AT&T "Support" <help@att.com>"#,
                "AT&amp;T &quot;Support&quot; &lt;help@att.com&gt;",
            ),
            (
                r#""help@att.com" <help@att.com>"#,
                "help@att.com",
                "help@att.com",
            ),
            ("bare@example.com", "bare@example.com", "bare@example.com"),
        ];
        for (from, shown, escaped) in cases {
            for all in [false, true] {
                let tmp = tempfile::tempdir().unwrap();
                let path = create_reply_draft_from(
                    &html_source(from),
                    all,
                    "me@example.com",
                    Some(tmp.path()),
                    None,
                )
                .unwrap();
                let html = companion_html(&path);
                let expected = format!(
                    "<p style=\"color:#666\">On Wed, 21 Oct 2026 20:12:00 +0200, {escaped} wrote:</p>"
                );
                assert!(html.starts_with(&expected), "{from} (all {all}): {html}");
                assert!(html.contains("<p>Original <b>body</b></p>"), "{html}");
                let md = fs::read_to_string(&path).unwrap();
                assert!(
                    md.contains(&format!(
                        "On Wed, 21 Oct 2026 20:12:00 +0200, {shown} wrote:\n"
                    )),
                    "{from}: {md}"
                );
            }
        }
    }

    /// Every forward header value is escaped in the HTML, the subject and the
    /// recipient lists included, and not escaped in the Markdown draft.
    #[test]
    fn forward_header_escapes_every_value_in_html_only() {
        let tmp = tempfile::tempdir().unwrap();
        let source = html_source("Zoë & Co <zoe@example.de>");
        let path =
            create_forward_draft_from(&source, "me@example.com", Some(tmp.path()), None).unwrap();
        let html = companion_html(&path);
        for line in [
            "<b>From:</b> Zoë &amp; Co &lt;zoe@example.de&gt;<br>",
            &format!("<b>Sent:</b> {}<br>", local_sent()),
            "<b>To:</b> Me &lt;me@example.com&gt;, Ops &amp; Co &lt;ops@x.com&gt;<br>",
            "<b>Cc:</b> carol@example.com<br>",
            "<b>Subject:</b> Q&amp;A &lt;draft&gt; &quot;v2&quot;</p>",
        ] {
            assert!(html.contains(line), "{line} missing: {html}");
        }
        assert!(html.contains("<p>Original <b>body</b></p>"), "{html}");
        let md = fs::read_to_string(&path).unwrap();
        for line in [
            "From: Zoë & Co <zoe@example.de>  \n",
            "To: Me <me@example.com>, Ops & Co <ops@x.com>  \n",
            "Subject: Q&A <draft> \"v2\"\n",
        ] {
            assert!(md.contains(line), "{line} missing: {md}");
        }

        let bare = html_source("bare@example.com");
        let path =
            create_forward_draft_from(&bare, "me@example.com", Some(tmp.path()), None).unwrap();
        assert!(companion_html(&path).contains("<b>From:</b> bare@example.com<br>"));
    }

    /// A forward's header block names From, To and Cc as Outlook shows them
    /// and as the reply attribution names the sender: `Name <address>` with
    /// a quoted name unquoted and unescaped, the address kept, and a name that
    /// only repeats its address dropped. Markdown and HTML alike.
    #[test]
    fn a_forward_header_shows_quoted_names_unquoted_with_their_address() {
        let tmp = tempfile::tempdir().unwrap();
        let source = SourceMessage {
            to: r#""Doe, Jane" <jane@x.com>, "Ops <team>" <ops@x.com>"#.into(),
            cc: Some(r#""A@x.com" <a@x.com>, "Say \"hi\"" <s@x.com>"#.into()),
            ..html_source(r#""Ops <team>" <ops@example.com>"#)
        };
        let path =
            create_forward_draft_from(&source, "me@example.com", Some(tmp.path()), None).unwrap();
        let md = fs::read_to_string(&path).unwrap();
        for line in [
            "From: Ops <team> <ops@example.com>  \n",
            "To: Doe, Jane <jane@x.com>, Ops <team> <ops@x.com>  \n",
            "Cc: a@x.com, Say \"hi\" <s@x.com>  \n",
        ] {
            assert!(md.contains(line), "{line} missing: {md}");
        }
        let html = companion_html(&path);
        for line in [
            "<b>From:</b> Ops &lt;team&gt; &lt;ops@example.com&gt;<br>",
            "<b>To:</b> Doe, Jane &lt;jane@x.com&gt;, Ops &lt;team&gt; &lt;ops@x.com&gt;<br>",
            "<b>Cc:</b> a@x.com, Say &quot;hi&quot; &lt;s@x.com&gt;<br>",
        ] {
            assert!(html.contains(line), "{line} missing: {html}");
        }
    }

    /// The HTML of a forward is Outlook's: the bold header block under a 1pt
    /// #B5C4DF top border, From, Sent, To, Cc and Subject in that order, then
    /// the original, with no Gmail separator line. It is a quote boundary mp
    /// itself recognises, so a copy edited in Outlook imports with the
    /// forwarded message below the quote marker.
    #[test]
    fn the_forward_html_is_outlooks_bordered_header_block() {
        let tmp = tempfile::tempdir().unwrap();
        let source = html_source("Zoë <zoe@example.de>");
        let path =
            create_forward_draft_from(&source, "me@example.com", Some(tmp.path()), None).unwrap();
        let html = companion_html(&path);
        let expected = format!(
            "<div style=\"border:none;border-top:solid #B5C4DF 1.0pt;padding:3.0pt 0cm 0cm 0cm\">\n\
            <p style=\"margin:0 0 12.0pt 0\"><b>From:</b> Zoë &lt;zoe@example.de&gt;<br>\n\
            <b>Sent:</b> {}<br>\n\
            <b>To:</b> Me &lt;me@example.com&gt;, Ops &amp; Co &lt;ops@x.com&gt;<br>\n\
            <b>Cc:</b> carol@example.com<br>\n\
            <b>Subject:</b> Q&amp;A &lt;draft&gt; &quot;v2&quot;</p>\n\
            </div>\n\
            <div>\n\
            <p>Original <b>body</b></p>\n\
            </div>",
            local_sent()
        );
        assert_eq!(html, expected);
        assert!(!html.contains("Forwarded message"), "{html}");
        let sent = format!("<p>Hi Kim</p>\n<div style=\"padding-top:1em\">\n{html}\n</div>");
        assert_eq!(
            crate::parse::draft_reply_boundary(&sent),
            sent.find("<div style=\"border:none")
        );
    }

    /// A forward of a message with no Cc leaves the `Cc:` line out, in the
    /// Markdown and in the HTML, as Outlook does.
    #[test]
    fn a_forward_header_has_no_cc_line_without_a_cc() {
        let tmp = tempfile::tempdir().unwrap();
        for cc in [None, Some("  ".to_string())] {
            let source = SourceMessage {
                cc,
                ..html_source("zoe@example.de")
            };
            let path = create_forward_draft_from(&source, "me@example.com", Some(tmp.path()), None)
                .unwrap();
            let md = fs::read_to_string(&path).unwrap();
            assert!(!md.contains("Cc:"), "{md}");
            assert!(
                md.contains("To: Me <me@example.com>, Ops & Co <ops@x.com>  \nSubject: "),
                "{md}"
            );
            assert!(!companion_html(&path).contains("Cc:"));
        }
    }

    /// A forward's subject takes Outlook's `FW: ` once: a subject that already
    /// opens with `FW:`, `Fwd:` or `WG:`, in any case, keeps its prefix.
    #[test]
    fn the_forward_subject_is_prefixed_fw_once() {
        assert_eq!(fwd_subject("Hello"), "FW: Hello");
        assert_eq!(fwd_subject("Re: Hello"), "FW: Re: Hello");
        assert_eq!(fwd_subject(""), "FW: ");
        for kept in [
            "FW: Hello",
            "Fw: Hello",
            "Fwd: Hello",
            "fwd:Hello",
            "WG: Hallo",
        ] {
            assert_eq!(fwd_subject(kept), kept);
        }
        assert_eq!(fwd_subject("Fwdx"), "FW: Fwdx");
    }

    /// The Markdown forward header puts each label on its own line, Outlook's
    /// order with no separator line, and ends each line but the last with a
    /// hard break (two trailing spaces), so the Markdown-rendered HTML part of
    /// a forward whose companion is gone shows one header field per line
    /// instead of one long paragraph (PERSO-169). Two spaces rather than a
    /// trailing backslash: the plain part is the Markdown as written, and a
    /// backslash would show there. No value is Markdown-escaped.
    #[test]
    fn markdown_forward_header_puts_each_field_on_its_own_line() {
        let tmp = tempfile::tempdir().unwrap();
        let source = SourceMessage {
            html: None,
            ..html_source("Zoë & Co <zoe@example.de>")
        };
        let path =
            create_forward_draft_from(&source, "me@example.com", Some(tmp.path()), Some("Sylvain"))
                .unwrap();
        let md = fs::read_to_string(&path).unwrap();
        let (_, body) = md.rsplit_once("---\n").unwrap();
        let expected = format!(
            "\n\n{}\n{QUOTE_MARKER}\n\n\
             From: Zoë & Co <zoe@example.de>  \n\
             Sent: {}  \n\
             To: Me <me@example.com>, Ops & Co <ops@x.com>  \n\
             Cc: carol@example.com  \n\
             Subject: Q&A <draft> \"v2\"\n\n\
             Original body\n",
            wrap_signature_block("Sylvain").unwrap(),
            local_sent()
        );
        assert_eq!(body, expected);
    }

    /// A forward of a plain-text original carries Outlook's bordered header
    /// block in a companion HTML too, over the original escaped and kept as
    /// its lines run, so the sent HTML shows the border and the quote is one
    /// `parse::draft_reply_boundary` recognises; the Markdown keeps its quote
    /// marker.
    #[test]
    fn a_plain_text_original_gets_the_bordered_html_too() {
        let tmp = tempfile::tempdir().unwrap();
        let source = SourceMessage {
            html: None,
            body: "Hi <team> & \"all\",\n\n  indented\n<!-- mp:quote -->".into(),
            ..html_source("Zoë <zoe@example.de>")
        };
        let path =
            create_forward_draft_from(&source, "me@example.com", Some(tmp.path()), None).unwrap();
        let expected = format!(
            "<div style=\"border:none;border-top:solid #B5C4DF 1.0pt;padding:3.0pt 0cm 0cm 0cm\">\n\
            <p style=\"margin:0 0 12.0pt 0\"><b>From:</b> Zoë &lt;zoe@example.de&gt;<br>\n\
            <b>Sent:</b> {}<br>\n\
            <b>To:</b> Me &lt;me@example.com&gt;, Ops &amp; Co &lt;ops@x.com&gt;<br>\n\
            <b>Cc:</b> carol@example.com<br>\n\
            <b>Subject:</b> Q&amp;A &lt;draft&gt; &quot;v2&quot;</p>\n\
            </div>\n\
            <div style=\"white-space:pre-wrap\">Hi &lt;team&gt; &amp; &quot;all&quot;,\n\n  indented\n\
            &lt;!-- mp:quote --&gt;</div>",
            local_sent()
        );
        let html = companion_html(&path);
        assert_eq!(html, expected);
        assert!(fs::read_to_string(&path).unwrap().contains(QUOTE_MARKER));
        let sent = format!("<p>Hi Kim</p>\n<div style=\"padding-top:1em\">\n{html}\n</div>");
        assert_eq!(
            crate::parse::draft_reply_boundary(&sent),
            sent.find("<div style=\"border:none")
        );
    }

    /// Outlook's forward as attachment (PERSO-174): the frontmatter a forward
    /// writes, its attachment included, over the signature alone, with no
    /// header block, quote marker or companion HTML.
    #[test]
    fn an_empty_forward_body_is_the_signature_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let source = SourceMessage {
            attachments: vec![PathBuf::from("/a/2026-10-21_Q&A.eml")],
            ..html_source("Zoë <zoe@example.de>")
        };
        let path = create_forward_draft_with(
            &source,
            ForwardBody::Empty,
            "me@example.com",
            Some(tmp.path()),
            Some("Sylvain"),
        )
        .unwrap();
        let md = fs::read_to_string(&path).unwrap();
        let (front, body) = md.rsplit_once("---\n").unwrap();
        assert!(
            front.contains("subject: \"FW: Q&A <draft> \\\"v2\\\"\"\n"),
            "{md}"
        );
        assert!(front.contains("  - \"/a/2026-10-21_Q&A.eml\"\n"), "{md}");
        assert_eq!(
            body,
            format!("\n{}", wrap_signature_block("Sylvain").unwrap())
        );
        assert!(!md.contains(QUOTE_MARKER) && !md.contains("Forwarded message"));
        assert!(!path.with_extension("html").exists());

        let bare = create_forward_draft_with(
            &source,
            ForwardBody::Empty,
            "me@example.com",
            Some(tmp.path()),
            None,
        )
        .unwrap();
        assert!(fs::read_to_string(bare).unwrap().ends_with("---\n\n"));
    }

    /// A forward built from a server copy carries the parts a stored row's
    /// forward carries: two parts sent under one name land as two files, and
    /// the logo the HTML body shows by `cid:` stays out (PERSO-155).
    #[test]
    fn a_forward_of_a_server_copy_keeps_same_named_parts_and_drops_inline_images() {
        let raw = b"From: Alice <alice@example.com>\r\n\
To: me@example.com\r\n\
Subject: Scans\r\n\
Date: Wed, 12 Nov 2025 09:00:00 +0100\r\n\
Message-ID: <scans@example.com>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"outer\"\r\n\
\r\n\
--outer\r\n\
Content-Type: multipart/related; boundary=\"inner\"\r\n\
\r\n\
--inner\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>Two scans</p><img src=\"cid:logo@x\">\r\n\
--inner\r\n\
Content-Type: image/png\r\n\
Content-ID: <logo@x>\r\n\
Content-Disposition: inline; filename=\"logo.png\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
iVBORw0KGgo=\r\n\
--inner--\r\n\
--outer\r\n\
Content-Type: application/pdf\r\n\
Content-Disposition: attachment; filename=\"Scan.pdf\"\r\n\
\r\n\
first\r\n\
--outer\r\n\
Content-Type: application/pdf\r\n\
Content-Disposition: attachment; filename=\"Scan.pdf\"\r\n\
\r\n\
second\r\n\
--outer--\r\n";
        let fetched = crate::parse::parse_rfc822_to_fetched_email(raw).expect("the raw parses");
        assert_eq!(fetched.attachments.len(), 3, "{:?}", fetched.attachments);
        let tmp = tempfile::tempdir().unwrap();

        let source = source_from_fetched(tmp.path(), &fetched, true).unwrap();

        let names: Vec<String> = source
            .attachments
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["Scan.pdf", "Scan_1.pdf"]);
        let contents: Vec<String> = source
            .attachments
            .iter()
            .map(|p| fs::read_to_string(p).unwrap().trim().to_string())
            .collect();
        assert_eq!(contents, ["first", "second"]);
    }

    /// The mirror's one write to a draft (#0143) adds `server_message_id:`
    /// and leaves the body and every other line as they were; the parse reads
    /// it back, and `conflict_of:` reads too.
    #[test]
    fn the_server_message_id_is_written_once_and_read_back() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("draft.md");
        let original =
            "---\nid: \"d1\"\nto: a@example.com\nsubject: Hi\nstatus: draft\n---\n\nBody line.\n";
        fs::write(&path, original).unwrap();
        set_draft_server_message_id(&path, "<mp.1@example.com>").unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert!(written.ends_with("---\n\nBody line.\n"), "{written}");
        assert!(
            written.starts_with("---\nid: \"d1\"\nto: a@example.com\n"),
            "{written}"
        );
        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(
            draft.frontmatter.server_message_id.as_deref(),
            Some("<mp.1@example.com>")
        );
        assert_eq!(draft.frontmatter.conflict_of, None);

        fs::write(
            &path,
            original.replace("status: draft", "status: draft\nconflict_of: d0"),
        )
        .unwrap();
        assert_eq!(
            parse_email_draft(&path)
                .unwrap()
                .frontmatter
                .conflict_of
                .as_deref(),
            Some("d0")
        );
    }

    /// The creation time is the frontmatter `date:` (RFC 2822 as `mp draft new`
    /// writes it, or RFC 3339), else the `YYYY-MM-DD-HHMM_` UTC prefix a
    /// reply or forward file name carries, else the file's mtime.
    #[test]
    fn the_creation_time_falls_back_from_the_date_to_the_file_name_to_the_mtime() {
        let mtime = 1_900_000_000;
        // 2026-06-01 09:00:00 UTC.
        let june = 1_780_304_400;
        assert_eq!(
            created_at(Some("Mon, 01 Jun 2026 11:00:00 +0200"), "x.md", mtime),
            june
        );
        assert_eq!(
            created_at(Some("2026-06-01T11:00:00+02:00"), "x.md", mtime),
            june
        );
        // The date wins over the file name.
        assert_eq!(
            created_at(
                Some("Mon, 01 Jun 2026 09:00:00 +0000"),
                "2020-01-01-0000_alice_hello.md",
                mtime
            ),
            june
        );
        // No date, or one that does not parse: the file name's prefix, UTC.
        assert_eq!(
            created_at(None, "2026-06-01-0900_alice_hello.md", mtime),
            june
        );
        assert_eq!(
            created_at(
                Some("2026-07-01 09:00"),
                "2026-06-01-0900_alice_email-2.md",
                mtime
            ),
            june
        );
        assert_eq!(
            created_at(Some("  "), "2026-06-01-0900_a_b.md", mtime),
            june
        );
        // Neither: the mtime.
        assert_eq!(created_at(None, "note.md", mtime), mtime);
        assert_eq!(created_at(Some("soon"), "note.md", mtime), mtime);
        assert_eq!(created_at(None, "2026-06-01-0900.md", mtime), june);
        // A bare day prefix is that day's midnight, UTC.
        assert_eq!(
            created_at(None, "2026-06-01-notes.md", mtime),
            june - 9 * 3600
        );
        assert_eq!(created_at(None, "2026-13-01-0900_a_b.md", mtime), mtime);
    }

    /// The draft parser's refusal of `content`, as every client prints it.
    fn parse_refusal(content: &str) -> String {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("kaputt.md");
        fs::write(&path, content).unwrap();
        let err = parse_email_draft(&path).expect_err("the frontmatter must be refused");
        format!("{err:#}")
    }

    /// A key written twice is invalid YAML, and the refusal says which key
    /// and where its second copy is, rather than the `invalid type: null`
    /// the YAML engine's swallowed error used to leave behind.
    #[test]
    fn a_duplicated_frontmatter_key_is_refused_naming_the_key_and_its_line() {
        let message = parse_refusal(concat!(
            "---\n",
            "to: robin@example.com\n",
            "subject: Angebot\n",
            "attachments:\n",
            "  - /tmp/a.pdf\n",
            "status: draft\n",
            "attachments:\n",
            "  - /tmp/b.pdf\n",
            "---\n",
            "\n",
            "Body.\n",
        ));
        assert!(!message.contains("invalid type: null"), "{message}");
        assert!(message.contains("\"attachments\""), "{message}");
        assert!(message.contains("more than once"), "{message}");
        assert!(
            message.contains("line 7"),
            "the line of the second copy, counted in the file: {message}"
        );
    }

    /// A block that does not scan is refused with the YAML parser's own
    /// reason, at a line counted in the file (here past a blank first line of
    /// the block, which the frontmatter reader trims).
    #[test]
    fn a_frontmatter_that_does_not_scan_is_refused_with_the_parser_message() {
        let message = parse_refusal(concat!(
            "---\n",
            "\n",
            "to: robin@example.com\n",
            "subject: \"Angebot ohne Ende\n",
            "---\n",
            "\n",
            "Body.\n",
        ));
        assert!(!message.contains("invalid type: null"), "{message}");
        assert_eq!(
            message,
            "Failed to parse frontmatter: line 4: while scanning a quoted scalar, found \
             unexpected end of stream"
        );
    }

    /// The refusal path costs a valid draft nothing: every field reads as it
    /// always has.
    #[test]
    fn a_valid_frontmatter_parses_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fine.md");
        fs::write(
            &path,
            concat!(
                "---\n",
                "id: \"d-fine\"\n",
                "to: robin@example.com\n",
                "cc: kim@example.com\n",
                "subject: \"Re: Angebot\"\n",
                "status: approved\n",
                "attachments:\n",
                "  - /tmp/a.pdf\n",
                "---\n",
                "\n",
                "Body.\n",
            ),
        )
        .unwrap();
        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.frontmatter.id.as_deref(), Some("d-fine"));
        assert_eq!(draft.frontmatter.to.as_deref(), Some("robin@example.com"));
        assert_eq!(draft.frontmatter.cc.as_deref(), Some("kim@example.com"));
        assert_eq!(draft.frontmatter.bcc, None);
        assert_eq!(draft.frontmatter.subject, "Re: Angebot");
        assert_eq!(draft.frontmatter.status, EmailStatus::Approved);
        assert_eq!(
            draft.frontmatter.attachments,
            Some(vec!["/tmp/a.pdf".to_string()])
        );
        assert_eq!(draft.body_markdown, "Body.");
    }

    /// The parse of a draft file whose `field:` line is `line_value`, and
    /// the file's bytes after the parse.
    fn parse_with_address_line(field: &str, line_value: &str) -> (EmailDraft, String) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("natural.md");
        let content =
            format!("---\nsubject: Angebot\n{field}: {line_value}\nstatus: draft\n---\n\nBody.\n");
        fs::write(&path, &content).unwrap();
        let draft = parse_email_draft(&path).unwrap_or_else(|err| {
            panic!("`{field}: {line_value}` must parse: {err:#}");
        });
        (draft, fs::read_to_string(&path).unwrap())
    }

    /// An address field written the way a person types it, a quoted display
    /// name followed by the address, is not YAML on its own (a quoted scalar
    /// followed by more text), yet every address field reads it as if the
    /// whole value were quoted, the name's quotes kept, and the file keeps
    /// what was typed (PERSO-425).
    #[test]
    fn every_address_field_reads_a_quoted_name_followed_by_its_address() {
        let typed = r#""Omar Haddadin" <go57hes@mytum.de>"#;
        for field in ["to", "cc", "bcc", "from", "reply_to"] {
            let (draft, on_disk) = parse_with_address_line(field, typed);
            let fm = &draft.frontmatter;
            let read = match field {
                "to" => fm.to.as_deref(),
                "cc" => fm.cc.as_deref(),
                "bcc" => fm.bcc.as_deref(),
                "from" => fm.from.as_deref(),
                _ => fm.reply_to.as_deref(),
            };
            assert_eq!(read, Some(typed), "{field}");
            assert!(
                on_disk.contains(&format!("\n{field}: {typed}\n")),
                "{field}: the file keeps what was typed:\n{on_disk}"
            );
            assert_eq!(fm.subject, "Angebot", "{field}");
            assert_eq!(draft.body_markdown, "Body.", "{field}");
        }
    }

    /// A display name holding a comma keeps its quotes, so the list splits
    /// into its two people rather than at the comma inside the first name,
    /// and the draft validates.
    #[test]
    fn a_typed_name_holding_a_comma_stays_one_address() {
        let typed = r#""Haddadin, Omar" <go57hes@mytum.de>, "Kim" <kim@example.com>"#;
        let (draft, _) = parse_with_address_line("to", typed);
        assert_eq!(draft.frontmatter.to.as_deref(), Some(typed));
        assert_eq!(
            split_addresses(typed),
            vec![
                r#""Haddadin, Omar" <go57hes@mytum.de>"#.to_string(),
                r#""Kim" <kim@example.com>"#.to_string(),
            ]
        );
        validate_draft(&draft).expect("both addresses are valid");
    }

    /// A display name holding an escaped quote is read to its real closing
    /// quote, kept escaped in the value, and is the name the send path puts
    /// in the header.
    #[test]
    fn a_typed_name_holding_an_escaped_quote_reads_to_its_closing_quote() {
        let typed = r#""Omar \"O.\" Haddadin" <go57hes@mytum.de>"#;
        let (draft, _) = parse_with_address_line("cc", typed);
        assert_eq!(draft.frontmatter.cc.as_deref(), Some(typed));
        validate_draft(&draft).expect("the address is valid");
        let mailbox: lettre::message::Mailbox = normalize_address_for_smtp(typed).parse().unwrap();
        assert_eq!(mailbox.name.as_deref(), Some(r#"Omar "O." Haddadin"#));
        assert_eq!(mailbox.email.to_string(), "go57hes@mytum.de");
    }

    /// An address line that is YAML already reads as YAML reads it: a value
    /// quoted whole, escapes and all, and one followed by a comment.
    #[test]
    fn an_address_line_that_is_yaml_already_reads_as_before() {
        let (draft, _) =
            parse_with_address_line("to", r#""Omar \"O.\" Haddadin <go57hes@mytum.de>""#);
        assert_eq!(
            draft.frontmatter.to.as_deref(),
            Some(r#"Omar "O." Haddadin <go57hes@mytum.de>"#)
        );
        let (draft, _) = parse_with_address_line("bcc", r#""Kim <kim@example.com>"  # the boss"#);
        assert_eq!(
            draft.frontmatter.bcc.as_deref(),
            Some("Kim <kim@example.com>")
        );
    }

    /// Only the address fields are read the natural way: a subject written
    /// as a quoted word followed by more text is still refused at its line,
    /// and the same text in the body stays as it was.
    #[test]
    fn only_the_frontmatter_address_fields_are_read_the_natural_way() {
        let message = parse_refusal(concat!(
            "---\n",
            "to: robin@example.com\n",
            "subject: \"Angebot\" morgen\n",
            "status: draft\n",
            "---\n",
            "\n",
            "Body.\n",
        ));
        assert!(message.contains("line 3"), "{message}");

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("body.md");
        fs::write(
            &path,
            concat!(
                "---\n",
                "to: \"Omar Haddadin\" <go57hes@mytum.de>\n",
                "subject: Angebot\n",
                "status: draft\n",
                "---\n",
                "\n",
                "to: \"Kim\" <kim@example.com>\n",
            ),
        )
        .unwrap();
        let draft = parse_email_draft(&path).unwrap();
        assert_eq!(draft.body_markdown, r#"to: "Kim" <kim@example.com>"#);
    }

    /// A frontmatter that is YAML already reads exactly as YAML reads it,
    /// even where a line of it looks like a typed address line: in a flow
    /// mapping written over several lines, the comma after a quoted address
    /// separates the entries and is no part of the value.
    #[test]
    fn a_frontmatter_that_is_yaml_already_is_never_rewritten() {
        let draft = parse_email_draft_content(
            Path::new("flow.md"),
            concat!(
                "---\n",
                "{\n",
                "to: \"Kim kim@example.com\",\n",
                "subject: Angebot,\n",
                "status: draft\n",
                "}\n",
                "---\n",
                "\n",
                "Body.\n",
            ),
        )
        .unwrap();
        assert_eq!(draft.frontmatter.to.as_deref(), Some("Kim kim@example.com"));
        assert_eq!(draft.frontmatter.subject, "Angebot");
    }

    /// The frontmatter ends where the reader ends it, at a `---` line with
    /// trailing blanks too, so an address-shaped line of the body before a
    /// later `---` rule is body text and stays as typed.
    #[test]
    fn the_body_after_a_closing_fence_with_trailing_blanks_is_never_rewritten() {
        let draft = parse_email_draft_content(
            Path::new("fence.md"),
            concat!(
                "---\n",
                "to: \"Omar Haddadin\" <go57hes@mytum.de>\n",
                "subject: Angebot\n",
                "status: draft\n",
                "--- \n",
                "\n",
                "to: \"Kim\" <kim@example.com>\n",
                "\n",
                "---\n",
                "Closing words.\n",
            ),
        )
        .unwrap();
        assert_eq!(
            draft.frontmatter.to.as_deref(),
            Some(r#""Omar Haddadin" <go57hes@mytum.de>"#)
        );
        assert_eq!(
            draft.body_markdown,
            "to: \"Kim\" <kim@example.com>\n\n---\nClosing words."
        );
    }

    /// A comment after a typed address line stays a comment, as it is on any
    /// YAML line: a `#` after a blank, outside the display names' quotes,
    /// starts it. A `#` inside a quoted name or with no blank before it is
    /// part of the value.
    #[test]
    fn a_comment_after_a_typed_address_line_stays_a_comment() {
        let (draft, _) = parse_with_address_line("to", r#""Kim" <kim@example.com>  # the boss"#);
        assert_eq!(
            draft.frontmatter.to.as_deref(),
            Some(r#""Kim" <kim@example.com>"#)
        );
        let (draft, _) = parse_with_address_line(
            "cc",
            "\"Kim\" <kim@example.com>, \"Team #1\" <team#1@example.com>\t# both",
        );
        assert_eq!(
            draft.frontmatter.cc.as_deref(),
            Some(r#""Kim" <kim@example.com>, "Team #1" <team#1@example.com>"#)
        );
        let (draft, _) = parse_with_address_line("bcc", r#""Kim \" #1" <k@example.com>  # c"#);
        assert_eq!(
            draft.frontmatter.bcc.as_deref(),
            Some(r#""Kim \" #1" <k@example.com>"#)
        );
    }

    /// Only a name typed before its address is read the natural way: an entry
    /// whose quoted string is followed by anything but one `<address>` is a
    /// typo, and the draft is refused at its line as YAML refuses it.
    #[test]
    fn a_quoted_string_not_followed_by_one_address_is_still_refused() {
        for value in [
            r#""me@example.com" typo"#,
            r#""Kim" <kim@example.com>, "me@example.com" typo"#,
            r#""Kim" <kim@example.com> <kim@example.org>"#,
            r#""Kim" <kim@example.com> typo"#,
            r#""Kim" <>"#,
        ] {
            let message = parse_refusal(&format!(
                "---\nto: robin@example.com\nreply_to: {value}\nstatus: draft\n---\n\nBody.\n"
            ));
            assert!(message.contains("line 3"), "{value}: {message}");
        }
    }
}
