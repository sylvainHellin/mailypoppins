//! The capped preview body over the daemon's real `message.get` (T1).
//!
//! The TUI's preview pane asks `message.get` for at most
//! `body_limit` bytes of a body, so a cursor move onto a 10 MiB message moves
//! a pane's worth of text rather than the whole of it. These tests pin the
//! daemon's half on a store the ingest path seeded: the cut ends on a line or,
//! failing that, on a character, never inside one; an HTML-only multipart
//! message is cut in its flattened text, never in markup; `body_truncated`
//! says a body was cut and is absent otherwise; and a call without the
//! parameter, which is every older client and the reader view, gets the
//! whole body.

use serde_json::{json, Value};

use crate::ingest::{ingest_message, IngestInput};
use crate::parse::FetchedEmail;
use crate::store::BlobStore;
use crate::tui::session::Session;

use super::daemon::TestDaemon;

/// A data root with one ingested message, and a session on a daemon over it.
/// The root is dropped last, after the session's daemon.
struct Seeded {
    session: Session,
    row_id: i64,
    _dir: crate::config::test_env::TestDataDir,
}

fn seeded(email: &FetchedEmail, raw: Option<&[u8]>) -> Seeded {
    let dir = crate::config::test_env::TestDataDir::new();
    let store = crate::store::Store::open(crate::config::store_path("alice")).unwrap();
    let blobs = BlobStore::for_account("alice");
    let outcome = ingest_message(
        &store,
        &blobs,
        &IngestInput {
            account: "alice",
            mailbox: "inbox",
            uid: 1,
            email,
            raw,
        },
    )
    .unwrap();
    drop(store);
    let row_id = outcome.row_id;
    Seeded {
        session: TestDaemon::new(&["alice"]).session(),
        row_id,
        _dir: dir,
    }
}

fn plain(body: &str) -> FetchedEmail {
    FetchedEmail {
        from: "Sender <s@example.com>".into(),
        to: "me@example.com".into(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: "long".into(),
        date: "Mon, 01 Jan 2024 09:00:00 +0000".into(),
        body_text: body.to_string(),
        html_body: None,
        has_attachments: false,
        server_has_attachments: None,
        message_id: Some("<long@example.com>".into()),
        attachments: Vec::new(),
        flags: crate::types::MessageFlags::seen(true),
        calendar_ics: None,
        event: None,
    }
}

fn get(seeded: &Seeded, extra: Value) -> Value {
    let mut params = json!({"account": "alice", "row_id": seeded.row_id, "body": true});
    for (key, value) in extra.as_object().unwrap() {
        params[key] = value.clone();
    }
    seeded
        .session
        .call("message.get", params)
        .expect("message.get answers")
}

/// Lines of mixed one-, two-, three- and four-byte characters, well over the
/// limit: the cut ends after a whole line, is a prefix of the whole body and
/// says it was cut; the uncapped call is the whole body and says nothing.
#[test]
fn a_capped_get_ends_after_a_whole_line_and_says_it_was_cut() {
    let line = "Grüße aus München, 東京 und 🦀 — line\n";
    let body = line.repeat(2_000);
    let seeded = seeded(&plain(&body), None);

    let whole = get(&seeded, json!({}));
    let whole_body = whole["body"].as_str().expect("a body");
    assert_eq!(whole_body, body);
    assert!(
        whole.get("body_truncated").is_none(),
        "an uncapped answer carries no marker: {}",
        whole.get("body_truncated").unwrap_or(&Value::Null)
    );

    let capped = get(&seeded, json!({"body_limit": 4_096}));
    let cut = capped["body"].as_str().expect("a capped body");
    assert!(cut.len() <= 4_096, "{} bytes", cut.len());
    assert!(cut.len() >= 2_048, "the cut keeps most of the limit");
    assert!(body.starts_with(cut), "the cut is a prefix of the body");
    assert!(cut.ends_with('\n'), "the cut ends after a whole line");
    assert_eq!(capped["body_truncated"], json!(true));
}

/// A body under the limit is answered whole and unmarked.
#[test]
fn a_body_under_the_limit_is_whole_and_unmarked() {
    let seeded = seeded(&plain("short and sweet\n"), None);
    let answer = get(&seeded, json!({"body_limit": 4_096}));
    assert_eq!(answer["body"].as_str(), Some("short and sweet\n"));
    assert!(answer.get("body_truncated").is_none(), "{answer}");
}

/// A `null` limit is no limit: the body is whole and unmarked.
#[test]
fn a_null_body_limit_reads_the_whole_body() {
    let body = "a line well over the limit\n".repeat(1_000);
    let seeded = seeded(&plain(&body), None);
    let answer = get(&seeded, json!({"body_limit": null}));
    assert_eq!(answer["body"].as_str(), Some(body.as_str()));
    assert!(answer.get("body_truncated").is_none(), "{answer}");
}

/// One unbroken line of two-byte characters: no newline to fall back to, so
/// the cut steps back to a character boundary under an odd limit.
#[test]
fn a_capped_get_with_no_newline_cuts_on_a_character() {
    let body = "é".repeat(5_000);
    let seeded = seeded(&plain(&body), None);
    let answer = get(&seeded, json!({"body_limit": 1_001}));
    let cut = answer["body"].as_str().expect("a capped body");
    assert_eq!(cut.len(), 1_000);
    assert!(cut.chars().all(|c| c == 'é'));
    assert_eq!(answer["body_truncated"], json!(true));
}

/// An HTML-only multipart message, ingested from its raw RFC822 as a sync
/// stores it: the capped body is the flattened text, cut, with no markup.
#[test]
fn a_capped_html_multipart_message_reads_as_text() {
    let paragraph = "<p>Der Bericht für das Quartal folgt — 東京 ✓</p>\r\n";
    let raw = format!(
        "From: Sender <s@example.com>\r\n\
         To: me@example.com\r\n\
         Subject: html\r\n\
         Date: Mon, 01 Jan 2024 09:00:00 +0000\r\n\
         Message-ID: <html@example.com>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"b\"\r\n\
         \r\n\
         --b\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         Content-Transfer-Encoding: 8bit\r\n\
         \r\n\
         <html><body>{}</body></html>\r\n\
         --b--\r\n",
        paragraph.repeat(400)
    );
    let email =
        crate::parse::parse_rfc822_to_fetched_email(raw.as_bytes()).expect("the message parses");
    let seeded = seeded(&email, Some(raw.as_bytes()));

    let answer = get(&seeded, json!({"body_limit": 2_000}));
    let cut = answer["body"].as_str().expect("a capped body");
    assert!(cut.len() <= 2_000, "{} bytes", cut.len());
    assert!(cut.contains("Der Bericht für das Quartal folgt"), "{cut}");
    assert!(!cut.contains('<'), "no markup reaches the preview: {cut}");
    assert_eq!(answer["body_truncated"], json!(true));
}

/// `body_limit` is a byte count: anything else is the caller's mistake.
#[test]
fn a_body_limit_that_is_not_a_count_is_refused() {
    let seeded = seeded(&plain("text\n"), None);
    for bad in [json!("4096"), json!(-1), json!(1.5)] {
        let params = json!({"account": "alice", "row_id": seeded.row_id, "body_limit": bad});
        let refused = seeded
            .session
            .call("message.get", params)
            .expect_err("a malformed limit is refused");
        assert!(format!("{refused:#}").contains("body_limit"), "{refused:#}");
    }
}
