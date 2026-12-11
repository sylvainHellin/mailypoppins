//! `list.patch` for what a sync writes (D3e), over a real socket, against the
//! fake IMAP server.
//!
//! A second client, bootstrapped on its own connection, watches while a
//! `mp sync` runs. These rows pin, against a daemon process started the way
//! every wire slice starts one:
//!
//! - the runtime's tick: a pass that inserts, reflags and prunes publishes
//!   patches which, applied to a list the watcher read before the pass, give
//!   exactly what `message.list_window` answers after it, in rows, order and
//!   total;
//! - the guarded pass (`mp sync --mailbox`): its new rows arrive as an
//!   `insert`, and a mutation its head drain rolls back as a `reset` of every
//!   mailbox;
//! - the daemon's own first sync of an account with no store: its rows
//!   arrive as `insert`s.

mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use mp_client::{ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::{EventEnvelope, METHOD_STATE_EVENT};

use support::parity::socket_path;
use support::wire_fixture::{assert_ok, WireRoot, ACCOUNT, ADDRESS, ARCHIVE, INBOX};

const DEADLINE: Duration = Duration::from_secs(20);

/// How long the watcher listens after a pass before it takes what it heard as
/// everything the pass published.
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

/// A bootstrapped connection, which is one the daemon sends events to, past
/// what it heard while it settled.
async fn watcher(root: &Path) -> Connection {
    let mut conn = connect(root).await;
    call(&mut conn, "state.bootstrap", json!({})).await;
    heard(&mut conn, QUIET).await;
    conn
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

/// Every kind and payload of `events`, for a failure message.
fn shown(events: &[EventEnvelope]) -> Vec<String> {
    events
        .iter()
        .map(|event| format!("{} {}", event.kind, event.payload))
        .collect()
}

/// A whole mailbox as a client holds it: its rows top first, its total, and
/// the revision it is current at.
#[derive(Debug, Clone, PartialEq)]
struct Held {
    rows: Vec<Value>,
    total: u64,
    as_of: u64,
}

/// `mailbox` read whole through `message.list_window` now.
async fn read_whole(conn: &mut Connection, mailbox: &str) -> Held {
    let window = call(
        conn,
        "message.list_window",
        json!({"account": ACCOUNT, "mailbox": mailbox, "anchor": {"edge": "start"}, "after": 1000}),
    )
    .await;
    Held {
        rows: window["rows"].as_array().unwrap().clone(),
        total: window["total"].as_u64().unwrap(),
        as_of: window["as_of"].as_u64().unwrap(),
    }
}

/// A row's place in the order, `[date, id]`; the greater pair is above.
fn ord_of(row: &Value) -> (i64, i64) {
    (
        row["ord"][0].as_i64().unwrap(),
        row["ord"][1].as_i64().unwrap(),
    )
}

/// `held` with each patch past its revision applied as a client applies one:
/// an `insert` or `update` puts the row in by id, a `remove` takes it out, the
/// rows go back in `ord` order, and the patch's `total` is the mailbox's. A
/// `reset` is a re-read, which this caller never wants: it fails.
fn apply(mut held: Held, patches: &[(u64, Value)]) -> Held {
    for (revision, patch) in patches {
        if *revision <= held.as_of {
            continue;
        }
        for op in patch["ops"].as_array().unwrap() {
            match op["op"].as_str().unwrap() {
                "insert" | "update" => {
                    let row = op["row"].clone();
                    held.rows.retain(|held| held["id"] != row["id"]);
                    held.rows.push(row);
                }
                "remove" => held.rows.retain(|held| held["id"] != op["id"]),
                other => panic!("a pass of this size patches row by row, got {other}: {patch}"),
            }
        }
        held.rows.sort_by_key(|row| std::cmp::Reverse(ord_of(row)));
        held.total = patch["total"].as_u64().unwrap();
        held.as_of = *revision;
    }
    held
}

/// The ops of `patches`, by kind.
fn op_kinds(patches: &[(u64, Value)]) -> Vec<String> {
    patches
        .iter()
        .flat_map(|(_, patch)| patch["ops"].as_array().unwrap().clone())
        .map(|op| op["op"].as_str().unwrap().to_string())
        .collect()
}

/// The `mp` run of `args`, off the test's executor so the watcher's
/// connection keeps reading while it runs.
async fn mp(wire: &Arc<WireRoot>, args: &'static [&'static str]) -> std::process::Output {
    let wire = Arc::clone(wire);
    tokio::task::spawn_blocking(move || wire.mp(args))
        .await
        .unwrap()
}

/// A root whose INBOX holds `one` to `four`, unread, dated the 1st to the
/// 4th, synced into the store by the runtime's tick.
async fn synced() -> Arc<WireRoot> {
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
    assert_ok(&mp(&wire, &["sync"]).await, "the first mp sync");
    wire
}

/// The runtime's tick (`mp sync`, the account's engine being this daemon):
/// a pass that brings a new message, reads a flag another client set and
/// finds a message gone publishes patches that bring a list held from before
/// the pass to exactly what a fresh read answers.
#[tokio::test(flavor = "multi_thread")]
async fn a_ticks_patches_bring_a_held_list_to_what_a_fresh_read_answers() {
    let wire = synced().await;
    let mut watcher = watcher(wire.root()).await;
    let before = read_whole(&mut watcher, "inbox").await;
    assert_eq!(before.total, 4, "{before:?}");

    // Another client read `two`, deleted `four` and was sent `five`.
    wire.imap.set_mail(
        INBOX,
        11,
        vec![
            (1, dated("one", 1)),
            (2, dated("two", 2)),
            (3, dated("three", 3)),
            (5, dated("five", 5)),
        ],
    );
    wire.imap.set_flags(INBOX, 2, &["\\Seen"]);
    assert_ok(&mp(&wire, &["sync"]).await, "mp sync");

    let events = heard(&mut watcher, QUIET).await;
    let inbox = patches(&events, "inbox");
    let mut kinds = op_kinds(&inbox);
    kinds.sort();
    assert_eq!(
        kinds,
        ["insert", "remove", "update"],
        "one op per row the pass changed: {:?}",
        shown(&events)
    );
    let after = read_whole(&mut watcher, "inbox").await;
    let patched = apply(before, &inbox);
    assert_eq!(patched.rows, after.rows, "{:?}", shown(&events));
    assert_eq!(patched.total, after.total);
    assert_eq!(after.total, 4);
}

/// The guarded pass (`mp sync --mailbox`, which the runtime's tick does not
/// carry): a new message arrives as an `insert` of its row, and a flag
/// change the server refuses in the pass's head drain is rolled back and
/// published as a `reset`, the rows it restored being unknown to the pass.
#[tokio::test(flavor = "multi_thread")]
async fn a_guarded_pass_publishes_its_rows_and_its_rolled_back_mutations() {
    let wire = synced().await;
    let mut watcher = watcher(wire.root()).await;

    // Archive, which no IDLE watches, so the row is the pass's alone.
    wire.imap.set_mail(ARCHIVE, 14, vec![(1, dated("five", 5))]);
    assert_ok(
        &mp(&wire, &["sync", "--mailbox", ARCHIVE]).await,
        "mp sync --mailbox",
    );
    let events = heard(&mut watcher, QUIET).await;
    let archive = patches(&events, "archive");
    assert_eq!(op_kinds(&archive), ["insert"], "{:?}", shown(&events));
    assert_eq!(
        archive[0].1["ops"][0]["row"],
        read_whole(&mut watcher, "archive").await.rows[0],
        "the new row as a read answers it"
    );
    assert_eq!(archive[0].1["total"], 1);

    // A read toggle the server will refuse, committed locally and queued,
    // then the pass at once, inside the drainer's quiet period, so its head
    // drain is the one that runs it.
    let one: i64 = wire
        .store()
        .conn()
        .query_row(
            "SELECT id FROM messages WHERE message_id = '<one@example.org>'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    wire.imap
        .refuse("STORE", Some("NO [CANNOT] Mailbox is locked"));
    let mut conn = connect(wire.root()).await;
    call(
        &mut conn,
        "message.set_read",
        json!({"account": ACCOUNT, "row_id": one, "read": true, "settle": false}),
    )
    .await;
    // A refused STORE is retried until its budget is spent, so the op is
    // given its last attempt, due now: the head drain's refusal rolls it back.
    wire.store()
        .conn()
        .execute(
            "UPDATE pending_ops SET attempts = ?1, updated = 0",
            [mailypoppins::pending_ops::MAX_ATTEMPTS - 1],
        )
        .unwrap();
    let out = mp(&wire, &["sync", "--mailbox", INBOX]).await;
    let events = heard(&mut watcher, QUIET).await;
    let resets: Vec<&Value> = events
        .iter()
        .filter(|event| event.kind == KIND_LIST_PATCH)
        .map(|event| &event.payload)
        .filter(|patch| patch["ops"] == json!([{"op": "reset"}]))
        .collect();
    assert!(
        resets.iter().any(|patch| patch["mailbox"] == "inbox"),
        "the rolled-back mutation resets the inbox; mp sync said {:?} / {:?}; heard {:?}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
        shown(&events)
    );
}

/// D3i: a reply the daemon sends files its copy in Sent and marks the message
/// it answers: a watcher hears the copy as an `insert` into `sent` and the
/// source as an `update` of its row in `inbox`, now answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_sent_reply_publishes_its_sent_copy_and_the_answered_source() {
    let wire = synced().await;
    let mut watcher = watcher(wire.root()).await;
    let selector = wire.draft("a11ce00000000001", "ada@example.org", "Re: one", "thanks");
    let path = wire.drafts_dir().join("a11ce00000000001.md");
    let text = std::fs::read_to_string(&path).unwrap().replacen(
        "id: a11ce00000000001\n",
        "id: a11ce00000000001\nin_reply_to: \"<one@example.org>\"\n",
        1,
    );
    std::fs::write(&path, text).unwrap();
    let sender = Arc::clone(&wire);
    let out =
        tokio::task::spawn_blocking(move || sender.mp(&["draft", "send", selector.as_str(), "-y"]))
            .await
            .unwrap();
    assert_ok(&out, "mp draft send");

    let start = Instant::now();
    let mut events = Vec::new();
    let (copy, source) = loop {
        events.extend(heard(&mut watcher, QUIET).await);
        let copy: Vec<Value> = patches(&events, "sent")
            .into_iter()
            .flat_map(|(_, patch)| patch["ops"].as_array().unwrap().clone())
            .filter(|op| op["op"] == "insert" && op["row"]["subject"] == "Re: one")
            .collect();
        let source: Vec<Value> = patches(&events, "inbox")
            .into_iter()
            .flat_map(|(_, patch)| patch["ops"].as_array().unwrap().clone())
            .filter(|op| op["op"] == "update" && op["row"]["subject"] == "one")
            .collect();
        if (!copy.is_empty() && !source.is_empty()) || start.elapsed() > DEADLINE {
            break (copy, source);
        }
    };
    assert_eq!(copy.len(), 1, "the Sent copy: {:?}", shown(&events));
    assert_eq!(
        copy[0]["row"],
        read_whole(&mut watcher, "sent").await.rows[0],
        "the copy as a read answers it"
    );
    assert!(
        source
            .iter()
            .any(|op| op["row"]["flags"]["answered"] == true),
        "the answered source: {:?}",
        shown(&events)
    );
    let inbox = read_whole(&mut watcher, "inbox").await;
    let one = inbox
        .rows
        .iter()
        .find(|row| row["subject"] == "one")
        .unwrap();
    assert_eq!(
        &source.last().unwrap()["row"],
        one,
        "the source as a read answers it"
    );
}

/// The daemon's own first sync of an account that has no store: its rows
/// reach a watcher bootstrapped while the pass waited on its login, as
/// `insert`s at the inbox's total.
#[tokio::test(flavor = "multi_thread")]
async fn a_first_sync_publishes_its_rows() {
    let mut wire = WireRoot::new();
    wire.imap
        .set_mail(INBOX, 11, vec![(1, dated("one", 1)), (2, dated("two", 2))]);
    std::fs::remove_dir_all(wire.account_dir()).unwrap();
    // Held at its login until the watcher is listening.
    wire.imap.set_login_delay(Duration::from_secs(600));
    wire.start(&[]);
    let mut watcher = watcher(wire.root()).await;
    wire.imap.set_login_delay(Duration::ZERO);

    let start = Instant::now();
    let mut events = Vec::new();
    let inserted = loop {
        events.extend(heard(&mut watcher, QUIET).await);
        let inserted: Vec<Value> = patches(&events, "inbox")
            .into_iter()
            .flat_map(|(_, patch)| patch["ops"].as_array().unwrap().clone())
            .filter(|op| op["op"] == "insert")
            .collect();
        if inserted.len() >= 2 || start.elapsed() > DEADLINE {
            break inserted;
        }
    };
    assert_eq!(inserted.len(), 2, "{:?}", shown(&events));
    let mut subjects: Vec<String> = inserted
        .iter()
        .map(|op| {
            op["row"]["subject"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        })
        .collect();
    subjects.sort();
    assert_eq!(subjects, ["one", "two"], "{:?}", shown(&events));
    wire.stop();
}
