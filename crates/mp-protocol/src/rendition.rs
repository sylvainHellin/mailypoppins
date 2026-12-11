//! `message.html`: the browser rendition of one message, inline in the answer.
//!
//! `message.materialise_html` writes the rendition into a handle directory and
//! answers a path, which is what a client handing a `file://` URL to a browser
//! needs. A webview wants the same string without a file and without a lease
//! to release, so this method answers the string itself.
//!
//! The string is the file's bytes: the daemon builds both from one function,
//! so the charset, the `Content-Security-Policy` meta tag and the `cid:` images
//! inlined as `data:` URIs are the same in both, byte for byte.
//!
//! A rendition over [`MAX_INLINE_HTML_BYTES`] is refused with
//! `frame_too_large` (`-32004`) and an [`InlineHtmlRefusal`] as its `data`,
//! whose `fallback` names [`HTML_FALLBACK_METHOD`]: the answer would not fit
//! the frame a client should be made to hold, and the file path serves it.

use serde::{Deserialize, Serialize};

/// The method name.
pub const METHOD_MESSAGE_HTML: &str = "message.html";

/// The method a refused inline rendition falls back to, which writes the same
/// bytes into a file.
pub const HTML_FALLBACK_METHOD: &str = "message.materialise_html";

/// The largest rendition `message.html` answers inline: 8 MiB of HTML.
///
/// Half of [`crate::MAX_RESPONSE_BYTES`], so the JSON escaping of a rendition
/// that is mostly quotes still fits one frame in the ordinary case, and a
/// webview is never asked to hold a 16 MiB string for one message. Above it the
/// client asks [`HTML_FALLBACK_METHOD`] for a file instead.
pub const MAX_INLINE_HTML_BYTES: usize = 8 << 20;

/// The params of `message.html`, which address a message exactly as
/// `message.get` does: exactly one of `row_id`, `id` and `selector`, with
/// `mailbox` narrowing a selector.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MessageHtmlParams {
    /// The account the message is in.
    pub account: String,
    /// `messages.id`, the `id` a `message.list` row carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_id: Option<i64>,
    /// `"<mailbox>/<uid>"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The selector grammar a user types.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    /// Narrows a `selector`, as `mp mail show --mailbox` does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<String>,
    /// Asks a message with no markup for its text rather than the `-32602`
    /// refusal: the answer then carries [`MessageHtml::text`], so a reader
    /// opens a plain message in one request rather than two (D4). A daemon
    /// older than the key ignores it and refuses as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub text_fallback: bool,
    /// With `text_fallback`, the cap on that text in bytes, as `message.get`'s
    /// `body_limit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_limit: Option<u64>,
}

/// The `result` of `message.html`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MessageHtml {
    /// The account, echoed.
    pub account: String,
    /// The row the address resolved to, so a caller that sent a selector
    /// learns which row it rendered.
    pub row_id: i64,
    /// The rendition, byte-identical to the file `message.materialise_html`
    /// writes for the same row.
    pub html: String,
    /// The UTF-8 length of `html`, which is the `bytes` the file path reports
    /// for the same rendition.
    pub bytes: u64,
    /// `[reader] remote_images` as the daemon applied it to this rendition,
    /// read from the same configuration snapshot (PERSO-386): true when the
    /// `Content-Security-Policy` meta tag lets images load over `https:`.
    /// A client that serves `html` under a policy header of its own takes
    /// this value rather than asking `config.get` in a second call, which a
    /// `config.reload` could answer differently. A daemon older than the
    /// field sends none, which decodes as false, the strict policy.
    #[serde(default)]
    pub remote_images: bool,
    /// The text of a message with no markup, present only when the request
    /// asked `text_fallback`; `html` is then empty and `bytes` 0 (D4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<MessageHtmlText>,
}

/// The text `message.html` answers for a message with no markup under
/// `text_fallback`: the body keys of `message.get`'s answer, meaning what
/// they mean there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MessageHtmlText {
    /// The text a reader shows, `null` when the message has none or the
    /// daemon does not hold it.
    pub body: Option<String>,
    /// Whether `body_limit` cut `body`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub body_truncated: bool,
    /// The daemon's sentence for a body it is fetching from the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_pending: Option<String>,
    /// The daemon's sentence for a body it could not get back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_unavailable: Option<String>,
}

