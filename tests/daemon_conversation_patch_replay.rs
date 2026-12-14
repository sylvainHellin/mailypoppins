//! A client that holds the whole conversation list of every mailbox applies
//! each `conversation.patch` in order, as `docs/daemon-protocol.md`
//! describes, and ends with the rows and the order a fresh
//! `message.list_conversations` answers (D3h).
//!
//! The conversations span mailboxes: a thread with members in the Inbox,
//! Later and the Archive, one a block takes a member of into Junk. The
//! actions mix read and flag changes, moves, an archive, deletes, a block
//! and a move back out of Junk, each on a member of such a thread or on a
//! conversation of one.
//!
//! After each action the test waits for a barrier, a read toggle of a
//! sentinel alone in the Archive, whose `conversation.patch` the daemon
//! publishes after every patch of an earlier call: one publisher per account
//! takes the calls' jobs in turn.

mod support;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::listing::{
    ConversationPatch, ConversationPatchOp, ConversationRow, ConversationRowsChunk,
    MessageListStreamStarted, METHOD_MESSAGE_LIST_CONVERSATIONS,
};
use mp_protocol::note::NoteState;
use mp_protocol::{EventEnvelope, METHOD_MESSAGE_CONVERSATIONS, METHOD_STATE_EVENT};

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

