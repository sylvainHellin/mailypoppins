//! The in-list filter and select all on the daemon, over a real socket (D3c).
//!
//! `message.list_window` takes a `filter {text, flagged, noted}` and answers
//! `filtered_total`; `message.window_ids` answers the ids of every message the
//! same filter keeps. These rows pin, against a daemon process started the way
//! every slice starts one, on a mailbox of 5,000 messages:
//!
//! - the ids are the `message.list` rows the shared rule
//!   ([`mp_core::list_filter::row_matches`], the flag, the note) keeps, in
//!   order, for text, flagged, noted and their combinations, with a non-ASCII
//!   text and LIKE's wildcards read as plain characters;
//! - `filtered_total` is their count, and a filtered window is the run of them
//!   at its `position`, its cursors walking exactly them;
//! - without a filter the window answer is the one it was before the filter
//!   existed, member for member and byte for byte;
//! - a malformed filter is refused with `-32602`;
//! - the handshake lists `message.window_ids`.

mod support;

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_core::list_filter::{needle, row_matches};
use mp_protocol::listing::{
    MessageListWindow, MessageListing, MessageWindowIds, METHOD_MESSAGE_LIST_WINDOW,
    METHOD_MESSAGE_WINDOW_IDS,
};

use mailypoppins::ingest::{ingest_message, IngestInput};
use mailypoppins::store::{BlobStore, Store};

use support::parity::{socket_path, DaemonFixture};
use support::read_fixture as fixture;

const DEADLINE: Duration = Duration::from_secs(60);

/// The messages [`seed`] adds to `alpha`'s inbox.
const ROWS: usize = 5000;

/// `2024-01-01T00:00:00Z`, the first row's date.
const EPOCH: i64 = 1_704_067_200;

/// `-32602`.
const INVALID_PARAMS: i32 = -32602;

struct Slice {
    /// Held for its `Drop`, which stops the daemon before the directory goes.
    #[allow(dead_code)]
    daemon: DaemonFixture,
    tmp: TempDir,
}

impl Slice {
    fn start() -> Slice {
        let tmp = TempDir::new().expect("a temporary filter root");
        fixture::seed(tmp.path());
        seed(tmp.path());
        let daemon = DaemonFixture::start(tmp.path());
        Slice { daemon, tmp }
    }

    /// An initialized connection whose handshake requires both methods.
    async fn connect(&self) -> Connection {
        let root = self.tmp.path();
        let mut conn = within(
            "Connection::connect",
            Connection::connect(&socket_path(root)),
        )
        .await
        .expect("connecting to a live daemon socket succeeds");
        within(
            "Connection::initialize",
            conn.initialize(
                ClientInfo {
                    kind: ClientKind::Tui,
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                },
                Identity {
                    data_dir: root.to_path_buf(),
                    config_dir: root.to_path_buf(),
                },
                &[METHOD_MESSAGE_LIST_WINDOW, METHOD_MESSAGE_WINDOW_IDS],
                &[],
            ),
        )
        .await
        .expect("a handshake requiring message.window_ids succeeds");
        conn
    }
}

/// The Message-ID of row `n`, without angle brackets.
fn message_id(n: usize) -> String {
    format!("f-{n}@example.com")
}