/// The `data` of the `frame_too_large` refusal a rendition over
/// [`MAX_INLINE_HTML_BYTES`] draws.
///
/// `limit` and `seen` are the pair every `frame_too_large` carries; `fallback`
/// is what distinguishes this one from a frame the transport refused, and names
/// the method that serves the same rendition as a file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct InlineHtmlRefusal {
    /// The inline limit, [`MAX_INLINE_HTML_BYTES`].
    pub limit: u64,
    /// The rendition's length in bytes.
    pub seen: u64,
    /// [`HTML_FALLBACK_METHOD`].
    pub fallback: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The committed request fixture decodes into the typed params, and the
    /// params serialise without the addresses they did not use.
    #[test]
    fn the_committed_request_fixture_decodes_whole() {
        let raw = include_str!("../fixtures/message.html.request.json");
        let request: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        assert_eq!(request["method"], json!(METHOD_MESSAGE_HTML));
        let params: MessageHtmlParams =
            serde_json::from_value(request["params"].clone()).expect("the params decode");
        assert_eq!(params.account, "work");
        assert_eq!(params.row_id, Some(3141));
        assert_eq!(params.id, None);
        assert_eq!(
            serde_json::to_value(&params).expect("serialises"),
            request["params"],
            "an unused address is absent rather than null"
        );
    }

    /// The committed response fixture decodes, and `bytes` is the length of
    /// the string it travels beside.
    #[test]
    fn the_committed_response_fixture_decodes_whole() {
        let raw = include_str!("../fixtures/message.html.response.json");
        let response: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let html: MessageHtml =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");
        assert_eq!(html.row_id, 3141);
        assert_eq!(html.bytes, html.html.len() as u64);
        assert!(html
            .html
            .starts_with("<meta http-equiv=\"Content-Security-Policy\""));
    }

    /// The committed refusal fixture is `frame_too_large` with the fallback
    /// named in its `data`.
    #[test]
    fn the_committed_refusal_fixture_names_the_file_path() {
        let raw = include_str!("../fixtures/error.message_html_too_large.json");
        let response: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        assert_eq!(
            response["error"]["code"],
            json!(crate::ErrorCode::FrameTooLarge.code())
        );
        let refusal: InlineHtmlRefusal =
            serde_json::from_value(response["error"]["data"].clone()).expect("the data decodes");
        assert_eq!(refusal.limit, MAX_INLINE_HTML_BYTES as u64);
        assert!(refusal.seen > refusal.limit);
        assert_eq!(refusal.fallback, HTML_FALLBACK_METHOD);
    }

    /// `text_fallback` and `body_limit` travel only when set, so a request
    /// that does not use them is the one an older daemon reads; an answer
    /// with no `text`, an older daemon's, decodes as a rendition (D4).
    #[test]
    fn the_text_fallback_keys_travel_only_when_set() {
        let plain = MessageHtmlParams {
            account: "work".to_string(),
            row_id: Some(1),
            ..MessageHtmlParams::default()
        };
        assert_eq!(
            serde_json::to_value(&plain).expect("serialises"),
            json!({"account": "work", "row_id": 1})
        );
        let asked = MessageHtmlParams {
            text_fallback: true,
            body_limit: Some(4096),
            ..plain
        };
        assert_eq!(
            serde_json::to_value(&asked).expect("serialises"),
            json!({"account": "work", "row_id": 1, "text_fallback": true, "body_limit": 4096})
        );
        let raw = include_str!("../fixtures/message.html.response.json");
        let response: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let html: MessageHtml =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");
        assert_eq!(html.text, None);
        let text: MessageHtml = serde_json::from_value(json!({
            "account": "work", "row_id": 1, "html": "", "bytes": 0,
            "text": {"body": "head", "body_truncated": true}
        }))
        .expect("a text answer decodes");
        let text = text.text.expect("the text");
        assert_eq!(text.body.as_deref(), Some("head"));
        assert!(text.body_truncated);
    }

    /// The inline limit leaves the frame room for the escaping.
    #[test]
    fn the_inline_limit_is_half_the_response_cap() {
        assert_eq!(MAX_INLINE_HTML_BYTES * 2, crate::MAX_RESPONSE_BYTES);
    }
}
