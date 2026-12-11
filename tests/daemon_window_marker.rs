//! A window read between a change's commit and the publish of its
//! `list.patch` (D3g), over a real socket, against the fake IMAP server.
//!
//! A settled delete commits its row change, then holds the call on the
//! server round trip before it hands its patch to the publisher: a window
//! read in that interval already counts the delete, and the patch still
//! arrives above the window's `as_of`. A client following
//! `docs/daemon-protocol.md` ("The windowed listing" and `list.patch`) must
//! end where a fresh read is, in rows, `position` and `total`.

mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use mp_client::{ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::{EventEnvelope, METHOD_STATE_EVENT};

use support::parity::socket_path;
use support::wire_fixture::{assert_ok, WireRoot, ACCOUNT, ADDRESS, INBOX};

const DEADLINE: Duration = Duration::from_secs(20);

/// How long the watcher listens after the call before it takes what it heard
/// as everything the call published.
const QUIET: Duration = Duration::from_millis(1500);

const KIND_LIST_PATCH: &str = "list.patch";

/// A message `<id@example.org>` dated `day` of July 2026, so the list's
/// order is the days'.
fn dated(id: &str, day: u32) -> Vec<u8> {
    format!(
        "Message-ID: <{id}@example.org>\r\nFrom: ada@example.org\r\nTo: {ADDRESS}\r\n\
         Subject: {id}\r\nDate: {day:02} Jul 2026 09:00:00 +0000\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\nbody\r\n"
    )
    .into_bytes()
}

async fn connect(root: &Path) -> Connection {
    let mut conn = tokio::time::timeout(DEADLINE, Connection::connect(&socket_path(root)))
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(
        DEADLINE,
        conn.initialize(
            ClientInfo {
                kind: ClientKind::Cli,
                app_version: env!("CARGO_PKG_VERSION").to_string(),
            },
            Identity {
                data_dir: root.to_path_buf(),
                config_dir: root.to_path_buf(),
            },
            &[],
            &[],
        ),
    )
    .await
    .unwrap()
    .unwrap();
    conn
}

async fn call(conn: &mut Connection, method: &str, params: Value) -> Value {
    tokio::time::timeout(DEADLINE, conn.call(method, params))
        .await
        .unwrap_or_else(|_| panic!("{method} went unanswered"))
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}

/// Every `state.event` `conn` hears until it has heard nothing for `quiet`.
async fn heard(conn: &mut Connection, quiet: Duration) -> Vec<EventEnvelope> {
    let mut out = Vec::new();
    while let Ok(Some(notification)) = tokio::time::timeout(quiet, conn.next_notification()).await {
        if notification.method == METHOD_STATE_EVENT {
            out.push(serde_json::from_value(notification.params).unwrap());
        }
    }
    out
}

/// The `list.patch` payloads among `events` for `mailbox` of the account,
/// each with its revision, in the order they came.
fn patches(events: &[EventEnvelope], mailbox: &str) -> Vec<(u64, Value)> {
    events
        .iter()
        .filter(|event| event.kind == KIND_LIST_PATCH)
        .filter(|event| event.payload["account"] == ACCOUNT && event.payload["mailbox"] == mailbox)
        .map(|event| (event.revision, event.payload.clone()))
        .collect()
}

/// A row's place in the order, `[date, id]`; the greater pair is above.
fn ord_of(value: &Value) -> (i64, i64) {
    (value[0].as_i64().unwrap(), value[1].as_i64().unwrap())
}

/// The row id of the message `<name@example.org>`.
fn row_id(wire: &WireRoot, name: &str) -> Option<i64> {
    wire.store()
        .conn()
        .query_row(
            "SELECT id FROM messages WHERE message_id = ?1",
            [format!("<{name}@example.org>")],
            |row| row.get(0),
        )
        .ok()
}

/// A window as a client holds it, with what it needs to apply a patch.
#[derive(Debug, Clone, PartialEq)]
struct Window {
    ids: Vec<i64>,
    position: u64,
    total: u64,
    as_of: u64,
    /// The answer's `unsettled`: a change may be committed whose patch is
    /// not yet published.
    unsettled: bool,
}

/// The window just above row `anchor` and below it, read now.
async fn read(conn: &mut Connection, anchor: i64) -> Window {
    let answer = call(
        conn,
        "message.list_window",
        json!({"account": ACCOUNT, "mailbox": "inbox", "anchor": {"id": anchor},
               "before": 0, "after": 10}),
    )
    .await;
    Window {
        ids: answer["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_i64().unwrap())
            .collect(),
        position: answer["position"].as_u64().unwrap(),
        total: answer["total"].as_u64().unwrap(),
        as_of: answer["as_of"].as_u64().unwrap(),
        unsettled: answer["unsettled"].as_bool().unwrap_or(false),
    }
}

/// The client's rule of `docs/daemon-protocol.md`: a patch at or below
/// `as_of` is dropped; past an answer that said `unsettled`, the first
/// patch above `as_of` is a reset and the window is read again; any other
/// patch is applied, a removal or an insert of a row the window does not
/// hold above its first row shifting `position`, and its `total` set.
async fn follow(
    conn: &mut Connection,
    mut window: Window,
    anchor: i64,
    first: (i64, i64),
    patches: &[(u64, Value)],
) -> Window {
    for (revision, patch) in patches {
        if *revision <= window.as_of {
            continue;
        }
        if window.unsettled {
            window = read(conn, anchor).await;
            continue;
        }
        for op in patch["ops"].as_array().unwrap() {
            match op["op"].as_str().unwrap() {
                "remove" => {
                    let id = op["id"].as_i64().unwrap();
                    if window.ids.contains(&id) {
                        window.ids.retain(|held| *held != id);
                    } else if ord_of(&op["ord"]) > first {
                        window.position -= 1;
                    }
                }
                "insert" => {
                    let id = op["row"]["id"].as_i64().unwrap();
                    if !window.ids.contains(&id) && ord_of(&op["row"]["ord"]) > first {
                        window.position += 1;
                    }
                }
                "update" => {}
                other => panic!("one delete patches row by row, got {other}: {patch}"),
            }
        }
        window.total = patch["total"].as_u64().unwrap();
        window.as_of = *revision;
    }
    window
}

/// A settled delete of the newest row commits, then waits on its login; a
/// window of the older rows read in that wait counts the delete, and the
/// client that follows the protocol ends with the `position` and `total` a
/// fresh read answers once the patch is in.
#[tokio::test(flavor = "multi_thread")]
async fn a_window_read_before_a_settled_deletes_patch_ends_as_a_fresh_read() {
    let mut wire = WireRoot::new();
    wire.imap.set_mail(
        INBOX,
        11,
        vec![
            (1, dated("one", 1)),
            (2, dated("two", 2)),
            (3, dated("three", 3)),
            (4, dated("four", 4)),
        ],
    );
    wire.start(&[]);
    let wire = Arc::new(wire);
    let synced = {
        let wire = Arc::clone(&wire);
        tokio::task::spawn_blocking(move || wire.mp(&["sync"]))
            .await
            .unwrap()
    };
    assert_ok(&synced, "the first mp sync");
    let four = row_id(&wire, "four").unwrap();
    let two = row_id(&wire, "two").unwrap();

    let mut watcher = connect(wire.root()).await;
    call(&mut watcher, "state.bootstrap", json!({})).await;
    heard(&mut watcher, QUIET).await;
    let before = read(&mut watcher, two).await;
    assert_eq!((before.position, before.total), (2, 4), "{before:?}");

    // The settle's login waits until the test lets it be answered.
    wire.imap.set_login_delay(Duration::from_secs(600));
    let root = wire.root().to_path_buf();
    let delete = tokio::spawn(async move {
        let mut conn = connect(&root).await;
        call(
            &mut conn,
            "message.delete",
            json!({"account": ACCOUNT, "row_id": four, "settle": true}),
        )
        .await
    });
    let start = Instant::now();
    while row_id(&wire, "four").is_some() {
        assert!(start.elapsed() < DEADLINE, "the delete never committed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let inside = read(&mut watcher, two).await;
    assert_eq!(
        (inside.position, inside.total),
        (1, 3),
        "the window read in the interval counts the delete: {inside:?}"
    );
    wire.imap.set_login_delay(Duration::ZERO);
    delete.await.unwrap();

    let events = heard(&mut watcher, QUIET).await;
    let inbox = patches(&events, "inbox");
    assert!(
        inbox.iter().any(|(revision, _)| *revision > inside.as_of),
        "the delete's patch comes above the window's as_of: {inbox:?}"
    );
    // The window's first row, whose `ord` places what a patch names.
    let first: (i64, i64) = wire
        .store()
        .conn()
        .query_row(
            "SELECT date_sort, id FROM messages WHERE id = ?1",
            [two],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let followed = follow(&mut watcher, inside, two, first, &inbox).await;
    let fresh = read(&mut watcher, two).await;
    assert_eq!(
        (&followed.ids, followed.position, followed.total),
        (&fresh.ids, fresh.position, fresh.total),
        "the followed window against a fresh read; patches {inbox:?}"
    );
}