/// [`ROWS`] messages, two to a date an hour apart, whose subjects, senders,
/// recipients and dates vary so each filter keeps some and drops others:
/// umlauts and an `ß` in either case, LIKE's `%` and `_`, an empty subject,
/// display names quoted and bare, unparsable dates; every seventh flagged.
fn seed(root: &Path) {
    let dir = fixture::account_dir(root, fixture::ACCOUNT);
    let store = Store::open(dir.join("store.sqlite3")).expect("open the fixture store");
    let blobs = BlobStore::new(dir.join("blobs"));
    for n in 0..ROWS {
        let subject = match n % 5 {
            0 => format!("Bericht {n}"),
            1 => format!("ÄRGER mit der Rechnung {n}"),
            2 if n % 11 == 0 => format!("Re: 50%_off {n}"),
            2 => format!("Re: Meeting {n}"),
            3 => String::new(),
            _ => format!("Straße {n}"),
        };
        let from = match n % 3 {
            0 => "Zoë Müller <zoe@example.com>".to_string(),
            1 => format!("Sender <bulk-{n}@example.com>"),
            _ => "\"Dr. Ada Lovelace\" <ada@example.org>".to_string(),
        };
        let to = if n % 4 == 0 {
            "Team <team@example.com>, Bob <bob@example.com>"
        } else {
            "Sylvain Hellin <sylvain@example.com>"
        };
        let date = if n % 997 == 0 {
            "not a date at all".to_string()
        } else {
            chrono::DateTime::from_timestamp(EPOCH + (n / 2) as i64 * 3600, 0)
                .expect("a row date")
                .to_rfc2822()
        };
        let mut email = fixture::email(&from, to, &subject, &date, "");
        email.message_id = Some(format!("<{}>", message_id(n)));
        ingest_message(
            &store,
            &blobs,
            &IngestInput {
                account: fixture::ACCOUNT,
                mailbox: "inbox",
                uid: 1000 + n as i64,
                email: &email,
                raw: None,
            },
        )
        .expect("ingest a row");
    }
    drop(store);
    let conn = rusqlite::Connection::open(dir.join("store.sqlite3")).expect("open the store");
    conn.execute(
        "UPDATE messages SET flags = '\\Flagged \\Seen' \
         WHERE mailbox = 'inbox' AND CAST(substr(message_id, 4) AS INTEGER) % 7 = 0 \
           AND message_id LIKE '<f-%'",
        [],
    )
    .expect("flag every seventh row");
}

/// Note every fiftieth row, and every row `n % 7 == 0 && n % 3 == 2`, so
/// flagged-and-noted keeps some rows and drops others.
async fn note(conn: &mut Connection) {
    for n in (0..ROWS).filter(|n| n % 50 == 0 || (n % 7 == 0 && n % 3 == 2 && n % 4 == 1)) {
        call(
            conn,
            "note.set",
            json!({
                "account": fixture::ACCOUNT,
                "selector": format!("inbox/{}", message_id(n)),
                "text": "follow up",
            }),
        )
        .await;
    }
}

async fn within<F, T>(what: &str, future: F) -> T
where
    F: std::future::Future<Output = T>,
{
    match tokio::time::timeout(DEADLINE, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not answer within {DEADLINE:?}"),
    }
}

async fn call(conn: &mut Connection, method: &str, params: Value) -> Value {
    within(method, conn.call(method, params.clone()))
        .await
        .unwrap_or_else(|e| panic!("{method} {params} failed: {e:?}"))
}

/// The refusal `method` answered, or a panic naming what came instead.
async fn refused(conn: &mut Connection, method: &str, params: Value) -> mp_protocol::RpcError {
    match within("refused", conn.call(method, params.clone())).await {
        Err(ClientError::Rpc(error)) => error,
        other => panic!("{method} {params} was not refused: {other:?}"),
    }
}

/// `params` completed with `alpha`'s inbox.
fn inbox(mut params: Value) -> Value {
    let object = params.as_object_mut().expect("params are an object");
    object.insert("account".into(), json!(fixture::ACCOUNT));
    object.insert("mailbox".into(), json!("inbox"));
    params
}

async fn window(conn: &mut Connection, params: Value) -> MessageListWindow {
    let answer = call(conn, METHOD_MESSAGE_LIST_WINDOW, inbox(params)).await;
    let window: MessageListWindow =
        serde_json::from_value(answer.clone()).expect("the window decodes");
    assert_eq!(serde_json::to_value(&window).unwrap(), answer);
    window
}

async fn window_ids(conn: &mut Connection, filter: &Value) -> MessageWindowIds {
    let answer = call(
        conn,
        METHOD_MESSAGE_WINDOW_IDS,
        inbox(json!({ "filter": filter })),
    )
    .await;
    let ids: MessageWindowIds = serde_json::from_value(answer.clone()).expect("the ids decode");
    assert_eq!(serde_json::to_value(&ids).unwrap(), answer);
    ids
}

/// The ids of the `message.list` rows `filter` keeps under the shared rule,
/// in the listing's order.
fn oracle(listing: &MessageListing, filter: &Value) -> Vec<i64> {
    let text = needle(filter["text"].as_str().unwrap_or_default());
    let flagged = filter["flagged"].as_bool().unwrap_or(false);
    let noted = filter["noted"].as_bool().unwrap_or(false);
    listing
        .messages
        .iter()
        .filter(|row| {
            (text.is_empty()
                || row_matches(&row.subject, &row.from, &row.to, &row.date_display, &text))
                && (!flagged || row.flags.flagged)
                && (!noted || row.note.is_some())
        })
        .map(|row| row.id)
        .collect()
}

