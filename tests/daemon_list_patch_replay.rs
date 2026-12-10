//! A client that holds whole windows of every mailbox applies each
//! `list.patch` in order, as `docs/daemon-protocol.md` describes, and ends
//! with the rows, the order and the `total` a fresh `message.list_window`
//! answers (D3b, criterion 2).
//!
//! The actions mix flag changes, moves, archives and deletes, rows without a
//! date, twins (two copies of one message in one mailbox) gained and lost by
//! a move, a delete and a block, a block of 250 rows (a `reset`) and two
//! clients writing one row at once.
//!
//! No wait here hopes for quiet: after each action the test waits for a
//! barrier, a read toggle of a sentinel row whose patch the daemon publishes
//! after every patch of an earlier call, since one publisher per account
//! takes the calls' patches in turn. The two writers' race is checked for its
//! end state, which holds for any interleaving.

mod support;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::{EventEnvelope, METHOD_STATE_EVENT};

use mailypoppins::catalogue::ListedFolder;
use mailypoppins::ingest::{ingest_message, record_mailbox_cursor, IngestInput, MailboxCursor};
use mailypoppins::store::{BlobStore, Store};

use support::parity::{socket_path, DaemonFixture};

/// How long any one answer or barrier may take: a bound, never a pace.
const DEADLINE: Duration = Duration::from_secs(60);
const A: &str = "alpha";
const MAILBOXES: [&str; 4] = ["inbox", "Later", "archive", "Junk"];
/// The row the barrier toggles, alone in the Archive at the start.
const SENTINEL: &str = "sentinel@x";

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

fn store_of(root: &Path) -> Store {
    Store::open(root.join("accounts").join(A).join("store.sqlite3")).unwrap()
}

fn ingest(root: &Path, mailbox: &str, uid: i64, id: &str, from: &str, day: u32) {
    let dir = root.join("accounts").join(A);
    let store = store_of(root);
    let blobs = BlobStore::new(dir.join("blobs"));
    let raw = format!(
        "From: {from}\r\nTo: alpha@example.com\r\nSubject: {id}\r\nMessage-ID: <{id}>\r\n\
         Date: {:02} Oct 2026 10:{:02}:00 +0000\r\n\r\nbody\r\n",
        1 + day % 28,
        day % 60
    );
    let email = mailypoppins::parse::parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap();
    ingest_message(
        &store,
        &blobs,
        &IngestInput {
            account: A,
            mailbox,
            uid,
            email: &email,
            raw: Some(raw.as_bytes()),
        },
    )
    .unwrap();
}

fn seed(root: &Path) {
    std::fs::write(root.join("config.toml"), CONFIG).unwrap();
    std::fs::create_dir_all(root.join("accounts").join(A)).unwrap();
    let store = store_of(root);
    let listed = vec![
        ListedFolder::named("INBOX").with_attributes(&["\\Inbox"]),
        ListedFolder::named("Junk").with_attributes(&["\\Junk"]),
        ListedFolder::named("Later"),
        ListedFolder::named("Archive").with_attributes(&["\\Archive"]),
    ];
    mailypoppins::catalogue::listing::replace(&store, A, &listed).unwrap();
    for mailbox in MAILBOXES {
        let cursor = MailboxCursor {
            uidvalidity: Some(7),
            last_uid: Some(100_000),
            ..MailboxCursor::default()
        };
        record_mailbox_cursor(&store, A, mailbox, &cursor).unwrap();
    }
    let mut uid = 10;
    let mut next = || {
        uid += 1;
        uid
    };
    let ok = "friend@ok.example";
    for i in 0..10 {
        ingest(root, "inbox", next(), &format!("m{i}@x"), ok, 40 - i);
    }
    for i in 0..3 {
        ingest(root, "inbox", next(), &format!("u{i}@x"), ok, 5);
    }
    for i in 0..3 {
        ingest(
            root,
            "inbox",
            next(),
            &format!("spam{i}@x"),
            "Spam <spam@x.com>",
            7 + i,
        );
    }
    for i in 0..250 {
        ingest(
            root,
            "inbox",
            next(),
            &format!("bulk{i}@x"),
            "bulk@x.com",
            i,
        );
    }
    for i in 0..3 {
        ingest(root, "Later", next(), &format!("l{i}@x"), ok, 9 + i);
    }
    // A second copy of m6 in Later, moved into the Inbox beside its twin.
    ingest(root, "Later", next(), "m6@x", ok, 34);
    // A twin pair in the Inbox, one of which is deleted.
    ingest(root, "inbox", next(), "t1@x", ok, 21);
    ingest(root, "Later", next(), "t1@x", ok, 21);
    // A copy of spam0 already in Junk, which the block gives a twin.
    ingest(root, "Junk", next(), "spam0@x", "Spam <spam@x.com>", 7);
    ingest(root, "archive", next(), SENTINEL, ok, 1);
    // Ingest keeps one copy of a message per mailbox: the second t1 joins
    // the first as the copy a move would have left there.
    store
        .conn()
        .execute(
            "UPDATE messages SET mailbox = 'inbox', uid = 99999 \
             WHERE message_id = '<t1@x>' AND mailbox = 'Later'",
            [],
        )
        .unwrap();
    store
        .conn()
        .execute(
            "UPDATE messages SET date_sort = NULL \
             WHERE message_id IN ('<u0@x>', '<u1@x>', '<u2@x>')",
            [],
        )
        .unwrap();
}

