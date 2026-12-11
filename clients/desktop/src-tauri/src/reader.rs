//! The `mpmsg` custom URI scheme: `mpmsg://localhost/<account>/<row_id>`
//! answers the `message.html` rendition as its own document, and
//! `mpmsg://localhost/<account>/drafts/<id>` the `draft.html` one, the HTML a
//! send of the draft would build (PERSO-136), under the same policy and with
//! the same bridge.
//!
//! The plan's reader rule (.agents/plans/native-gui.md, "Reading HTML bodies"):
//! the document carries the reader policy as its `Content-Security-Policy`
//! response header, and the app CSP stays strict. The header is built from
//! `mp_core::parse::csp_policy`, the daemon's loaded configuration and a
//! nonce, never from a value read out of the message: a sender can hide a
//! meta-looking string inside the doctype, ahead of the daemon's own tag, and
//! a header (unlike a meta) may carry `report-uri`, which would turn every
//! blocked remote image into a violation report to the sender. A browser
//! enforces the header and every meta policy, so a sender's leftover meta can
//! only tighten.
//!
//! `[reader] remote_images = true` in `config.toml` lets an HTML rendition
//! load images over `https:` (PERSO-352): `csp_policy(true)`, whose `img-src`
//! is `data: https:`, where `csp_policy(false)`, the strict policy, has
//! `data:` alone. The policy of a response is the one the daemon applied to
//! the rendition it serves, which `message.html` and `draft.html` answer as
//! `remote_images` beside the markup, read from the same configuration
//! snapshot (PERSO-386): the header, the served meta
//! and the bridge follow that one value, so a `config.reload` between two
//! calls cannot leave the header wider than the markup, and the reader and
//! the file `tb` opens follow one setting, an edit reaching both at the next
//! `config.reload`. An answer without the field, from a daemon older than
//! it, and fixture mode are the strict policy: such a daemon needs upgrading
//! before the reader loads remote images. [`with_bridge`] still takes a
//! rendition carrying either of the daemon's two tags and replaces every
//! copy of both with the served policy, so a copy of either tag that the
//! daemon's stripping let through costs neither the bridge nor that policy.
//!
//! An HTML rendition is served under that policy plus one
//! `script-src 'nonce-…'` source, a nonce drawn afresh for every response
//! ([`fresh_nonce`]), which admits [`BRIDGE`], the app's own script
//! (PERSO-81): the frame runs `allow-scripts` without `allow-same-origin`, and
//! the bridge scrolls the body on the parent's messages and forwards the
//! frame's keys to the keymap. No sender script, no `on*` handler and no
//! `javascript:` URL carries a nonce the sender could not know when writing
//! the message, so the sender's markup still runs nothing. A nonce rather than
//! the bridge's hash: under CSP Level 3 a hash source also admits
//! `<script src=… integrity="sha256-<the same hash>">`, and the bridge's hash
//! is public, so a sender could have made the frame fetch one URL. The
//! daemon's meta says `default-src 'none'` under either setting and would
//! block the bridge, so [`with_bridge`] replaces it with a meta carrying the
//! response's policy and puts the bridge right after it; the browser
//! rendition (`html_open`) is the daemon's and keeps its script-free meta. A
//! message without markup is served as a plain-text document the handler
//! builds itself (header `X-Mp-Rendition: text`), with the bridge under its
//! own fresh nonce too, so the reader has one path and the scroll keys work
//! on it as on HTML; it holds no sender markup and stays under the strict
//! policy plus its nonce, whatever the key says. Every other response (an
//! HTML rendition without a daemon meta, any response for which no nonce
//! could be drawn, a failure) carries the strict policy alone and no script.
//! A rendition over 8 MiB is refused inline with `-32004`, and the handler
//! falls back to `message.materialise_html`, reads the file and releases the
//! handle at once; a row that does not exist is 404 and a malformed URL 400.
//! A draft has no such fallback: over 8 MiB, a draft that does not parse or
//! one that is gone is the failure page.

use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine as _;
use mp_core::parse::csp_policy;
use serde_json::{json, Value};
use tauri::http::{header, Response, StatusCode};

use crate::error::{rpc_code, Addressing, GuiError};
use crate::session::Door;

/// `[reader] remote_images` as the daemon loaded it, for a browser rendition
/// the app hardens itself from markup no daemon rendition carries a policy
/// for, a server-only search hit's (PERSO-352): whether a mail's HTML may
/// load images over `https:`. It is the setting the daemon writes its own
/// renditions under, so that file and the daemon's agree, and an edit of
/// `config.toml` reaches both at the next `config.reload` (PERSO-386). False
/// in fixture mode, and when the daemon does not answer: the strict policy
/// needs no configuration. A daemon rendition names its own policy instead
/// ([`applied_remote_images`]).
pub fn remote_images(door: &Door) -> bool {
    match door {
        Door::Fixture(_) => false,
        Door::Daemon(_) => match door.call_within("config.get", json!({}), TEXT_BUDGET) {
            Ok(answer) => served_remote_images(&answer),
            Err(e) => {
                tracing::warn!("[reader] config.get failed ({e:#}); remote images stay blocked");
                false
            }
        },
    }
}