#[test]
fn window_filter_ids_and_windows_are_the_filtered_listing() {
    let slice = Slice::start();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mut conn = slice.connect().await;
        note(&mut conn).await;
        let listing: MessageListing = serde_json::from_value(
            call(&mut conn, "message.list", inbox(json!({}))).await,
        )
        .expect("the listing decodes");
        let total = listing.messages.len();
        assert!(total >= ROWS, "the seed is listed: {total}");

        let filters = [
            json!({"text": "bericht"}),
            json!({"text": "ärger"}),
            json!({"text": "STRASSE"}),
            json!({"text": "straße"}),
            json!({"text": "zoë"}),
            json!({"text": "dr. ada"}),
            json!({"text": "team"}),
            json!({"text": "%_"}),
            json!({"text": "_"}),
            json!({"text": "2024-01-0"}),
            json!({"flagged": true}),
            json!({"noted": true}),
            json!({"flagged": true, "noted": true}),
            json!({"text": "ada", "flagged": true}),
            json!({"text": "bericht", "noted": true}),
            json!({"text": "e", "flagged": true, "noted": true}),
            json!({"text": "no row says this"}),
            json!({}),
        ];
        for filter in &filters {
            let want = oracle(&listing, filter);
            let empty_filter = filter.as_object().is_some_and(|o| o.is_empty());
            // The rule lowercases and folds nothing else, so `STRASSE` keeps
            // no `Straße` row, as in the TUI.
            let keeps_none = ["no row says this", "STRASSE"]
                .iter()
                .any(|text| filter["text"] == json!(text));
            if keeps_none {
                assert!(want.is_empty(), "{filter} keeps no row: {}", want.len());
            }
            let narrow = !keeps_none && !empty_filter;
            if narrow {
                assert!(
                    !want.is_empty() && want.len() < total,
                    "{filter} keeps some rows and drops others: {}",
                    want.len()
                );
            }

            let ids = window_ids(&mut conn, filter).await;
            assert_eq!(ids.ids, want, "message.window_ids of {filter}");
            assert_eq!(ids.total as usize, total, "{filter}");
            assert_eq!(ids.account, fixture::ACCOUNT);
            assert_eq!(ids.mailbox, "inbox");

            let top = window(
                &mut conn,
                json!({"anchor": {"edge": "start"}, "after": 40, "filter": filter}),
            )
            .await;
            assert_eq!(top.filtered_total, Some(want.len() as u64), "{filter}");
            assert_eq!(top.total as usize, total, "{filter}");
            assert_eq!(top.position, 0);
            let got: Vec<i64> = top.rows.iter().map(|row| row.id).collect();
            assert_eq!(got, want[..want.len().min(40)], "{filter}");
            assert_eq!(top.at_end, want.len() <= 40, "{filter}");

            let middle = want.len() / 2;
            let at = window(
                &mut conn,
                json!({"anchor": {"position": middle}, "before": 3, "after": 3, "filter": filter}),
            )
            .await;
            let first = middle.saturating_sub(3);
            let end = (middle + 3).min(want.len());
            assert_eq!(at.position as usize, first, "{filter}");
            assert_eq!(at.anchor_index as usize, middle - first, "{filter}");
            let got: Vec<i64> = at.rows.iter().map(|row| row.id).collect();
            assert_eq!(got, want[first..end], "{filter}");
        }

        // The cursors of a filtered window walk exactly the filtered rows.
        let filter = json!({"text": "ada", "flagged": true});
        let want = oracle(&listing, &filter);
        let mut walked = Vec::new();
        let mut page = window(
            &mut conn,
            json!({"anchor": {"edge": "start"}, "after": 37, "filter": filter}),
        )
        .await;
        loop {
            assert_eq!(page.position as usize, walked.len());
            walked.extend(page.rows.iter().map(|row| row.id));
            if page.at_end {
                break;
            }
            page = window(
                &mut conn,
                json!({"anchor": {"after": page.after_cursor}, "after": 37, "filter": filter}),
            )
            .await;
        }
        assert_eq!(walked, want);

        // A row the filter drops anchors the window at its place.
        let dropped = listing
            .messages
            .iter()
            .position(|row| !want.contains(&row.id))
            .unwrap();
        let place = listing.messages[..dropped]
            .iter()
            .filter(|row| want.contains(&row.id))
            .count();
        let at = window(
            &mut conn,
            json!({"anchor": {"id": listing.messages[dropped].id}, "before": 1, "after": 1, "filter": filter}),
        )
        .await;
        assert_eq!(at.position as usize + at.anchor_index as usize, place);
    });
}