struct Slice {
    #[allow(dead_code)]
    daemon: DaemonFixture,
    tmp: TempDir,
}

impl Slice {
    fn start() -> Slice {
        let tmp = TempDir::new().unwrap();
        seed(tmp.path());
        let daemon = DaemonFixture::start(tmp.path());
        Slice { daemon, tmp }
    }

    /// The ids of the copies of `mid` in `mailbox`, oldest first.
    fn ids_in(&self, mid: &str, mailbox: &str) -> Vec<i64> {
        let store = store_of(self.tmp.path());
        let mut stmt = store
            .conn()
            .prepare("SELECT id FROM messages WHERE message_id = ?1 AND mailbox = ?2 ORDER BY id")
            .unwrap();
        let ids = stmt
            .query_map([format!("<{mid}>"), mailbox.to_string()], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        ids
    }

    fn id_in(&self, mid: &str, mailbox: &str) -> i64 {
        self.ids_in(mid, mailbox)[0]
    }

    async fn connect(&self) -> Connection {
        let mut conn = Connection::connect(&socket_path(self.tmp.path()))
            .await
            .unwrap();
        conn.initialize(
            ClientInfo {
                kind: ClientKind::Cli,
                app_version: env!("CARGO_PKG_VERSION").to_string(),
            },
            Identity {
                data_dir: self.tmp.path().to_path_buf(),
                config_dir: self.tmp.path().to_path_buf(),
            },
            &[],
            &[],
        )
        .await
        .unwrap();
        conn
    }
}

async fn call(conn: &mut Connection, method: &str, params: Value) -> Result<Value, ClientError> {
    tokio::time::timeout(DEADLINE, conn.call(method, params))
        .await
        .unwrap_or_else(|_| panic!("{method} unanswered"))
}

async fn act(conn: &mut Connection, method: &str, id: i64, extra: Value) -> Value {
    let mut params = json!({"account": A, "row_id": id, "settle": false});
    for (k, v) in extra.as_object().unwrap() {
        params[k] = v.clone();
    }
    call(conn, method, params)
        .await
        .unwrap_or_else(|e| panic!("{method} {id} {extra}: {e:?}"))
}

#[derive(Debug, Clone, PartialEq)]
struct Held {
    rows: Vec<Value>,
    total: u64,
    as_of: u64,
}

async fn window(conn: &mut Connection, mailbox: &str) -> Held {
    let w = call(
        conn,
        "message.list_window",
        json!({"account": A, "mailbox": mailbox, "anchor": {"edge": "start"}, "after": 1000}),
    )
    .await
    .unwrap();
    Held {
        rows: w["rows"].as_array().unwrap().clone(),
        total: w["total"].as_u64().unwrap(),
        as_of: w["as_of"].as_u64().unwrap(),
    }
}

fn ord(v: &Value) -> (i64, i64) {
    (v["ord"][0].as_i64().unwrap(), v["ord"][1].as_i64().unwrap())
}

/// Apply one patch as `docs/daemon-protocol.md` says; true when it asks for
/// a reset (an `op` this client does not know is one too).
fn apply(held: &mut Held, patch: &Value) -> bool {
    let mut reset = false;
    for op in patch["ops"].as_array().unwrap() {
        match op["op"].as_str().unwrap() {
            "remove" => held.rows.retain(|r| r["id"] != op["id"]),
            kind @ ("insert" | "update") => {
                let row = &op["row"];
                let had = held.rows.iter().any(|r| r["id"] == row["id"]);
                if kind == "update" && !had {
                    continue;
                }
                held.rows.retain(|r| r["id"] != row["id"]);
                let at = held
                    .rows
                    .iter()
                    .position(|r| ord(r) < ord(row))
                    .unwrap_or(held.rows.len());
                held.rows.insert(at, row.clone());
            }
            _ => reset = true,
        }
    }
    held.total = patch["total"].as_u64().expect("a patch carries its total");
    reset
}

struct Client {
    held: BTreeMap<String, Held>,
    applied: usize,
    resets: usize,
    sentinel: i64,
    sentinel_read: bool,
}

impl Client {
    async fn read(conn: &mut Connection, sentinel: i64) -> Client {
        let mut held = BTreeMap::new();
        for mb in MAILBOXES {
            held.insert(mb.to_string(), window(conn, mb).await);
        }
        Client {
            held,
            applied: 0,
            resets: 0,
            sentinel,
            sentinel_read: false,
        }
    }