/// Ingest `<id>` into `mailbox`, a reply to `<parent>` when one is named.
fn ingest(
    root: &Path,
    mailbox: &str,
    uid: i64,
    id: &str,
    parent: Option<&str>,
    from: &str,
    day: u32,
) {
    let dir = root.join("accounts").join(A);
    let store = store_of(root);
    let blobs = BlobStore::new(dir.join("blobs"));
    let reply = parent
        .map(|p| format!("In-Reply-To: <{p}>\r\nReferences: <{p}>\r\n"))
        .unwrap_or_default();
    let raw = format!(
        "From: {from}\r\nTo: alpha@example.com\r\nSubject: {id}\r\nMessage-ID: <{id}>\r\n\
         {reply}Date: {:02} Oct 2026 10:{:02}:00 +0000\r\n\r\nbody\r\n",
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
    let ok = "Friend <friend@ok.example>";
    let other = "Other <other@ok.example>";
    let spam = "Spam <spam@x.com>";
    // A thread across the Inbox, Later and the Archive.
    ingest(root, "inbox", 11, "t1r@x", None, ok, 10);
    ingest(root, "Later", 12, "t1a@x", Some("t1r@x"), other, 12);
    ingest(root, "archive", 13, "t1b@x", Some("t1a@x"), ok, 14);
    ingest(root, "inbox", 14, "t1c@x", Some("t1b@x"), other, 16);
    // A thread of the Inbox that a block reaches into.
    ingest(root, "inbox", 15, "t2r@x", None, ok, 20);
    ingest(root, "inbox", 16, "t2a@x", Some("t2r@x"), other, 22);
    ingest(root, "inbox", 17, "t2s@x", Some("t2a@x"), spam, 24);
    // Conversations of one.
    for i in 0..4 {
        ingest(
            root,
            "inbox",
            20 + i,
            &format!("s{i}@x"),
            None,
            ok,
            30 + i as u32,
        );
    }
    ingest(root, "inbox", 30, "sp0@x", None, spam, 5);
    ingest(root, "Later", 31, "l0@x", None, ok, 8);
    ingest(root, "archive", 40, SENTINEL, None, ok, 1);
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

    fn id_in(&self, mid: &str, mailbox: &str) -> i64 {
        store_of(self.tmp.path())
            .conn()
            .query_row(
                "SELECT id FROM messages WHERE message_id = ?1 AND mailbox = ?2 ORDER BY id",
                [format!("<{mid}>"), mailbox.to_string()],
                |r| r.get(0),
            )
            .unwrap_or_else(|e| panic!("{mid} in {mailbox}: {e}"))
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
            &[METHOD_MESSAGE_LIST_CONVERSATIONS],
            &[],
        )
        .await
        .unwrap();
        // The listings' finishes and the patches come as state events.
        call(&mut conn, "state.bootstrap", json!({})).await.unwrap();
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

/// `mailbox`'s conversations as `message.list_conversations` streams them.
async fn conversations(conn: &mut Connection, mailbox: &str) -> Vec<ConversationRow> {
    let answer = call(
        conn,
        METHOD_MESSAGE_LIST_CONVERSATIONS,
        json!({"account": A, "mailbox": mailbox}),
    )
    .await
    .unwrap();
    let started: MessageListStreamStarted = serde_json::from_value(answer).unwrap();
    let id = started.operation_id;
    let mut rows = Vec::new();
    loop {
        let n = tokio::time::timeout(DEADLINE, conn.next_notification())
            .await
            .expect("the listing within the deadline")
            .expect("an open connection");
        if n.method == METHOD_STATE_EVENT
            && n.params["kind"] == json!("operation.finished")
            && n.params["payload"]["operation_id"] == json!(id)
        {
            assert_eq!(n.params["payload"]["state"], json!("succeeded"));
            return rows;
        }
        if n.method == METHOD_MESSAGE_CONVERSATIONS {
            let chunk: ConversationRowsChunk = serde_json::from_value(n.params).unwrap();
            if chunk.operation_id == id {
                rows.extend(chunk.rows);
            }
        }
    }
}

fn ord(row: &ConversationRow) -> [i64; 2] {
    row.ord.expect("a listed conversation carries its ord")
}

/// Apply `ops` to `held` as `docs/daemon-protocol.md` says; true when they
/// ask for a reset (an op this client does not know is one too).
fn apply(held: &mut Vec<ConversationRow>, ops: Vec<ConversationPatchOp>) -> bool {
    let mut reset = false;
    for op in ops {
        match op {
            ConversationPatchOp::Remove { thread_id } => {
                held.retain(|row| row.thread_id != thread_id);
            }
            ConversationPatchOp::Set { thread_id, rows } => {
                held.retain(|row| row.thread_id != thread_id);
                for row in rows {
                    let at = held
                        .iter()
                        .position(|r| ord(r) < ord(&row))
                        .unwrap_or(held.len());
                    held.insert(at, row);
                }
            }
            ConversationPatchOp::Reset | ConversationPatchOp::Unknown => reset = true,
        }
    }
    reset
}

struct Client {
    held: BTreeMap<String, Vec<ConversationRow>>,
    patches: usize,
    resets: usize,
    sentinel: i64,
    sentinel_read: bool,
}

impl Client {
    async fn read(conn: &mut Connection, sentinel: i64) -> Client {
        let mut held = BTreeMap::new();
        for mb in MAILBOXES {
            held.insert(mb.to_string(), conversations(conn, mb).await);
        }
        Client {
            held,
            patches: 0,
            resets: 0,
            sentinel,
            sentinel_read: false,
        }
    }

    /// Apply one event; true when it is the sentinel's conversation patch.
    async fn absorb(&mut self, e: &EventEnvelope, conn: &mut Connection) -> bool {
        if e.kind != "conversation.patch" {
            return false;
        }
        let patch: ConversationPatch = serde_json::from_value(e.payload.clone()).unwrap();
        assert_eq!(patch.account, A);
        let barrier = patch.mailbox == "archive"
            && patch.ops.iter().any(|op| match op {
                ConversationPatchOp::Set { rows, .. } => rows.iter().any(|r| {
                    r.latest.id == self.sentinel && r.latest.flags.seen == self.sentinel_read
                }),
                _ => false,
            });
        let held = self
            .held
            .get_mut(&patch.mailbox)
            .unwrap_or_else(|| panic!("a patch for {}, which no list holds", patch.mailbox));
        self.patches += 1;
        if apply(held, patch.ops) {
            self.resets += 1;
            *held = conversations(conn, &patch.mailbox).await;
        }
        barrier
    }

    /// Toggle the sentinel's read flag and apply every event up to its
    /// conversation patch.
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
                .expect("the sentinel's conversation patch within the deadline")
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
            let fresh = conversations(conn, mb).await;
            let held = &self.held[mb];
            let keys = |rows: &[ConversationRow]| {
                rows.iter().map(|r| r.thread_id.clone()).collect::<Vec<_>>()
            };
            if keys(held) != keys(&fresh) {
                out.push(format!(
                    "{label}: {mb} conversations or order differ: held {:?} fresh {:?}",
                    keys(held),
                    keys(&fresh)
                ));
                continue;
            }
            for (h, f) in held.iter().zip(&fresh) {
                if h != f {
                    out.push(format!("{label}: {mb} row differs: held {h:?} fresh {f:?}"));
                }
            }
        }
        out
    }
}

