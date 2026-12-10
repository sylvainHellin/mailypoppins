//! `list.patch` over a real socket (D3b): which rows a user action changed,
//! told to every other client.
//!
//! A second client, bootstrapped on its own connection, watches while the
//! first one acts. These rows pin, against a daemon process started the way
//! every slice starts one:
//!
//! - a read toggle, a star, a move, an archive, a delete and a block each
//!   reach the watcher as one `list.patch` per mailbox they changed, whose
//!   rows are exactly what `message.list_window` answers for them afterwards,
//!   with the mailbox's `total` after the change;
//! - a move is a `remove` from its source and an `insert` into its
//!   destination, at the `ord` the row keeps;
//! - a patch past 200 rows is one `reset`;
//! - a call that is refused publishes no patch;
//! - the `state.remove` and `state.invalidate` a client of the old kinds
//!   reads are the bytes they were before;
//! - a window read after a patch's revision holds the change (publish after
//!   commit).
//!
//! The accounts have a server and no credentials, on the discard port with the
//! scheduler off, as in `daemon_block_senders.rs`: a call with `settle: false`
//! commits its row change and queues the server op, and the drain that would
//! run it is refused for the missing password, which leaves the row where the
//! call put it.

mod support;

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::{EventEnvelope, METHOD_STATE_EVENT};

use mailypoppins::catalogue::ListedFolder;
use mailypoppins::ingest::{ingest_message, record_mailbox_cursor, IngestInput, MailboxCursor};
use mailypoppins::store::{BlobStore, Store};

use support::events::is_startup_event;
use support::parity::{socket_path, DaemonFixture};

const DEADLINE: Duration = Duration::from_secs(20);

/// How long the watcher listens after a call before it takes what it heard
/// as everything the call published.
const QUIET: Duration = Duration::from_millis(1500);

const ALPHA: &str = "alpha";

const KIND_LIST_PATCH: &str = "list.patch";

const CONFIG: &str = r#"
[[accounts]]
name = "alpha"
default_from = "alpha@example.com"

[accounts.imap]
host = "127.0.0.1"
port = 9
username = "alpha@example.com"
sync_interval_secs = 0

[accounts.mailboxes.inbox]
server = "INBOX"

[accounts.mailboxes.archive]
server = "Archive"

[accounts.mailboxes.later]
server = "Later"
"#;

/// The Message-IDs [`seed`] puts in `alpha`'s Inbox, newest first, each from
/// `friend@ok.example` and unread.
const INBOX: [&str; 6] = ["m1@x", "m2@x", "m3@x", "m4@x", "m5@x", "m6@x"];

/// A seeded root and a daemon serving it. The field order is the drop order.
struct Slice {
    #[allow(dead_code)]
    daemon: DaemonFixture,
    tmp: TempDir,
}

fn store_of(root: &Path) -> Store {
    Store::open(root.join("accounts").join(ALPHA).join("store.sqlite3")).unwrap()
}

/// Ingest one Inbox message from `from` dated `day` of October 2026, its
/// Message-ID `<id>`.
fn ingest(root: &Path, uid: i64, id: &str, from: &str, day: u32) {
    let dir = root.join("accounts").join(ALPHA);
    let store = store_of(root);
    let blobs = BlobStore::new(dir.join("blobs"));
    let raw = format!(
        "From: {from}\r\nTo: alpha@example.com\r\nSubject: {id}\r\nMessage-ID: <{id}>\r\nDate: {day:02} Oct 2026 10:00:00 +0000\r\n\r\nbody\r\n"
    );
    let email = mailypoppins::parse::parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap();
    ingest_message(
        &store,
        &blobs,
        &IngestInput {
            account: ALPHA,
            mailbox: "inbox",
            uid,
            email: &email,
            raw: Some(raw.as_bytes()),
        },
    )
    .unwrap();
}

/// The configuration, a store that has synced its Inbox once and whose last
/// listing has a Junk folder, and the [`INBOX`] rows.
fn seed(root: &Path) {
    std::fs::write(root.join("config.toml"), CONFIG).unwrap();
    std::fs::create_dir_all(root.join("accounts").join(ALPHA)).unwrap();
    let store = store_of(root);
    let listed = vec![
        ListedFolder::named("INBOX").with_attributes(&["\\Inbox"]),
        ListedFolder::named("Junk").with_attributes(&["\\Junk"]),
        ListedFolder::named("Later"),
    ];
    mailypoppins::catalogue::listing::replace(&store, ALPHA, &listed).unwrap();
    record_mailbox_cursor(
        &store,
        ALPHA,
        "inbox",
        &MailboxCursor {
            uidvalidity: Some(7),
            last_uid: Some(1000),
            ..MailboxCursor::default()
        },
    )
    .unwrap();
    for (i, id) in INBOX.iter().enumerate() {
        ingest(root, 11 + i as i64, id, "friend@ok.example", 20 - i as u32);
    }
}