    /// Apply one event; true when it is the sentinel's patch.
    async fn absorb(&mut self, e: &EventEnvelope, conn: &mut Connection) -> bool {
        if e.kind != "list.patch" {
            return false;
        }
        assert_eq!(e.payload["account"], A);
        let mb = e.payload["mailbox"].as_str().unwrap().to_string();
        let held = self
            .held
            .get_mut(&mb)
            .unwrap_or_else(|| panic!("a patch for {mb}, which no window holds"));
        let ops = e.payload["ops"].as_array().unwrap();
        let barrier = ops.iter().any(|op| {
            op["row"]["id"] == self.sentinel
                && op["row"]["flags"]["seen"].as_bool().unwrap_or(false) == self.sentinel_read
        });
        if e.revision > held.as_of {
            self.applied += 1;
            if apply(held, &e.payload) {
                self.resets += 1;
                *held = window(conn, &mb).await;
            }
        }
        barrier
    }

    /// Toggle the sentinel's read flag and apply every event up to its patch,
    /// which the daemon publishes after every patch of an earlier call.
    async fn barrier(&mut self, watcher: &mut Connection, conn: &mut Connection) {
        self.sentinel_read = !self.sentinel_read;
        act(
            conn,
            "message.set_read",
            self.sentinel,
            json!({"read": self.sentinel_read}),
        )
        .await;
        loop {
            let n = tokio::time::timeout(DEADLINE, watcher.next_notification())
                .await
                .expect("the sentinel's patch within the deadline")
                .expect("an open watcher");
            if n.method != METHOD_STATE_EVENT {
                continue;
            }
            let e: EventEnvelope = serde_json::from_value(n.params).unwrap();
            if self.absorb(&e, conn).await {
                return;
            }
        }
    }