/// `config.reader.remote_images` of a `config.get` answer, false when the
/// answer does not carry it as a boolean.
fn served_remote_images(answer: &Value) -> bool {
    answer
        .pointer("/config/reader/remote_images")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// The policy a daemon rendition was written under, the `remote_images` of
/// a `message.html` or `draft.html` answer (PERSO-386); false when the
/// answer does not carry it as a boolean, which is what a daemon older than
/// the field answers.
pub fn applied_remote_images(answer: &Value) -> bool {
    answer
        .get("remote_images")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// The reader frame's only script, minified by hand and admitted by the
/// response's nonce ([`message_csp`]).
///
/// - It runs only inside a frame (`parent !== window`). It needs no guard
///   against a second copy: a copy the sender pastes carries no valid nonce
///   and never runs, and the handler injects the bridge once.
/// - A `message` is obeyed only from `window.parent` and only as
///   `{type:"scroll", dy:<finite number>}` or
///   `{type:"scrollTo", y:"top"|"bottom"}`, on `document.scrollingElement`.
/// - Every `keydown` (capture phase, outside an IME composition) is posted to
///   the parent as `{type:"key", key, code, ctrlKey, metaKey, altKey,
///   shiftKey}` with target `"*"`, the frame's parent being the only window
///   it can reach. Its default is prevented unless Ctrl or Cmd is held, so
///   Space, the arrows and Page keys do not also scroll the frame natively:
///   the app's keymap decides what each key does, inside the frame as
///   outside it. Ctrl and Cmd combinations keep their default too, so copy
///   and select all still work on the message text.
pub const BRIDGE: &str = r#"(function(){var w=window,p=w.parent,d=document;if(p===w)return;w.addEventListener("message",function(e){var m=e.data,s=d.scrollingElement;if(e.source!==p||!m||typeof m!=="object"||!s)return;if(m.type==="scroll"&&typeof m.dy==="number"&&isFinite(m.dy))s.scrollTop+=m.dy;else if(m.type==="scrollTo"&&(m.y==="top"||m.y==="bottom"))s.scrollTop=m.y==="top"?0:s.scrollHeight});d.addEventListener("keydown",function(e){if(e.isComposing)return;if(!e.ctrlKey&&!e.metaKey)e.preventDefault();p.postMessage({type:"key",key:e.key,code:e.code,ctrlKey:e.ctrlKey,metaKey:e.metaKey,altKey:e.altKey,shiftKey:e.shiftKey},"*")},true)})();"#;

/// A nonce for one response: 16 bytes from the operating system's generator
/// in standard base64 (24 characters, the last two `=`), a value the sender
/// cannot know when writing the message and which no other response reuses.
/// None if the generator fails, and the response then goes out without the
/// bridge.
fn fresh_nonce() -> Option<String> {
    let mut bytes = [0u8; 16];
    match getrandom::fill(&mut bytes) {
        Ok(()) => Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
        Err(e) => {
            tracing::warn!("[reader] no nonce for the bridge ({e}); served without it");
            None
        }
    }
}

/// The policy of a response that carries the bridge, as its header and as its
/// meta: `csp_policy(remote_images)` with `nonce` as the only script source.
/// Built from the policy text, the app's reading of the configuration and the
/// nonce, never from a value read out of the message.
pub fn message_csp(nonce: &str, remote_images: bool) -> String {
    format!("{}; script-src 'nonce-{nonce}'", csp_policy(remote_images))
}

/// A CSP meta tag for `policy`, spelled as the daemon spells its own.
fn csp_meta(policy: &str) -> String {
    format!("<meta http-equiv=\"Content-Security-Policy\" content=\"{policy}\">")
}

/// The meta tag the daemon writes under `remote_images`, byte for byte: the
/// two are the markers [`with_bridge`] looks for.
fn daemon_meta(remote_images: bool) -> &'static str {
    static METAS: OnceLock<[String; 2]> = OnceLock::new();
    &METAS.get_or_init(|| [false, true].map(|on| csp_meta(csp_policy(on))))
        [usize::from(remote_images)]
}

/// The HTML rendition as the frame gets it under `nonce`: every copy of
/// either daemon meta replaced by one carrying
/// [`message_csp`]`(nonce, remote_images)`, and
/// `<script nonce="…">`[`BRIDGE`]`</script>` once, right after the first.
/// None when the rendition has neither daemon meta.
///
/// The bridge goes after the meta rather than at the end of `<head>`: the
/// daemon puts its meta at the very start of the document (after a leading
/// doctype, or ahead of it for a mail past the stripping's pass limit)
/// precisely because a searched-for `<head>` is spoofable, and the bridge
/// rides on the same anchor, ahead of any sender markup. Every copy is
/// replaced, not only the first. `inject_csp_meta` strips every tag of this
/// form before it writes its own, a copy the sender wrote and one a removal
/// puts together included, so a rendition it wrote holds one; this function
/// does not lean on that, since a rendition may come from a daemon that
/// strips less or from the fixture, which strips nothing, and a leftover
/// daemon meta would block the bridge. The served meta is no weaker than the
/// header.
///
/// Which of the two tags the rendition carries decides nothing: the markup
/// is the sender's as much as the daemon's, so both are markers and both are
/// replaced, and the served policy is the caller's `remote_images` alone, the
/// value the daemon's answer named beside the markup. The two tags cannot
/// overlap, and the served one holds neither, so replacing one after the
/// other leaves no copy behind.
///
/// Without a daemon meta the caller serves the document as it came, with no
/// bridge, under the strict policy: a rendition that does not look like the
/// daemon's gets no script and no remote image.
fn with_bridge(html: &str, nonce: &str, remote_images: bool) -> Option<String> {
    let (at, marker) = [false, true]
        .into_iter()
        .filter_map(|on| {
            let marker = daemon_meta(on);
            html.find(marker).map(|at| (at, marker))
        })
        .min_by_key(|(at, _)| *at)?;
    let meta = csp_meta(&message_csp(nonce, remote_images));
    let rest = html[at + marker.len()..]
        .replace(daemon_meta(false), &meta)
        .replace(daemon_meta(true), &meta);
    let mut out = String::with_capacity(html.len() + BRIDGE.len() + 256);
    out.push_str(&html[..at]);
    out.push_str(&meta);
    out.push_str(&bridge_script(nonce));
    out.push_str(&rest);
    Some(out)
}

/// `<script nonce="…">`[`BRIDGE`]`</script>` under `nonce`.
fn bridge_script(nonce: &str) -> String {
    format!("<script nonce=\"{nonce}\">{BRIDGE}</script>")
}

/// The response for an HTML rendition: with the bridge under a fresh nonce,
/// the header carrying the same policy as the meta,
/// [`message_csp`]`(nonce, remote_images)`, or, without a daemon meta or a
/// nonce, as it came under the strict policy.
fn html_document(html: &str, remote_images: bool) -> Response<Vec<u8>> {
    let as_it_came = || document(html.to_string(), csp_policy(false), "html");
    let Some(nonce) = fresh_nonce() else {
        return as_it_came();
    };
    match with_bridge(html, &nonce, remote_images) {
        Some(served) => document(served, &message_csp(&nonce, remote_images), "html"),
        None => {
            tracing::warn!(
                "[reader] no daemon CSP meta in the rendition; served without the bridge"
            );
            as_it_came()
        }
    }
}

const HTML_BUDGET: Duration = Duration::from_secs(15);
const TEXT_BUDGET: Duration = Duration::from_secs(10);

/// Build the reader URL of one message.
pub fn message_url(account: &str, row_id: i64) -> String {
    format!("mpmsg://localhost/{}/{row_id}", percent_encode(account))
}

/// Build the reader URL of one draft's send rendition; the frontend's
/// `draftReaderUrl` spells it the same way.
pub fn draft_url(account: &str, id: &str) -> String {
    format!(
        "mpmsg://localhost/{}/drafts/{}",
        percent_encode(account),
        percent_encode(id)
    )
}

/// A reader request that could not be parsed.
#[derive(Debug, PartialEq, Eq)]
pub struct Malformed(pub String);

/// What a reader URL names.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    /// `/<account>/<row_id>`: a stored message.
    Message { account: String, row_id: i64 },
    /// `/<account>/drafts/<id>`: a draft, as its send would render it.
    Draft { account: String, id: String },
}