#[tokio::test]
async fn conversation_patch_replay_equals_a_fresh_listing() {
    let s = Slice::start();
    let mut watcher = s.connect().await;
    let mut conn = s.connect().await;
    let mut client = Client::read(&mut conn, s.id_in(SENTINEL, "archive")).await;
    assert!(
        client.held["inbox"]
            .iter()
            .any(|r| r.member_ids.len() == 2 && r.count == 4),
        "the seeded thread spans mailboxes: {:#?}",
        client.held["inbox"]
    );
    // (method, Message-ID, its mailbox, extra params)
    let steps: Vec<(&str, &str, &str, Value)> = vec![
        ("message.set_read", "t1c@x", "inbox", json!({"read": true})),
        (
            "message.set_flag",
            "t1a@x",
            "Later",
            json!({"flagged": true}),
        ),
        ("message.set_read", "t1r@x", "inbox", json!({"read": true})),
        // A write that changes nothing.
        ("message.set_read", "t1r@x", "inbox", json!({"read": true})),
        (
            "message.move",
            "t1c@x",
            "inbox",
            json!({"destination": "later"}),
        ),
        ("message.archive", "t1r@x", "inbox", json!({})),
        ("message.delete", "t1b@x", "archive", json!({})),
        ("message.delete", "s0@x", "inbox", json!({})),
        (
            "message.move",
            "l0@x",
            "Later",
            json!({"destination": "inbox"}),
        ),
        (
            "message.set_flag",
            "s1@x",
            "inbox",
            json!({"flagged": true}),
        ),
        (
            "message.move",
            "t1a@x",
            "Later",
            json!({"destination": "inbox"}),
        ),
    ];
    let mut mismatches = Vec::new();
    for (method, mid, mb, extra) in steps {
        let id = s.id_in(mid, mb);
        act(&mut conn, method, id, extra.clone()).await;
        client.barrier(&mut watcher, &mut conn).await;
        let label = format!("{method} {mid} {extra}");
        mismatches.extend(client.diff(&mut conn, &label).await);
    }
    // A block that takes a thread member and a conversation of one into Junk.
    call(&mut conn, "sender.block", json!({"address": "spam@x.com"}))
        .await
        .unwrap();
    client.barrier(&mut watcher, &mut conn).await;
    mismatches.extend(client.diff(&mut conn, "block spam@x.com").await);
    // The thread member moved back out of Junk, then its parent deleted.
    let back = s.id_in("t2s@x", "Junk");
    act(
        &mut conn,
        "message.move",
        back,
        json!({"destination": "inbox"}),
    )
    .await;
    client.barrier(&mut watcher, &mut conn).await;
    mismatches.extend(client.diff(&mut conn, "move t2s back").await);
    let parent = s.id_in("t2a@x", "inbox");
    act(&mut conn, "message.delete", parent, json!({})).await;
    client.barrier(&mut watcher, &mut conn).await;
    mismatches.extend(client.diff(&mut conn, "delete t2a").await);

    assert!(
        client.patches > 0,
        "the daemon published conversation patches"
    );
    assert_eq!(client.resets, 0, "no step here is past the limits");
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

/// D3j: a note set, closed and cleared on a thread member, and a reply draft written
/// and discarded on another, each publish the `conversation.patch` of the
/// conversation whose `note` or `has_draft` they change, so the held list
/// ends equal to a fresh listing after each.
#[tokio::test]
async fn conversation_patch_a_note_and_a_reply_draft_publish_their_conversations() {
    let s = Slice::start();
    let mut watcher = s.connect().await;
    let mut conn = s.connect().await;
    let mut client = Client::read(&mut conn, s.id_in(SENTINEL, "archive")).await;
    let mut mismatches = Vec::new();

    let note = call(
        &mut conn,
        "note.set",
        json!({"account": A, "text": "Summarize it.", "selector": "mp://alpha/inbox/t1c@x"}),
    )
    .await
    .unwrap();
    client.barrier(&mut watcher, &mut conn).await;
    mismatches.extend(client.diff(&mut conn, "note.set t1c").await);
    assert!(
        client.held["inbox"].iter().any(|r| r.note.is_some()),
        "the note shows on its conversation: {:#?}",
        client.held["inbox"]
    );
    // Closing it keeps a note on the member but changes the row's `note`:
    // only a published `set` brings the held row to the done state.
    call(
        &mut conn,
        "note.done",
        json!({"id": note["id"], "result": "answered"}),
    )
    .await
    .unwrap();
    client.barrier(&mut watcher, &mut conn).await;
    mismatches.extend(client.diff(&mut conn, "note.done t1c").await);
    assert!(
        client.held["inbox"]
            .iter()
            .any(|r| r.note == Some(NoteState::Done)),
        "the closed note shows on its conversation: {:#?}",
        client.held["inbox"]
    );
    call(&mut conn, "note.clear", json!({"id": note["id"]}))
        .await
        .unwrap();
    client.barrier(&mut watcher, &mut conn).await;
    mismatches.extend(client.diff(&mut conn, "note.clear t1c").await);

    let source = s.id_in("t2a@x", "inbox");
    let draft = call(
        &mut conn,
        "draft.reply",
        json!({"account": A, "source": {"row_id": source}}),
    )
    .await
    .unwrap();
    client.barrier(&mut watcher, &mut conn).await;
    mismatches.extend(client.diff(&mut conn, "draft.reply t2a").await);
    assert!(
        client.held["inbox"].iter().any(|r| r.has_draft),
        "the reply shows on its conversation: {:#?}",
        client.held["inbox"]
    );
    call(
        &mut conn,
        "draft.discard",
        json!({"account": A, "id": draft["id"]}),
    )
    .await
    .unwrap();
    client.barrier(&mut watcher, &mut conn).await;
    mismatches.extend(client.diff(&mut conn, "draft.discard").await);

    assert_eq!(client.resets, 0, "a note or a draft names its conversation");
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}