    async fn diff(&self, conn: &mut Connection, label: &str) -> Vec<String> {
        let mut out = Vec::new();
        for mb in MAILBOXES {
            let fresh = window(conn, mb).await;
            let held = &self.held[mb];
            if held.total != fresh.total {
                out.push(format!(
                    "{label}: {mb} total held {} fresh {}",
                    held.total, fresh.total
                ));
            }
            let ids = |rows: &[Value]| rows.iter().map(|r| r["id"].clone()).collect::<Vec<_>>();
            if ids(&held.rows) != ids(&fresh.rows) {
                out.push(format!(
                    "{label}: {mb} ids or order differ: held {:?} fresh {:?}",
                    ids(&held.rows),
                    ids(&fresh.rows)
                ));
                continue;
            }
            for (h, f) in held.rows.iter().zip(&fresh.rows) {
                if h != f {
                    out.push(format!("{label}: {mb} row differs: held {h} fresh {f}"));
                }
            }
        }
        out
    }
}

async fn bootstrapped(s: &Slice) -> Connection {
    let mut watcher = s.connect().await;
    call(&mut watcher, "state.bootstrap", json!({}))
        .await
        .unwrap();
    watcher
}

#[tokio::test]
async fn list_patch_replay_equals_a_fresh_window() {
    let s = Slice::start();
    let mut watcher = bootstrapped(&s).await;
    let mut conn = s.connect().await;
    let mut client = Client::read(&mut conn, s.id_in(SENTINEL, "archive")).await;
    let mut mismatches = Vec::new();
    let m = |i: usize| format!("m{i}@x");
    // (method, Message-ID, its mailbox, which copy, extra params)
    let steps: Vec<(&str, String, &str, usize, Value)> = vec![
        ("message.set_read", m(1), "inbox", 0, json!({"read": true})),
        (
            "message.set_flag",
            m(2),
            "inbox",
            0,
            json!({"flagged": true}),
        ),
        // A write that changes nothing.
        (
            "message.set_flag",
            m(2),
            "inbox",
            0,
            json!({"flagged": true}),
        ),
        (
            "message.move",
            m(3),
            "inbox",
            0,
            json!({"destination": "later"}),
        ),
        (
            "message.move",
            m(3),
            "Later",
            0,
            json!({"destination": "inbox"}),
        ),
        ("message.archive", m(4), "inbox", 0, json!({})),
        ("message.delete", m(5), "inbox", 0, json!({})),
        (
            "message.set_read",
            "u0@x".into(),
            "inbox",
            0,
            json!({"read": true}),
        ),
        (
            "message.move",
            "u1@x".into(),
            "inbox",
            0,
            json!({"destination": "later"}),
        ),
        ("message.delete", "u2@x".into(), "inbox", 0, json!({})),
        (
            "message.move",
            "l0@x".into(),
            "Later",
            0,
            json!({"destination": "inbox"}),
        ),
        ("message.set_read", m(1), "inbox", 0, json!({"read": false})),
        ("message.set_read", m(7), "inbox", 0, json!({"read": false})),
        // Twins: the Later copy of m6 joins the Inbox copy, then leaves it.
        (
            "message.move",
            m(6),
            "Later",
            0,
            json!({"destination": "inbox"}),
        ),
        ("message.archive", m(6), "inbox", 1, json!({})),
        // and one of a pair in the Inbox is deleted.
        ("message.delete", "t1@x".into(), "inbox", 1, json!({})),
    ];
    for (method, mid, mb, copy, extra) in steps {
        let id = s.ids_in(&mid, mb)[copy];
        act(&mut conn, method, id, extra.clone()).await;
        client.barrier(&mut watcher, &mut conn).await;
        let label = format!("{method} {mid} {extra}");
        mismatches.extend(client.diff(&mut conn, &label).await);
    }
    // A block that gives spam0 a twin in Junk, then one of 250 rows: a reset.
    for addr in ["spam@x.com", "bulk@x.com"] {
        call(&mut conn, "sender.block", json!({"address": addr}))
            .await
            .unwrap();
        client.barrier(&mut watcher, &mut conn).await;
        mismatches.extend(client.diff(&mut conn, &format!("block {addr}")).await);
    }
    // A move out of Junk that takes spam0's twin away again.
    let spam = s.ids_in("spam0@x", "Junk")[1];
    act(
        &mut conn,
        "message.move",
        spam,
        json!({"destination": "inbox"}),
    )
    .await;
    client.barrier(&mut watcher, &mut conn).await;
    mismatches.extend(client.diff(&mut conn, "move spam0 back").await);
    assert!(client.resets >= 1, "the block of 250 rows is a reset");
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// Two clients star and unstar one row at once: whatever order their calls
/// commit and publish in, the held row ends as the store holds it.
#[tokio::test]
async fn list_patch_replay_of_two_writers_on_one_row_ends_fresh() {
    let s = Slice::start();
    let mut watcher = bootstrapped(&s).await;
    let mut a = s.connect().await;
    let mut b = s.connect().await;
    let mut reader = s.connect().await;
    let mut client = Client::read(&mut reader, s.id_in(SENTINEL, "archive")).await;
    let id = s.id_in("m0@x", "inbox");
    for i in 0..40 {
        tokio::join!(
            act(
                &mut a,
                "message.set_flag",
                id,
                json!({"flagged": i % 2 == 0})
            ),
            act(
                &mut b,
                "message.set_flag",
                id,
                json!({"flagged": i % 2 == 1})
            ),
        );
    }
    client.barrier(&mut watcher, &mut reader).await;
    let mismatches = client.diff(&mut reader, "two writers").await;
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}