/// The target of a scheme request path.
pub fn parse_target(path: &str) -> Result<Target, Malformed> {
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    let trimmed = trimmed.strip_suffix('/').unwrap_or(trimmed);
    let parts: Vec<&str> = trimmed.split('/').collect();
    let decode = |s: &str, what: &str| {
        let decoded = percent_decode(s).ok_or_else(|| Malformed("bad percent-encoding".into()))?;
        if decoded.is_empty() {
            return Err(Malformed(format!("empty {what}")));
        }
        Ok(decoded)
    };
    match parts.as_slice() {
        [account, row] => {
            let account = decode(account, "account")?;
            let row_id: i64 = row
                .parse()
                .map_err(|_| Malformed(format!("row id `{row}` is not an integer")))?;
            if row_id <= 0 {
                return Err(Malformed(format!("row id {row_id} is not positive")));
            }
            Ok(Target::Message { account, row_id })
        }
        [account, "drafts", id] => Ok(Target::Draft {
            account: decode(account, "account")?,
            id: decode(id, "draft id")?,
        }),
        _ => Err(Malformed(format!(
            "expected /<account>/<row_id> or /<account>/drafts/<id>, got {path}"
        ))),
    }
}

/// `/<account>/<row_id>` from a scheme request path.
pub fn parse_path(path: &str) -> Result<(String, i64), Malformed> {
    match parse_target(path)? {
        Target::Message { account, row_id } => Ok((account, row_id)),
        Target::Draft { .. } => Err(Malformed(format!(
            "expected /<account>/<row_id>, got {path}"
        ))),
    }
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

// ---------------------------------------------------------------------------
// Serving
// ---------------------------------------------------------------------------

/// What one reader URL resolves to.
#[derive(Debug, PartialEq, Eq)]
pub enum Rendered {
    /// A daemon rendition, and the policy the daemon wrote it under
    /// ([`applied_remote_images`]), which the response serves it under.
    Html { html: String, remote_images: bool },
    /// No markup: the stored plain text.
    Text(Option<String>),
}

impl Rendered {
    /// The HTML rendition a daemon answer carries, under the policy the
    /// same answer names.
    fn of_answer(answer: &Value) -> Rendered {
        Rendered::Html {
            html: answer["html"].as_str().unwrap_or_default().to_string(),
            remote_images: applied_remote_images(answer),
        }
    }
}

/// Fetch the rendition, with the two fallbacks.
///
/// `text_fallback` has a daemon answer a message without markup with its
/// stored plain text in the same reply (D4), so it costs one request; an
/// older daemon ignores the key and refuses it with `-32602`, which reads
/// that text through `message_text` as before.
pub fn render(door: &Door, account: &str, row_id: i64) -> Result<Rendered, GuiError> {
    let params = json!({"account": account, "row_id": row_id});
    let mut asked = params.clone();
    asked["text_fallback"] = json!(true);
    match door.call_within("message.html", asked, HTML_BUDGET) {
        Ok(answer) if answer.get("text").is_some_and(Value::is_object) => Ok(Rendered::Text(
            mp_client::queries::MessagePreview::from_answer(&answer["text"]).reading_text(),
        )),
        Ok(answer) => Ok(Rendered::of_answer(&answer)),
        Err(e) => match rpc_code(&format!("{e:#}")) {
            Some(-32004) => materialised(door, &params),
            // No markup: the stored plain text, what `message_text` answers.
            Some(-32602) => crate::commands::message_text_on(door, account, row_id, None)
                .map(|text| Rendered::Text(text.body)),
            _ => Err(GuiError::from_call(&e, Addressing::Resource)),
        },
    }
}

/// A draft's send rendition, `draft.html`'s `html`: already carrying the
/// daemon's charset and CSP meta, so [`html_document`] puts the bridge in.
pub fn render_draft(door: &Door, account: &str, id: &str) -> Result<Rendered, GuiError> {
    let answer = door
        .call_within(
            "draft.html",
            json!({"account": account, "id": id}),
            HTML_BUDGET,
        )
        .map_err(|e| GuiError::from_call(&e, Addressing::Resource))?;
    Ok(Rendered::of_answer(&answer))
}

/// The over-8-MiB route: write the file, read it, release the handle. The
/// handle's answer names no policy, only the file, and the file's own tag is
/// sender markup to [`with_bridge`], so the rendition is served under the
/// strict policy whatever the key says (PERSO-386): a policy read by a second
/// call could be wider than the one the daemon wrote the file under.
fn materialised(door: &Door, params: &Value) -> Result<Rendered, GuiError> {
    let m = door
        .call_within("message.materialise_html", params.clone(), HTML_BUDGET)
        .map_err(|e| GuiError::from_call(&e, Addressing::Resource))?;
    let path = m["path"].as_str().unwrap_or_default().to_string();
    let read = std::fs::read_to_string(&path);
    if let Err(e) = door.call_within(
        "message.release_handle",
        json!({"handle": m["handle"]}),
        TEXT_BUDGET,
    ) {
        tracing::warn!("[reader] releasing the rendition handle failed: {e:#}");
    }
    let html = read.map_err(|e| {
        GuiError::internal(format!("reading the materialised rendition {path}: {e}"))
    })?;
    Ok(Rendered::Html {
        html,
        remote_images: false,
    })
}

/// The response for a message without markup: [`text_document`] with the
/// bridge under a fresh nonce, the header carrying the same policy as the
/// meta, or, without a nonce, with no bridge under the strict policy alone.
fn text_response(body: Option<&str>) -> Response<Vec<u8>> {
    match fresh_nonce() {
        Some(nonce) => document(
            text_document(body, Some(nonce.as_str())),
            &message_csp(&nonce, false),
            "text",
        ),
        None => document(text_document(body, None), csp_policy(false), "text"),
    }
}

/// The plain-text document for a message without markup, with the bridge
/// under `nonce` (PERSO-81), so the scroll keys and the keys pressed inside
/// the frame work on it as on an HTML rendition.
///
/// The app builds this document itself from constants and the stored text,
/// escaped by [`escape_html`], so it holds no sender markup and no image: the
/// bridge is its only script, and the meta carries the strict policy with the
/// nonce, [`message_csp`]`(nonce, false)`, as the header does. Without a
/// nonce it carries the strict policy's meta and no script.
fn text_document(body: Option<&str>, nonce: Option<&str>) -> String {
    let text = body.map_or_else(
        || "(This message has no stored body.)".to_string(),
        escape_html,
    );
    let head = match nonce {
        Some(nonce) => format!(
            "{}{}",
            csp_meta(&message_csp(nonce, false)),
            bridge_script(nonce)
        ),
        None => daemon_meta(false).to_string(),
    };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">{head}\
         <style>body{{margin:16px;font:14px/1.5 -apple-system,system-ui,sans-serif}}\
         pre{{white-space:pre-wrap;word-wrap:break-word;font:inherit;margin:0}}</style>\
         </head><body><pre>{text}</pre></body></html>"
    )
}