#[test]
fn window_filter_absent_leaves_the_window_answer_as_it_was() {
    let slice = Slice::start();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mut conn = slice.connect().await;
        let params = json!({"anchor": {"position": 17}, "before": 5, "after": 5});
        let plain = call(&mut conn, METHOD_MESSAGE_LIST_WINDOW, inbox(params.clone())).await;
        let mut with_null = params.clone();
        with_null["filter"] = Value::Null;
        let null = call(&mut conn, METHOD_MESSAGE_LIST_WINDOW, inbox(with_null)).await;
        assert_eq!(
            serde_json::to_vec(&plain).unwrap(),
            serde_json::to_vec(&null).unwrap(),
            "a null filter is no filter"
        );

        // Member for member the fixture's answer: no `filtered_total`.
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("crates/mp-protocol/fixtures/message.list_window.response.json");
        let response: Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let keys = |value: &Value| {
            let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
            keys.sort_unstable();
            keys
        };
        assert_eq!(keys(&plain), keys(&response["result"]));
        assert!(plain.get("filtered_total").is_none());

        // An empty filter keeps every row: the same rows, with the count.
        let mut with_empty = params.clone();
        with_empty["filter"] = json!({});
        let empty = call(&mut conn, METHOD_MESSAGE_LIST_WINDOW, inbox(with_empty)).await;
        assert_eq!(empty["filtered_total"], plain["total"]);
        let mut stripped = empty.clone();
        stripped.as_object_mut().unwrap().remove("filtered_total");
        assert_eq!(
            serde_json::to_vec(&stripped).unwrap(),
            serde_json::to_vec(&plain).unwrap()
        );
    });
}

#[test]
fn window_filter_refuses_a_malformed_filter() {
    let slice = Slice::start();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let mut conn = slice.connect().await;
        let long = "a".repeat(mp_protocol::listing::LIST_FILTER_MAX_CHARS + 1);
        let bad = [
            json!("bericht"),
            json!(["bericht"]),
            json!({"subject": "bericht"}),
            json!({"text": 7}),
            json!({"flagged": "yes"}),
            json!({"noted": 1}),
            json!({"text": long}),
        ];
        for filter in bad {
            let error = refused(
                &mut conn,
                METHOD_MESSAGE_LIST_WINDOW,
                inbox(json!({"anchor": {"edge": "start"}, "filter": filter})),
            )
            .await;
            assert_eq!(
                error.code, INVALID_PARAMS,
                "list_window {filter}: {error:?}"
            );
            let error = refused(
                &mut conn,
                METHOD_MESSAGE_WINDOW_IDS,
                inbox(json!({ "filter": filter })),
            )
            .await;
            assert_eq!(error.code, INVALID_PARAMS, "window_ids {filter}: {error:?}");
        }
        // The refusal of an unknown filter member names it.
        let error = refused(
            &mut conn,
            METHOD_MESSAGE_LIST_WINDOW,
            inbox(json!({"anchor": {"edge": "start"}, "filter": {"subject": "x"}})),
        )
        .await;
        assert!(error.message.contains("subject"), "{}", error.message);
        let at_cap = "ä".repeat(mp_protocol::listing::LIST_FILTER_MAX_CHARS);
        let ids = window_ids(&mut conn, &json!({"text": at_cap})).await;
        assert!(ids.ids.is_empty());

        let error = refused(
            &mut conn,
            METHOD_MESSAGE_WINDOW_IDS,
            inbox(json!({"anchor": {"edge": "start"}})),
        )
        .await;
        assert_eq!(error.code, INVALID_PARAMS, "window_ids takes no anchor");
        let error = refused(
            &mut conn,
            METHOD_MESSAGE_WINDOW_IDS,
            json!({"account": fixture::ACCOUNT, "mailbox": "nowhere"}),
        )
        .await;
        assert_eq!(error.code, INVALID_PARAMS, "an unknown mailbox: {error:?}");
    });
}