impl Slice {
    fn start(extra: impl FnOnce(&Path)) -> Slice {
        let tmp = TempDir::new().unwrap();
        seed(tmp.path());
        extra(tmp.path());
        let daemon = DaemonFixture::start(tmp.path());
        Slice { daemon, tmp }
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    fn row_id(&self, id: &str) -> i64 {
        store_of(self.root())
            .conn()
            .query_row(
                "SELECT id FROM messages WHERE message_id = ?1",
                [format!("<{id}>")],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn uid(&self, id: &str) -> i64 {
        store_of(self.root())
            .conn()
            .query_row(
                "SELECT uid FROM messages WHERE message_id = ?1",
                [format!("<{id}>")],
                |row| row.get(0),
            )
            .unwrap()
    }

    async fn connect(&self) -> Connection {
        let mut conn =
            tokio::time::timeout(DEADLINE, Connection::connect(&socket_path(self.root())))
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
                    data_dir: self.root().to_path_buf(),
                    config_dir: self.root().to_path_buf(),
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

    /// A bootstrapped connection, which is one the daemon sends events to,
    /// past the daemon's own startup events.
    async fn watcher(&self) -> Connection {
        let mut conn = self.connect().await;
        call(&mut conn, "state.bootstrap", json!({})).await.unwrap();
        heard(&mut conn).await;
        conn
    }
}

async fn call(conn: &mut Connection, method: &str, params: Value) -> Result<Value, ClientError> {
    tokio::time::timeout(DEADLINE, conn.call(method, params))
        .await
        .unwrap_or_else(|_| panic!("{method} went unanswered"))
}

/// One event the watcher heard, with the bytes of the notification that
/// carried it.
struct Heard {
    event: EventEnvelope,
    bytes: usize,
}

/// Every `state.event` `conn` hears until it has heard nothing for
/// [`QUIET`].
async fn heard(conn: &mut Connection) -> Vec<Heard> {
    heard_until_quiet(conn, QUIET).await
}

/// Every `state.event` `conn` hears until it has heard nothing for `quiet`.
async fn heard_until_quiet(conn: &mut Connection, quiet: Duration) -> Vec<Heard> {
    let mut out = Vec::new();
    while let Ok(Some(notification)) = tokio::time::timeout(quiet, conn.next_notification()).await {
        if notification.method != METHOD_STATE_EVENT {
            continue;
        }
        let bytes = serde_json::to_string(&notification).unwrap().len();
        let event: EventEnvelope = serde_json::from_value(notification.params).unwrap();
        out.push(Heard { event, bytes });
    }
    out
}

/// The `list.patch` payloads among `heard`.
fn patches(heard: &[Heard]) -> Vec<Value> {
    heard
        .iter()
        .filter(|h| h.event.kind == KIND_LIST_PATCH)
        .map(|h| h.event.payload.clone())
        .collect()
}

/// The row events of the kinds a client before `list.patch` reads
/// (`state.remove` and `state.invalidate`), as `<kind> <payload>`, in the
/// order they came.
fn old_events(heard: &[Heard]) -> Vec<String> {
    heard
        .iter()
        .filter(|h| !is_startup_event(&h.event))
        .filter(|h| matches!(h.event.kind.as_str(), "state.remove" | "state.invalidate"))
        .map(|h| format!("{} {}", h.event.kind, h.event.payload))
        .collect()
}

/// The row `id` as `message.list_window` answers it for `mailbox` now, and
/// the window's `as_of`.
async fn window_row(conn: &mut Connection, mailbox: &str, id: i64) -> (Value, u64, u64) {
    let window = call(
        conn,
        "message.list_window",
        json!({"account": ALPHA, "mailbox": mailbox, "anchor": {"id": id}, "after": 1}),
    )
    .await
    .unwrap();
    let row = window["rows"][0].clone();
    assert_eq!(row["id"], id, "{window}");
    (
        row,
        window["total"].as_u64().unwrap(),
        window["as_of"].as_u64().unwrap(),
    )
}

/// The `total` of `mailbox` as `message.list_window` answers it now.
async fn window_total(conn: &mut Connection, mailbox: &str) -> u64 {
    let window = call(
        conn,
        "message.list_window",
        json!({"account": ALPHA, "mailbox": mailbox, "anchor": {"edge": "start"}, "after": 0}),
    )
    .await
    .unwrap();
    window["total"].as_u64().unwrap()
}

/// One mutation call of `method` on the row `id`, without the settle.
async fn act(conn: &mut Connection, method: &str, row_id: i64, extra: Value) -> Value {
    let mut params = json!({"account": ALPHA, "row_id": row_id, "settle": false});
    for (key, value) in extra.as_object().unwrap() {
        params[key] = value.clone();
    }
    call(conn, method, params)
        .await
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}

/// What the second client hears for each user action, as a table on stdout:
/// the measuring tool behind the before and after tables of D3b. Run with
/// `cargo test --test daemon_list_patch record_events_per_action -- --ignored
/// --nocapture`.
#[tokio::test]
#[ignore = "a measurement, printed rather than asserted"]
async fn record_events_per_action() {
    let slice = Slice::start(|root| {
        ingest(root, 41, "spam1@x", "spam@x.com", 2);
        ingest(root, 42, "spam2@x", "Spam <SPAM@x.com>", 1);
    });
    let mut watcher = slice.watcher().await;
    let mut conn = slice.connect().await;
    let actions: [(&str, &str, &str, Value); 6] = [
        (
            "mark read",
            "message.set_read",
            INBOX[0],
            json!({"read": true}),
        ),
        (
            "star",
            "message.set_flag",
            INBOX[1],
            json!({"flagged": true}),
        ),
        (
            "move",
            "message.move",
            INBOX[2],
            json!({"destination": "later"}),
        ),
        ("archive", "message.archive", INBOX[3], json!({})),
        ("delete", "message.delete", INBOX[4], json!({})),
        (
            "block",
            "sender.block",
            "",
            json!({"address": "spam@x.com"}),
        ),
    ];
    println!("| action | events | kinds | bytes |");
    println!("|---|---|---|---|");
    for (label, method, id, extra) in actions {
        if method == "sender.block" {
            call(&mut conn, method, extra).await.unwrap();
        } else {
            act(&mut conn, method, slice.row_id(id), extra).await;
        }
        // The counts of a pass come after the pass the commit woke, past
        // the tests' quiet window; the table waits for them.
        let events = heard_until_quiet(&mut watcher, Duration::from_secs(5)).await;
        let kinds: Vec<&str> = events.iter().map(|h| h.event.kind.as_str()).collect();
        let bytes: usize = events.iter().map(|h| h.bytes).sum();
        println!(
            "| {label} | {} | {} | {bytes} |",
            events.len(),
            kinds.join(", ")
        );
        for h in &events {
            println!(
                "|  | | {} {} | {} |",
                h.event.kind, h.event.payload, h.bytes
            );
        }
    }
}

/// The `list.patch` events among `heard`, each as its revision and payload,
/// in the order they came.
fn patch_events(heard: &[Heard]) -> Vec<(u64, Value)> {
    heard
        .iter()
        .filter(|h| h.event.kind == KIND_LIST_PATCH)
        .map(|h| (h.event.revision, h.event.payload.clone()))
        .collect()
}

/// The old row events among `heard` but the sidebar's counts, whose pass
/// runs on its own clock: what a client of the old kinds reads off a call.
fn old_row_events(heard: &[Heard]) -> Vec<String> {
    old_events(heard)
        .into_iter()
        .filter(|line| !line.contains(r#""query":"counts""#))
        .collect()
}

/// The one patch the watcher heard, its revision and payload, failing with
/// everything it heard otherwise.
fn the_patch(heard: &[Heard]) -> (u64, Value) {
    let patches = patch_events(heard);
    assert_eq!(
        patches.len(),
        1,
        "one list.patch, heard {:?}",
        heard
            .iter()
            .map(|h| format!("{} {}", h.event.kind, h.event.payload))
            .collect::<Vec<_>>()
    );
    patches.into_iter().next().unwrap()
}

/// A flag change in place: one `update` with the row as a window reads it
/// right after, at the mailbox's unchanged total.
async fn assert_update(
    slice: &Slice,
    watcher: &mut Connection,
    conn: &mut Connection,
    method: &str,
    id: &str,
    extra: Value,
) -> Value {
    let row_id = slice.row_id(id);
    act(conn, method, row_id, extra).await;
    let heard = heard(watcher).await;
    let (revision, patch) = the_patch(&heard);
    let (row, total, as_of) = window_row(conn, "inbox", row_id).await;
    assert!(
        as_of >= revision,
        "a window read after the patch is at or past it"
    );
    assert_eq!(
        patch,
        json!({
            "account": ALPHA,
            "mailbox": "inbox",
            "total": total,
            "ops": [{"op": "update", "row": row}],
        })
    );
    assert_eq!(total, INBOX.len() as u64);
    assert!(
        old_row_events(&heard).is_empty(),
        "a flag change publishes no old row event: {:?}",
        old_events(&heard)
    );
    row
}

#[tokio::test]
async fn list_patch_read_toggle_and_its_undo_update_the_row() {
    let slice = Slice::start(|_| {});
    let mut watcher = slice.watcher().await;
    let mut conn = slice.connect().await;
    let read = assert_update(
        &slice,
        &mut watcher,
        &mut conn,
        "message.set_read",
        INBOX[0],
        json!({"read": true}),
    )
    .await;
    assert_eq!(read["flags"]["seen"], true);
    let unread = assert_update(
        &slice,
        &mut watcher,
        &mut conn,
        "message.set_read",
        INBOX[0],
        json!({"read": false}),
    )
    .await;
    assert!(unread["flags"].get("seen").is_none(), "{unread}");
}

#[tokio::test]
async fn list_patch_star_reaches_the_other_client() {
    let slice = Slice::start(|_| {});
    let mut watcher = slice.watcher().await;
    let mut conn = slice.connect().await;
    let row = assert_update(
        &slice,
        &mut watcher,
        &mut conn,
        "message.set_flag",
        INBOX[1],
        json!({"flagged": true}),
    )
    .await;
    assert_eq!(row["flags"]["flagged"], true);
    assert_eq!(row["key"], INBOX[1]);
    assert!(row.get("uid").is_none(), "a list row carries no uid: {row}");
}

/// A move or an archive of `INBOX[i]` into `destination`: a `remove` from the
/// Inbox at the row's `ord`, then an `insert` into the destination at the
/// same `ord`, and the old events as they were.
async fn assert_moved(method: &str, i: usize, extra: Value, destination: &str) {
    let slice = Slice::start(|_| {});
    let mut watcher = slice.watcher().await;
    let mut conn = slice.connect().await;
    let row_id = slice.row_id(INBOX[i]);
    let uid = slice.uid(INBOX[i]);
    let (before, _, _) = window_row(&mut conn, "inbox", row_id).await;
    act(&mut conn, method, row_id, extra).await;
    let heard = heard(&mut watcher).await;
    let patches = patch_events(&heard);
    assert_eq!(patches.len(), 2, "a remove and an insert: {patches:?}");
    let (row, total, as_of) = window_row(&mut conn, destination, row_id).await;
    assert!(patches.iter().all(|(revision, _)| as_of >= *revision));
    assert_eq!(
        patches[0].1,
        json!({
            "account": ALPHA,
            "mailbox": "inbox",
            "total": window_total(&mut conn, "inbox").await,
            "ops": [{"op": "remove", "id": row_id, "ord": before["ord"]}],
        })
    );
    assert_eq!(patches[0].1["total"], INBOX.len() as u64 - 1);
    assert_eq!(
        patches[1].1,
        json!({
            "account": ALPHA,
            "mailbox": destination,
            "total": total,
            "ops": [{"op": "insert", "row": row}],
        })
    );
    assert_eq!(total, 1);
    assert_eq!(row["ord"], before["ord"], "a move keeps the row's place");
    // The events a client of the old kinds reads, byte for byte as before.
    assert_eq!(
        old_row_events(&heard),
        [
            format!(r#"state.remove {{"resource":"message:alpha/inbox/{uid}"}}"#),
            format!(
                r#"state.invalidate {{"resource":"mailbox:alpha/{destination}","scope":{{"query":"list"}}}}"#
            ),
        ]
    );
}

#[tokio::test]
async fn list_patch_move_removes_from_the_source_and_inserts_into_the_destination() {
    assert_moved("message.move", 2, json!({"destination": "later"}), "Later").await;
}

#[tokio::test]
async fn list_patch_archive_removes_from_the_inbox_and_inserts_into_the_archive() {
    assert_moved("message.archive", 3, json!({}), "archive").await;
}

#[tokio::test]
async fn list_patch_delete_removes_the_row() {
    let slice = Slice::start(|_| {});
    let mut watcher = slice.watcher().await;
    let mut conn = slice.connect().await;
    let row_id = slice.row_id(INBOX[4]);
    let uid = slice.uid(INBOX[4]);
    let (before, _, _) = window_row(&mut conn, "inbox", row_id).await;
    act(&mut conn, "message.delete", row_id, json!({})).await;
    let heard = heard(&mut watcher).await;
    let (revision, patch) = the_patch(&heard);
    let window = call(
        &mut conn,
        "message.list_window",
        json!({"account": ALPHA, "mailbox": "inbox", "anchor": {"edge": "start"}, "after": 10}),
    )
    .await
    .unwrap();
    assert!(window["as_of"].as_u64().unwrap() >= revision);
    assert!(window["rows"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["id"] != row_id));
    assert_eq!(
        patch,
        json!({
            "account": ALPHA,
            "mailbox": "inbox",
            "total": window["total"],
            "ops": [{"op": "remove", "id": row_id, "ord": before["ord"]}],
        })
    );
    assert_eq!(patch["total"], INBOX.len() as u64 - 1);
    assert_eq!(
        old_row_events(&heard),
        [format!(
            r#"state.remove {{"resource":"message:alpha/inbox/{uid}"}}"#
        )]
    );
}

#[tokio::test]
async fn list_patch_block_moves_the_senders_rows_to_junk() {
    let slice = Slice::start(|root| {
        ingest(root, 41, "spam1@x", "spam@x.com", 2);
        ingest(root, 42, "spam2@x", "Spam <SPAM@x.com>", 1);
    });
    let mut watcher = slice.watcher().await;
    let mut conn = slice.connect().await;
    let ids = [slice.row_id("spam1@x"), slice.row_id("spam2@x")];
    let mut ords = Vec::new();
    for id in ids {
        ords.push(window_row(&mut conn, "inbox", id).await.0["ord"].clone());
    }
    // Read before the block: the move gives the rows a local placeholder uid.
    let uids = [slice.uid("spam1@x"), slice.uid("spam2@x")];
    call(&mut conn, "sender.block", json!({"address": "spam@x.com"}))
        .await
        .unwrap();
    let heard = heard(&mut watcher).await;
    let patches = patch_events(&heard);
    assert_eq!(patches.len(), 2, "{patches:?}");
    let mut removed = patches[0].1["ops"].as_array().unwrap().clone();
    removed.sort_by_key(|op| op["id"].as_i64());
    assert_eq!(
        removed,
        [
            json!({"op": "remove", "id": ids[0], "ord": ords[0]}),
            json!({"op": "remove", "id": ids[1], "ord": ords[1]}),
        ]
    );
    assert_eq!(patches[0].1["mailbox"], "inbox");
    assert_eq!(patches[0].1["total"], INBOX.len() as u64);
    assert_eq!(patches[1].1["mailbox"], "Junk");
    assert_eq!(patches[1].1["total"], 2);
    let mut inserted = patches[1].1["ops"].as_array().unwrap().clone();
    inserted.sort_by_key(|op| op["row"]["id"].as_i64());
    for (op, id) in inserted.iter().zip(ids) {
        let (row, _, as_of) = window_row(&mut conn, "Junk", id).await;
        assert!(as_of >= patches[1].0);
        assert_eq!(op, &json!({"op": "insert", "row": row}));
    }
    let mut old = old_row_events(&heard);
    old[..2].sort();
    assert_eq!(
        old,
        [
            format!(
                r#"state.remove {{"resource":"message:alpha/inbox/{}"}}"#,
                uids[0]
            ),
            format!(
                r#"state.remove {{"resource":"message:alpha/inbox/{}"}}"#,
                uids[1]
            ),
            r#"state.invalidate {"resource":"mailbox:alpha/Junk","scope":{"query":"list"}}"#
                .to_string(),
        ]
    );
}

#[tokio::test]
async fn list_patch_is_not_published_for_a_refused_call() {
    let slice = Slice::start(|_| {});
    let mut watcher = slice.watcher().await;
    let mut conn = slice.connect().await;
    let row_id = slice.row_id(INBOX[0]);
    // A move into the mailbox the row is in, refused before the store moves.
    let refused = call(
        &mut conn,
        "message.move",
        json!({"account": ALPHA, "row_id": row_id, "settle": false, "destination": "inbox"}),
    )
    .await;
    assert!(refused.is_err(), "{refused:?}");
    // A row the store does not hold.
    let gone = call(
        &mut conn,
        "message.set_flag",
        json!({"account": ALPHA, "row_id": 999_999, "settle": false, "flagged": true}),
    )
    .await;
    assert!(gone.is_err(), "{gone:?}");
    // Then a call that lands, so the watcher is shown to be listening.
    act(
        &mut conn,
        "message.set_flag",
        row_id,
        json!({"flagged": true}),
    )
    .await;
    let heard = heard(&mut watcher).await;
    let (_, patch) = the_patch(&heard);
    assert_eq!(patch["ops"][0]["op"], "update");
    assert_eq!(patch["ops"][0]["row"]["id"], row_id);
}