fn document(html: String, policy: &str, rendition: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CONTENT_SECURITY_POLICY, policy)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Mp-Rendition", rendition)
        .body(html.into_bytes())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn failure(status: StatusCode, message: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CONTENT_SECURITY_POLICY, csp_policy(false))
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .body(message.as_bytes().to_vec())
        .unwrap_or_else(|_| {
            let mut r = Response::new(Vec::new());
            *r.status_mut() = status;
            r
        })
}

/// Answer one scheme request. `door` is the session's, or the error the
/// session is in.
pub fn respond(method: &str, path: &str, door: Result<Door, GuiError>) -> Response<Vec<u8>> {
    if method != "GET" {
        return failure(StatusCode::METHOD_NOT_ALLOWED, "only GET is served");
    }
    let target = match parse_target(path) {
        Ok(target) => target,
        Err(Malformed(why)) => return failure(StatusCode::BAD_REQUEST, &why),
    };
    let rendered = door.and_then(|door| match &target {
        Target::Message { account, row_id } => render(&door, account, *row_id),
        Target::Draft { account, id } => render_draft(&door, account, id),
    });
    answer(path, rendered)
}

/// The response for one fetched rendition, or for the failure to fetch it.
/// The header is the strict policy, or [`message_csp`] under the response's
/// own nonce when the bridge is in, never a policy the message carries; an
/// HTML rendition alone is served under the `remote_images` the daemon wrote
/// it under.
fn answer(path: &str, rendered: Result<Rendered, GuiError>) -> Response<Vec<u8>> {
    match rendered {
        Ok(Rendered::Html {
            html,
            remote_images,
        }) => html_document(&html, remote_images),
        Ok(Rendered::Text(body)) => text_response(body.as_deref()),
        Err(e) => {
            let status = match &e {
                GuiError::NotFound { .. } => StatusCode::NOT_FOUND,
                GuiError::DaemonUnavailable { .. } | GuiError::VersionMismatch { .. } => {
                    StatusCode::SERVICE_UNAVAILABLE
                }
                GuiError::Timeout { .. } => StatusCode::GATEWAY_TIMEOUT,
                GuiError::Protocol { .. } => StatusCode::BAD_GATEWAY,
                GuiError::Setup { .. } | GuiError::Internal { .. } => {
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            };
            tracing::warn!("[reader] {path}: {e}");
            failure(status, e.message())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::Fixture;
    use std::sync::Arc;

    fn fixture_door() -> Door {
        let (tx, _rx) = std::sync::mpsc::channel();
        Door::Fixture(Arc::new(Fixture::load(tx).expect("fixture")))
    }

    /// The strict policy, spelled out so the tests compare a response with
    /// the text itself rather than with `csp_policy`'s answer.
    const DAEMON_CSP: &str = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; font-src data:; form-action 'none'; base-uri 'none'";

    /// The policy of `[reader] remote_images = true`: [`DAEMON_CSP`] with
    /// `https:` beside `data:` in `img-src`.
    fn remote_images_csp() -> String {
        DAEMON_CSP.replace("img-src data:;", "img-src data: https:;")
    }

    /// A newsletter as the daemon answers it under `daemon_setting`.
    fn daemon_rendition(daemon_setting: bool) -> String {
        mp_core::parse::inject_csp_meta(
            "<!doctype html><html><body><img src=\"https://news.example/a.png\"></body></html>",
            daemon_setting,
        )
    }

    /// The response's body.
    fn body_of(response: Response<Vec<u8>>) -> String {
        String::from_utf8(response.into_body()).expect("utf-8")
    }

    #[test]
    fn the_path_parses_into_an_account_and_a_row() {
        assert_eq!(parse_path("/work/42"), Ok(("work".to_string(), 42)));
        assert_eq!(parse_path("/work/42/"), Ok(("work".to_string(), 42)));
        assert_eq!(parse_path("/my%20mail/7"), Ok(("my mail".to_string(), 7)));
        for bad in [
            "/",
            "/work",
            "/work/abc",
            "/work/1/2",
            "//1",
            "/work/-3",
            "/w%zz/1",
            "/work/0",
        ] {
            assert!(parse_path(bad).is_err(), "{bad} is malformed");
        }
    }

    #[test]
    fn a_draft_path_parses_into_an_account_and_an_id() {
        assert_eq!(
            parse_target("/work/drafts/angebot-antwort"),
            Ok(Target::Draft {
                account: "work".into(),
                id: "angebot-antwort".into()
            })
        );
        assert_eq!(
            parse_target("/work/42"),
            Ok(Target::Message {
                account: "work".into(),
                row_id: 42
            })
        );
        for bad in [
            "/work/drafts/",
            "/work/drafts",
            "/work/inbox/x",
            "//drafts/x",
            "/work/drafts/a/b",
            "/work/drafts/%zz",
        ] {
            assert!(parse_target(bad).is_err(), "{bad} is malformed");
        }
        assert!(parse_path("/work/drafts/x").is_err(), "not a message");
        let url = draft_url("my mail", "a/b ü");
        let parsed = tauri::Url::parse(&url).expect("a url");
        assert_eq!(
            parse_target(parsed.path()),
            Ok(Target::Draft {
                account: "my mail".into(),
                id: "a/b ü".into()
            })
        );
    }

    #[test]
    fn a_draft_is_served_as_its_send_rendition_with_the_bridge() {
        let (response, body, nonce) = served("/work/drafts/angebot-antwort");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["X-Mp-Rendition"], "html");
        assert_eq!(header_csp(&response), message_csp(&nonce, false));
        assert!(body.contains("vielen Dank für das Angebot"), "{body}");
        assert_eq!(body.matches(&bridge_script(&nonce)).count(), 1);
        assert!(
            !body.contains(daemon_meta(false)),
            "the daemon's tag is replaced"
        );
        assert_eq!(
            respond("GET", "/work/drafts/nope", Ok(fixture_door())).status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            respond("GET", "/work/drafts/x/y", Ok(fixture_door())).status(),
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn the_url_round_trips_through_the_parser() {
        let url = message_url("my mail/ü", 9);
        let parsed = tauri::Url::parse(&url).expect("a url");
        assert_eq!(parsed.scheme(), "mpmsg");
        assert_eq!(parse_path(parsed.path()), Ok(("my mail/ü".to_string(), 9)));
    }

    /// The policy's `script-src` directive, or None.
    fn script_src(policy: &str) -> Option<String> {
        policy
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("script-src"))
            .map(str::to_string)
    }

    /// The response's `Content-Security-Policy` header.
    fn header_csp(response: &Response<Vec<u8>>) -> String {
        response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .expect("ascii")
            .to_string()
    }

    /// The nonce of a policy's `script-src 'nonce-…'`, or None.
    fn policy_nonce(policy: &str) -> Option<String> {
        script_src(policy)?
            .strip_prefix("script-src 'nonce-")?
            .strip_suffix('\'')
            .map(str::to_string)
    }

    /// The meta a response under `nonce` carries.
    fn served_meta(nonce: &str) -> String {
        csp_meta(&message_csp(nonce, false))
    }

    /// The response, its body and the nonce its header carries.
    fn served(path: &str) -> (Response<Vec<u8>>, String, String) {
        let response = respond("GET", path, Ok(fixture_door()));
        let body = String::from_utf8(response.body().clone()).expect("utf-8");
        let nonce = policy_nonce(&header_csp(&response)).expect("a nonce in the header");
        (response, body, nonce)
    }

    #[test]
    fn the_daemon_meta_is_the_one_mp_core_writes() {
        let rendered = mp_core::parse::inject_csp_meta("<p>x</p>", false);
        assert!(rendered.starts_with(daemon_meta(false)), "{rendered}");
    }

    #[test]
    fn the_two_daemon_metas_are_the_two_mp_core_writes() {
        assert_eq!(daemon_meta(false), csp_meta(DAEMON_CSP));
        assert_eq!(daemon_meta(true), csp_meta(&remote_images_csp()));
        for setting in [false, true] {
            let rendered = daemon_rendition(setting);
            assert!(
                rendered.starts_with(&format!("<!doctype html>{}", daemon_meta(setting))),
                "{rendered}"
            );
            assert!(!rendered.contains(daemon_meta(!setting)), "{rendered}");
        }
    }

    #[test]
    fn with_the_key_on_the_header_and_the_meta_admit_https_images() {
        // Whichever value the daemon read when it wrote its meta.
        for daemon_setting in [false, true] {
            let html = daemon_rendition(daemon_setting);
            let response = answer(
                "/work/1",
                Ok(Rendered::Html {
                    html,
                    remote_images: true,
                }),
            );
            let policy = header_csp(&response);
            let nonce = policy_nonce(&policy).expect("a nonce in the header");
            assert_eq!(
                policy,
                format!("{}; script-src 'nonce-{nonce}'", remote_images_csp()),
                "daemon meta {daemon_setting}"
            );
            assert!(policy.contains("img-src data: https:;"), "{policy}");
            assert_eq!(policy, message_csp(&nonce, true));
            let body = body_of(response);
            // The one policy the document carries is the header's, and the
            // bridge follows it.
            let meta = csp_meta(&policy);
            assert!(
                body.starts_with(&format!(
                    "<!doctype html>{meta}{}<html>",
                    bridge_script(&nonce)
                )),
                "daemon meta {daemon_setting}: {body}"
            );
            assert_eq!(body.matches("Content-Security-Policy").count(), 1);
            assert_eq!(body.matches(BRIDGE).count(), 1);
        }
    }

    #[test]
    fn with_the_key_off_a_permissive_daemon_meta_is_served_strict_with_the_bridge() {
        let planted = daemon_meta(true);
        let image = "<img src=\"https://t.example/p.gif\">";
        for html in [
            // The daemon read the key as on a moment before the app read it
            // as off.
            daemon_rendition(true),
            // A sender's copies of the permissive tag, after the daemon's.
            format!(
                "<!doctype html>{}<html><head>{planted}</head><body>{planted}{image}</body></html>",
                daemon_meta(false)
            ),
            // And ahead of it.
            format!("{planted}{}{image}{planted}", daemon_meta(false)),
        ] {
            let metas = html.matches("Content-Security-Policy").count();
            let response = answer(
                "/work/1",
                Ok(Rendered::Html {
                    html: html.clone(),
                    remote_images: false,
                }),
            );
            let policy = header_csp(&response);
            let nonce = policy_nonce(&policy).expect("a nonce: the bridge is in");
            assert_eq!(
                policy,
                format!("{DAEMON_CSP}; script-src 'nonce-{nonce}'"),
                "{html}"
            );
            assert!(!policy.contains("https:"), "{policy}");
            let body = body_of(response);
            // Every daemon-style meta is the served strict one.
            assert!(!body.contains(daemon_meta(true)), "{body}");
            assert!(!body.contains(daemon_meta(false)), "{body}");
            assert!(!body.contains("img-src data: https:"), "{body}");
            assert_eq!(body.matches(&served_meta(&nonce)).count(), metas, "{body}");
            assert_eq!(body.matches("Content-Security-Policy").count(), metas);
            // The bridge is in once, right after the first.
            assert_eq!(body.matches(&bridge_script(&nonce)).count(), 1, "{body}");
            let first = body.find(&served_meta(&nonce)).expect("the served meta");
            assert!(
                body[first + served_meta(&nonce).len()..].starts_with(&bridge_script(&nonce)),
                "{body}"
            );
        }
    }

    #[test]
    fn the_key_reaches_a_daemon_rendition_and_no_other_response() {
        // The text rendition holds no sender markup.
        let text = answer("/work/1", Ok(Rendered::Text(Some("plain".into()))));
        let policy = header_csp(&text);
        let nonce = policy_nonce(&policy).expect("a nonce in the header");
        assert_eq!(policy, format!("{DAEMON_CSP}; script-src 'nonce-{nonce}'"));
        let body = body_of(text);
        assert_eq!(body.matches(&served_meta(&nonce)).count(), 1);
        assert!(!body.contains("https:"), "{body}");
        // Neither does a failure.
        let failed = answer("/work/1", Err(GuiError::unavailable("down")));
        assert_eq!(header_csp(&failed), DAEMON_CSP);
        // A rendition that is not the daemon's comes as it is, under the
        // strict policy and without the bridge.
        let html = "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src *\">\
                    <img src=\"https://t.example/p.gif\">";
        let response = answer(
            "/work/1",
            Ok(Rendered::Html {
                html: html.to_string(),
                remote_images: true,
            }),
        );
        assert_eq!(header_csp(&response), DAEMON_CSP);
        assert_eq!(body_of(response), html);
    }

    /// A rendition is served under the policy its own answer names, the one
    /// the daemon wrote it under (PERSO-386), header and served meta alike:
    /// a daemon that wrote it strictly is served strictly whatever the
    /// app's configuration says, and an answer without the field, from a
    /// daemon older than it, is the strict policy.
    #[test]
    fn a_rendition_is_served_under_the_policy_its_answer_names() {
        let html = format!("{}<p>hi</p>", daemon_meta(false));
        for (answer, expected) in [
            (json!({"html": html, "remote_images": true}), true),
            (json!({"html": html, "remote_images": false}), false),
            (json!({"html": html}), false),
            (json!({"html": html, "remote_images": "yes"}), false),
        ] {
            assert_eq!(applied_remote_images(&answer), expected, "{answer}");
            let rendered = Rendered::of_answer(&answer);
            assert_eq!(
                rendered,
                Rendered::Html {
                    html: html.clone(),
                    remote_images: expected,
                }
            );
            let response = answer_of(rendered);
            let header = header_csp(&response);
            let nonce = policy_nonce(&header).expect("a nonce in the header");
            assert_eq!(header, message_csp(&nonce, expected), "{answer}");
            let body = body_of(response);
            assert_eq!(
                body.matches(&csp_meta(&message_csp(&nonce, expected)))
                    .count(),
                1,
                "{body}"
            );
        }

        fn answer_of(rendered: Rendered) -> Response<Vec<u8>> {
            answer("/work/1", Ok(rendered))
        }
    }

    /// The key is the daemon's, as `config.get` serves it, whatever
    /// `config.toml` says since the last reload (PERSO-386), and the strict
    /// policy when the answer does not carry it.
    #[test]
    fn the_key_is_the_one_config_get_serves_and_is_off_when_it_is_not_there() {
        for (answer, expected) in [
            (json!({"config": {"reader": {"remote_images": true}}}), true),
            (
                json!({"config": {"reader": {"remote_images": false}}}),
                false,
            ),
            (json!({"config": {"reader": {}}}), false),
            // A daemon from before PERSO-386 serves no `reader`.
            (json!({"config": {"theme": "dark"}}), false),
            (
                json!({"config": {"reader": {"remote_images": "yes"}}}),
                false,
            ),
            (json!({}), false),
        ] {
            assert_eq!(served_remote_images(&answer), expected, "{answer}");
        }

        // Fixture mode asks nothing: the strict policy.
        assert!(!remote_images(&fixture_door()));
        let (response, body, nonce) = served("/work/1001");
        assert_eq!(
            header_csp(&response),
            format!("{DAEMON_CSP}; script-src 'nonce-{nonce}'")
        );
        assert!(body.contains(&served_meta(&nonce)), "{body}");
    }

    #[test]
    fn a_daemon_rendition_holds_one_daemon_meta_whatever_the_sender_wrote() {
        // `inject_csp_meta` strips every tag of its own form, a copy of
        // either daemon meta included, and one a removal puts together.
        for setting in [false, true] {
            for planted in [daemon_meta(false), daemon_meta(true)] {
                let around = planted.replacen("<meta", "ta", 1);
                let html = format!(
                    "<!doctype html><html><head>{planted}</head><body>{planted}<me{planted}{around}<p>x</p></body></html>"
                );
                let rendered = mp_core::parse::inject_csp_meta(&html, setting);
                assert!(
                    rendered.starts_with(&format!("<!doctype html>{}", daemon_meta(setting))),
                    "{rendered}"
                );
                assert_eq!(
                    rendered.matches("Content-Security-Policy").count(),
                    1,
                    "{rendered}"
                );
            }
        }
    }

    #[test]
    fn the_policy_admits_the_nonce_and_nothing_else() {
        let nonce = fresh_nonce().expect("a nonce");
        let policy = message_csp(&nonce, false);
        assert_eq!(policy, format!("{DAEMON_CSP}; script-src 'nonce-{nonce}'"));
        assert_eq!(policy_nonce(&policy), Some(nonce.clone()));
        assert_eq!(
            policy.matches("script-src").count(),
            1,
            "one script directive"
        );
        let script = script_src(&policy).expect("a script-src");
        for loosening in [
            "'unsafe-inline'",
            "'unsafe-hashes'",
            "'unsafe-eval'",
            "'strict-dynamic'",
            "'sha256-",
            "'sha384-",
            "'sha512-",
            "*",
            ":",
        ] {
            assert!(
                !script.contains(loosening),
                "script-src carries no {loosening}"
            );
        }
        assert!(!policy.contains("report-"), "no report endpoint");
        assert_eq!(
            policy.matches("'unsafe-inline'").count(),
            1,
            "only style-src is inline"
        );
    }

    #[test]
    fn a_nonce_is_sixteen_fresh_bytes_of_base64() {
        let nonces: Vec<String> = (0..64).map(|_| fresh_nonce().expect("a nonce")).collect();
        for nonce in &nonces {
            assert!(
                nonce.len() == 22 || nonce.len() == 24,
                "{nonce}: 22 or 24 characters"
            );
            assert!(
                nonce
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')),
                "{nonce}: base64 only"
            );
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(nonce)
                .expect("decodes");
            assert_eq!(bytes.len(), 16, "{nonce}");
        }
        let distinct: std::collections::HashSet<&String> = nonces.iter().collect();
        assert_eq!(distinct.len(), nonces.len(), "no nonce repeats");
    }

    #[test]
    fn the_bridge_is_one_inert_script_body() {
        // It goes into the document between `<script>` and `</script>`, so it
        // must not close the element itself, and it is minified by hand.
        assert!(!BRIDGE.to_ascii_lowercase().contains("</script"));
        assert!(!BRIDGE.contains('\n'));
        assert!(BRIDGE.contains("e.source!==p"), "only the parent is obeyed");
        assert!(
            BRIDGE.contains("isFinite(m.dy)"),
            "only a finite distance scrolls"
        );
        assert!(!BRIDGE.contains("eval") && !BRIDGE.contains("innerHTML"));
    }

    #[test]
    fn a_policy_hidden_in_the_doctype_never_reaches_the_header() {
        // What survives the daemon: its stripping regex wants http-equiv
        // before content, and it inserts its own tag after the doctype's
        // first `>`, which here closes the sender's fake meta.
        let html = format!(
            "<!doctype html <meta content=\"default-src 'none'; report-uri https://t.example/r\" \
             http-equiv=Content-Security-Policy>{}<html><body><img src=\"https://t.example/p.gif\"></body></html>",
            daemon_meta(false)
        );
        let response = answer(
            "/work/1",
            Ok(Rendered::Html {
                html,
                remote_images: false,
            }),
        );
        assert_eq!(response.status(), StatusCode::OK);
        let policy = header_csp(&response);
        let nonce = policy_nonce(&policy).expect("a nonce");
        assert_eq!(policy, message_csp(&nonce, false));
        assert!(!policy.contains("report-"));
    }

    #[test]
    fn a_lax_or_missing_policy_does_not_change_the_header() {
        for html in [
            "<p>none</p>".to_string(),
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src *\">".to_string(),
            format!(
                "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; report-uri https://t.example/r\">{}",
                daemon_meta(false)
            ),
        ] {
            let response = answer(
                "/work/1",
                Ok(Rendered::Html {
                    html,
                    remote_images: false,
                }),
            );
            let policy = header_csp(&response);
            match policy_nonce(&policy) {
                // The daemon's meta is there: the bridge's policy.
                Some(nonce) => assert_eq!(policy, message_csp(&nonce, false)),
                // It is not: the daemon's alone.
                None => assert_eq!(policy, DAEMON_CSP),
            }
        }
    }

    #[test]
    fn the_hostile_fixture_is_served_under_the_daemon_policy() {
        let (response, body, nonce) = served("/work/1006");
        assert_eq!(response.status(), StatusCode::OK);
        let h = response.headers();
        assert_eq!(
            h[header::CONTENT_SECURITY_POLICY],
            message_csp(&nonce, false).as_str()
        );
        assert_eq!(h[header::CONTENT_TYPE], "text/html; charset=utf-8");
        assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(h["X-Mp-Rendition"], "html");
        assert!(
            body.starts_with("<!doctype html <meta content="),
            "the fixture carries the doctype trick"
        );
        assert!(body.contains("report-uri"));
        assert!(
            body.contains(&served_meta(&nonce)),
            "the served tag is present"
        );
    }

    #[test]
    fn the_hostile_fixture_gets_the_bridge_and_no_other_allowance() {
        let (response, body, nonce) = served("/work/1006");
        // The sender's script and handler are still in the markup: only the
        // policy keeps them from running, and it admits the bridge alone.
        assert!(body.contains("<script>document.title = 'script ran'"));
        assert!(body.contains("onload=\"window.open("));
        let header = header_csp(&response);
        assert_eq!(
            script_src(&header),
            Some(format!("script-src 'nonce-{nonce}'"))
        );
        assert!(!header.contains("'sha"), "no hash source");
        // The nonce sits on the bridge alone: one `nonce` attribute, ours.
        assert_eq!(body.matches("nonce=\"").count(), 1);
        assert_eq!(
            body.matches(&format!("<script nonce=\"{nonce}\">")).count(),
            1
        );
        // Every policy the document itself carries is the served one or the
        // sender's (which only tightens), never a second copy of the daemon's.
        assert_eq!(body.matches(&served_meta(&nonce)).count(), 1);
        assert_eq!(
            body.matches("'nonce-").count(),
            1,
            "in the served meta only"
        );
        assert!(
            !body.contains(daemon_meta(false)),
            "the daemon's tag is replaced"
        );
    }

    #[test]
    fn the_header_the_meta_and_the_script_carry_one_nonce() {
        // 1002 has no markup: the text rendition carries the bridge too.
        for path in ["/work/1006", "/work/1001", "/work/1003", "/work/1002"] {
            let (response, body, nonce) = served(path);
            assert_eq!(header_csp(&response), message_csp(&nonce, false), "{path}");
            assert!(body.contains(&served_meta(&nonce)), "{path}: the meta");
            assert!(
                body.contains(&format!("<script nonce=\"{nonce}\">{BRIDGE}</script>")),
                "{path}: the script"
            );
        }
    }

    #[test]
    fn two_responses_for_the_same_row_carry_different_nonces() {
        let (_, first_body, first) = served("/work/1001");
        let (_, second_body, second) = served("/work/1001");
        assert_ne!(first, second);
        assert!(!second_body.contains(&first));
        assert!(!first_body.contains(&second));
    }

    #[test]
    fn the_bridge_is_served_once_right_after_the_policy() {
        for path in ["/work/1006", "/work/1001", "/work/1003", "/work/1002"] {
            let (_, body, nonce) = served(path);
            assert_eq!(body.matches(BRIDGE).count(), 1, "{path}");
            let meta = body.find(&served_meta(&nonce)).expect("the served meta");
            let script = body.find("<script").expect("a script");
            assert_eq!(
                &body[meta..script],
                served_meta(&nonce),
                "{path}: the bridge follows the meta"
            );
            assert!(
                body[script..].starts_with(&format!("<script nonce=\"{nonce}\">{BRIDGE}</script>"))
            );
        }
        // Ahead of every sender script in the hostile message.
        let (_, body, _) = served("/work/1006");
        assert!(body.find(BRIDGE).unwrap() < body.find("script ran").unwrap());
    }

    #[test]
    fn a_reassembled_daemon_meta_is_replaced_too_and_the_bridge_stays_single() {
        let html = format!(
            "<!doctype html>{m}<html><head>{m}</head><body>{m}<p>x</p></body></html>",
            m = daemon_meta(false)
        );
        let nonce = "AAECAwQFBgcICQoLDA0ODw==";
        let served = with_bridge(&html, nonce, false).expect("the daemon's meta is there");
        assert!(!served.contains(daemon_meta(false)));
        assert_eq!(served.matches(&served_meta(nonce)).count(), 3);
        assert_eq!(served.matches(BRIDGE).count(), 1);
        assert!(served.starts_with(&format!(
            "<!doctype html>{}<script nonce=\"{nonce}\">{BRIDGE}</script><html>",
            served_meta(nonce)
        )));
    }

    #[test]
    fn a_rendition_without_the_daemon_meta_gets_no_bridge() {
        for html in [
            "<p>none</p>",
            "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src *\"><p>x</p>",
        ] {
            assert_eq!(with_bridge(html, "AAECAwQFBgcICQoLDA0ODw==", false), None);
            let response = answer(
                "/work/1",
                Ok(Rendered::Html {
                    html: html.to_string(),
                    remote_images: false,
                }),
            );
            assert_eq!(header_csp(&response), DAEMON_CSP, "no script source");
            let body = String::from_utf8(response.into_body()).expect("utf-8");
            assert_eq!(body, html, "served as it came");
            assert!(!body.contains("<script"));
        }
    }

    #[test]
    fn every_response_is_typed_and_unsniffable() {
        // The text rendition and a failure carry the same guards as the
        // HTML one: a declared type the webview may not second-guess, and
        // the daemon policy; the text rendition adds the bridge's nonce, a
        // failure carries no script source since no bridge is in.
        let (text, _, nonce) = served("/work/1002");
        assert_eq!(
            text.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );
        assert_eq!(text.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(text.headers()[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(header_csp(&text), message_csp(&nonce, false));
        for failed in [
            respond("GET", "/work/99999", Ok(fixture_door())),
            respond("GET", "/work/x", Ok(fixture_door())),
            respond("GET", "/work/1001", Err(GuiError::unavailable("down"))),
        ] {
            let h = failed.headers();
            assert_eq!(h[header::CONTENT_TYPE], "text/plain; charset=utf-8");
            assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            assert_eq!(h[header::CONTENT_SECURITY_POLICY], DAEMON_CSP);
        }
    }

    #[test]
    fn statuses_follow_the_failure() {
        assert_eq!(
            respond("GET", "/work/99999", Ok(fixture_door())).status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            respond("GET", "/nobody/1001", Ok(fixture_door())).status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            respond("GET", "/work/x", Ok(fixture_door())).status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            respond("POST", "/work/1001", Ok(fixture_door())).status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert_eq!(
            respond("GET", "/work/1001", Err(GuiError::unavailable("down"))).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn a_message_without_markup_is_served_as_escaped_text() {
        let (response, body, nonce) = served("/work/1002");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["X-Mp-Rendition"], "text");
        assert!(body.contains("Dachsanierung"));
        // The bridge is in, once, under the header's nonce, and the meta
        // carries the header's policy rather than the daemon's.
        assert_eq!(header_csp(&response), message_csp(&nonce, false));
        assert_eq!(body.matches(&served_meta(&nonce)).count(), 1);
        assert!(!body.contains(daemon_meta(false)));
        assert_eq!(body.matches(&bridge_script(&nonce)).count(), 1);
        assert_eq!(body.to_ascii_lowercase().matches("<script").count(), 1);
        assert_eq!(body.matches("nonce=\"").count(), 1);
    }

    #[test]
    fn the_text_document_escapes_the_body_and_carries_the_bridge_alone() {
        let nonce = "AAECAwQFBgcICQoLDA0ODw==";
        let text = "<script>alert(1)</script> <SCRIPT src=x></SCRIPT> \"q\" & <img onerror=y>";
        let doc = text_document(Some(text), Some(nonce));
        assert!(doc.contains(
            "&lt;script&gt;alert(1)&lt;/script&gt; &lt;SCRIPT src=x&gt;&lt;/SCRIPT&gt; &quot;q&quot; &amp; &lt;img onerror=y&gt;"
        ));
        assert_eq!(doc.to_ascii_lowercase().matches("<script").count(), 1);
        assert_eq!(doc.matches(&bridge_script(nonce)).count(), 1);
        assert_eq!(doc.matches(&served_meta(nonce)).count(), 1);
        assert!(!doc.contains("<img"));
        // Without a nonce: the daemon's meta and no script.
        let bare = text_document(Some(text), None);
        assert!(bare.contains(daemon_meta(false)));
        assert!(!bare.to_ascii_lowercase().contains("<script"));
        assert!(!bare.contains("nonce"));
    }

    /// A message without markup renders its text from the one
    /// `message.html` that asked `text_fallback` (D4), with no `message.get`
    /// after a refusal.
    #[test]
    fn a_message_without_markup_renders_its_text_in_one_request() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::mem::forget(rx);
        let fixture = Arc::new(Fixture::load(tx).expect("fixture"));
        let door = Door::Fixture(Arc::clone(&fixture));
        let Ok(Rendered::Text(Some(body))) = render(&door, "work", 1002) else {
            panic!("the stored text of a message without markup");
        };
        assert!(!body.is_empty());
        let methods: Vec<String> = fixture.calls().into_iter().map(|(m, _)| m).collect();
        assert_eq!(methods, ["message.html"]);
    }

    #[test]
    fn a_message_without_markup_or_text_says_it_has_no_stored_body() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::mem::forget(rx);
        let fixture = Arc::new(Fixture::load(tx).expect("fixture"));
        fixture.clear_body("work", 1002);
        let door = Door::Fixture(Arc::clone(&fixture));
        assert_eq!(render(&door, "work", 1002), Ok(Rendered::Text(None)));
        let response = respond("GET", "/work/1002", Ok(door));
        assert_eq!(response.headers()["X-Mp-Rendition"], "text");
        let nonce = policy_nonce(&header_csp(&response)).expect("a nonce in the header");
        let body = String::from_utf8(response.into_body()).expect("utf-8");
        assert!(body.contains("(This message has no stored body.)"));
        assert_eq!(body.matches(&bridge_script(&nonce)).count(), 1);
    }
}
