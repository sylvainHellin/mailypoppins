//! The notes on mail over a real socket, and `mp notes` in front of them
//! (PERSO-315).
//!
//! The file, its order and the batch prompt are unit-tested beside their code
//! (`src/daemon/notes.rs`, whose snapshot pins the prompt); this file pins
//! what a client sees: each `note.*` answer and refusal, the `note.changed`
//! every write publishes, the `note` a message listing row and a draft row
//! carry, the notes outliving a rebuilt store, and the CLI's verbs.
//!
//! One account with a server and no credentials, on the discard port with the
//! scheduler off, so nothing ever connects; its store holds two Inbox
//! messages, and its drafts directory one draft.

mod support;

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::events::{
    KIND_CONVERSATION_PATCH, KIND_DRAFT_CHANGED, KIND_INVALIDATE, KIND_NOTE_CHANGED,
};
use mp_protocol::note::{Note, NoteExport, NoteListing, NoteState};

use mailypoppins::ingest::{ingest_message, record_mailbox_cursor, IngestInput, MailboxCursor};
use mailypoppins::store::{BlobStore, Store};

use support::events::{next_domain_event, next_event};
use support::parity::{socket_path, DaemonFixture};

const DEADLINE: Duration = Duration::from_secs(20);
const ACCOUNT: &str = "alpha";
const THESIS: &str = "mp://alpha/inbox/thesis@tum.de";
const BUDGET: &str = "mp://alpha/inbox/budget@tum.de";
const DRAFT: &str = "mp://alpha/drafts/a3f9c2e1b4d5f607";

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
"#;

/// A seeded root and a daemon serving it. The field order is the drop order.
struct Slice {
    daemon: DaemonFixture,
    tmp: TempDir,
}

fn store_path(root: &Path) -> std::path::PathBuf {
    root.join("accounts").join(ACCOUNT).join("store.sqlite3")
}

/// Ingest one Inbox message; its Message-ID is `<id>`.
fn ingest(root: &Path, uid: i64, id: &str, from: &str, subject: &str) {
    ingest_raw(
        root,
        uid,
        &format!(
            "From: {from}\r\nTo: alpha@example.com\r\nSubject: {subject}\r\nMessage-ID: <{id}>\r\nDate: Mon, 16 Nov 2026 09:00:00 +0100\r\n\r\nbody\r\n"
        ),
    );
}

/// Ingest one Inbox message from its raw bytes.
fn ingest_raw(root: &Path, uid: i64, raw: &str) {
    let dir = root.join("accounts").join(ACCOUNT);
    let store = Store::open(store_path(root)).unwrap();
    let blobs = BlobStore::new(dir.join("blobs"));
    let email = mailypoppins::parse::parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap();
    ingest_message(
        &store,
        &blobs,
        &IngestInput {
            account: ACCOUNT,
            mailbox: "inbox",
            uid,
            email: &email,
            raw: Some(raw.as_bytes()),
        },
    )
    .unwrap();
}

/// The configuration, a synced store holding the two messages, and the draft.
fn seed(root: &Path, config: &str) {
    std::fs::write(root.join("config.toml"), config).unwrap();
    let dir = root.join("accounts").join(ACCOUNT);
    std::fs::create_dir_all(dir.join("drafts")).unwrap();
    let store = Store::open(store_path(root)).unwrap();
    record_mailbox_cursor(
        &store,
        ACCOUNT,
        "inbox",
        &MailboxCursor {
            uidvalidity: Some(7),
            last_uid: Some(10),
            ..MailboxCursor::default()
        },
    )
    .unwrap();
    ingest(
        root,
        1,
        "thesis@tum.de",
        "Stefan Fuchs <stefan.fuchs@tum.de>",
        "Master Thesis Presentation",
    );
    ingest(
        root,
        2,
        "budget@tum.de",
        "Jana Weber <jana@tum.de>",
        "Budget",
    );
    std::fs::write(
        dir.join("drafts").join("2026-11-16-review.md"),
        "---\nid: a3f9c2e1b4d5f607\nto: Ada Lovelace <ada@example.com>\nsubject: \"Re: Review\"\nstatus: draft\n---\n\nThanks, Ada.\n",
    )
    .unwrap();
}

impl Slice {
    fn start() -> Slice {
        Slice::with_config(CONFIG)
    }

    fn with_config(config: &str) -> Slice {
        let tmp = TempDir::new().unwrap();
        seed(tmp.path(), config);
        let daemon = DaemonFixture::start(tmp.path());
        Slice { daemon, tmp }
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    /// Stop the daemon, let `change` edit the root it served, and start a
    /// daemon over it again: the store is the daemon's while it runs.
    fn restarted(self, change: impl FnOnce(&Path)) -> Slice {
        let Slice { daemon, tmp } = self;
        daemon.stop();
        change(tmp.path());
        let daemon = DaemonFixture::start(tmp.path());
        Slice { daemon, tmp }
    }

    /// A root whose account syncs with `server`, which takes its password:
    /// one machine of two sharing a mail server. A secrets file that does not
    /// open fails the test rather than skipping it.
    fn on_server(server: &support::fake_imap::RejectingImapServer) -> Slice {
        use mailypoppins::secrets::{EncryptedFileBackend, SecretsBackend};

        let tmp = TempDir::new().unwrap();
        let config = CONFIG.replacen(
            "port = 9\n",
            &format!("port = {}\naccept_invalid_certs = true\n", server.port()),
            1,
        );
        seed(tmp.path(), &config);
        EncryptedFileBackend::open(tmp.path().join("secrets.enc"))
            .expect("the sandbox's secrets file opens")
            .set("imap-password-alpha", "hunter2")
            .expect("the sandbox's secrets file takes the password");
        let daemon = DaemonFixture::start(tmp.path());
        Slice { daemon, tmp }
    }

    async fn connect(&self) -> Connection {
        connect(self.root()).await
    }

    /// `mp notes <args>` against the daemon, which must route.
    fn mp(&self, args: &[&str]) -> (String, String, Option<i32>) {
        let out = self.daemon.mp_routed(args);
        (
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
            out.status.code(),
        )
    }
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

async fn call(conn: &mut Connection, method: &str, params: Value) -> Result<Value, ClientError> {
    tokio::time::timeout(DEADLINE, conn.call(method, params))
        .await
        .unwrap_or_else(|_| panic!("{method} went unanswered"))
}

async fn ok(conn: &mut Connection, method: &str, params: Value) -> Value {
    call(conn, method, params)
        .await
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}

/// The refusal's code and sentence.
async fn refused(conn: &mut Connection, method: &str, params: Value) -> (i32, String) {
    match call(conn, method, params).await {
        Err(ClientError::Rpc(error)) => (error.code, error.message),
        other => panic!("{method} was not refused: {other:?}"),
    }
}

/// The next `note.changed` on a bootstrapped connection.
async fn next_notes_event(conn: &mut Connection) -> NoteListing {
    loop {
        let event = next_event(conn, DEADLINE, "note.changed").await;
        if event.kind == KIND_NOTE_CHANGED {
            return serde_json::from_value(event.payload).unwrap();
        }
    }
}

/// Bootstrap `conn` and hold it until the daemon's start has announced the
/// seeded state: the draft and the Inbox's counts.
///
/// Both land a while after the socket answers, each once. The draft watcher
/// announces a draft already on disk at its first settle, a poll and a
/// debounce after the start, with a `draft.changed` (PERSO-405). The
/// drainer's first drain, a quiet period after the runtime starts, publishes
/// the counts of every mailbox whose store counts differ from the
/// configuration's zero seed, which is the Inbox and its seeded messages,
/// with a counts `state.invalidate` (PERSO-417). A connection that
/// bootstrapped before either hears it later, in the middle of whatever the
/// test waits for; one that bootstrapped after it holds it in its snapshot
/// and hears nothing.
async fn bootstrap_past_the_start(conn: &mut Connection) {
    let id = DRAFT.rsplit('/').next().unwrap();
    let bootstrap = ok(conn, "state.bootstrap", json!({})).await;
    let snapshot = &bootstrap["snapshot"];
    let mut draft_owed = !snapshot["drafts"][ACCOUNT]
        .as_array()
        .unwrap_or_else(|| panic!("the snapshot carries the drafts of {ACCOUNT}: {bootstrap}"))
        .iter()
        .any(|row| row["id"] == id);
    let inbox = snapshot["mailboxes"][ACCOUNT]
        .as_array()
        .unwrap_or_else(|| panic!("the snapshot carries the mailboxes of {ACCOUNT}: {bootstrap}"))
        .iter()
        .find(|row| row["slug"] == "inbox")
        .unwrap_or_else(|| panic!("the snapshot carries the Inbox: {bootstrap}"));
    let mut counts_owed = inbox["total"] == json!(0);
    let counts = format!("mailbox:{ACCOUNT}/inbox");
    while draft_owed || counts_owed {
        let event = next_domain_event(conn, DEADLINE, "the seeded state's announcement").await;
        if event.kind == KIND_DRAFT_CHANGED && event.payload["id"] == id {
            draft_owed = false;
        }
        if event.kind == KIND_INVALIDATE
            && event.payload["resource"] == counts.as_str()
            && event.payload["scope"] == json!({"query": "counts"})
        {
            counts_owed = false;
        }
    }
}

fn note(value: Value) -> Note {
    serde_json::from_value(value).unwrap()
}

fn listing(value: Value) -> NoteListing {
    serde_json::from_value(value).unwrap()
}

/// The `note` of the Inbox row whose selector is `selector`, as `message.list`
/// answers it.
async fn row_note(conn: &mut Connection, selector: &str) -> Value {
    let listed = ok(
        conn,
        "message.list",
        json!({"account": ACCOUNT, "mailbox": "inbox"}),
    )
    .await;
    let row = listed["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["selector"] == selector)
        .unwrap_or_else(|| panic!("no row {selector} in {listed}"))
        .clone();
    row.get("note").cloned().unwrap_or(Value::Null)
}

/// A note set on a message by an elided selector is held by its canonical
/// one, with the snapshot of its headers; every client hears `note.changed`
/// with the whole list, and the message's listing row, its search hit and
/// its streamed row carry the note's state while the other row carries none.
#[tokio::test]
async fn a_note_on_a_message_marks_its_row_and_every_client_hears_it() {
    let slice = Slice::start();
    let mut watcher = slice.connect().await;
    ok(&mut watcher, "state.bootstrap", json!({})).await;
    let mut conn = slice.connect().await;

    let set = note(
        ok(
            &mut conn,
            "note.set",
            json!({"account": ACCOUNT, "selector": "inbox/thesis@tum.de", "text": "Summarize it."}),
        )
        .await,
    );
    assert_eq!(set.selector.as_deref(), Some(THESIS));
    assert_eq!(set.account, ACCOUNT);
    assert_eq!(set.message_id.as_deref(), Some("thesis@tum.de"));
    assert_eq!(set.draft_id, None);
    assert_eq!(set.state, NoteState::Open);
    assert_eq!(set.from, "Stefan Fuchs <stefan.fuchs@tum.de>");
    assert_eq!(set.subject, "Master Thesis Presentation");
    assert!(!set.orphaned);

    let heard = next_notes_event(&mut watcher).await;
    assert_eq!(heard.notes, std::slice::from_ref(&set));

    assert_eq!(row_note(&mut conn, THESIS).await, json!("open"));
    assert_eq!(row_note(&mut conn, BUDGET).await, Value::Null);
    let hits = ok(
        &mut conn,
        "message.search",
        json!({"account": ACCOUNT, "query": "subject:Thesis"}),
    )
    .await;
    assert_eq!(hits["hits"][0]["note"], json!("open"), "{hits}");

    // A UID-qualified selector, as a listing prints for a twin, names the
    // same note.
    let got = ok(
        &mut conn,
        "note.get",
        json!({"selector": format!("{THESIS}/1")}),
    )
    .await;
    assert_eq!(note(got["note"].clone()).id, set.id);
    let none = ok(&mut conn, "note.get", json!({"selector": BUDGET})).await;
    assert_eq!(none, json!({"note": null}));
}

/// Two machines on one mail server (PERSO-373): a note set on one goes up
/// to the account's notes folder at its sync, and the other's sync brings it
/// down and tells every client there; the folder shows in neither machine's
/// sidebar.
#[tokio::test]
async fn a_note_crosses_to_the_other_machine_through_the_notes_folder() {
    use support::fake_imap::{LoginPolicy, RejectingImapServer};

    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    let (mac, home) = (Slice::on_server(&server), Slice::on_server(&server));
    let mut conn = mac.connect().await;
    let set = note(
        ok(
            &mut conn,
            "note.set",
            json!({"selector": THESIS, "text": "reply by Friday"}),
        )
        .await,
    );
    let (_, stderr, code) = mac.mp(&["sync"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(server.contents("Mailypoppins Notes").len(), 1);

    let mut watcher = home.connect().await;
    ok(&mut watcher, "state.bootstrap", json!({})).await;
    let (_, stderr, code) = home.mp(&["sync"]);
    assert_eq!(code, Some(0), "{stderr}");
    let heard = next_notes_event(&mut watcher).await;
    assert_eq!(heard.notes.len(), 1, "{heard:?}");
    assert_eq!(heard.notes[0].id, set.id);
    assert_eq!(heard.notes[0].text, "reply by Friday");
    assert_eq!(heard.notes[0].selector.as_deref(), Some(THESIS));

    let shown = ok(&mut watcher, "mailbox.list", json!({"account": ACCOUNT})).await;
    assert!(!shown.to_string().contains("Mailypoppins Notes"), "{shown}");
    let all = ok(
        &mut watcher,
        "mailbox.list",
        json!({"account": ACCOUNT, "ignored": true}),
    )
    .await;
    assert!(!all.to_string().contains("Mailypoppins Notes"), "{all}");
    let listed = ok(
        &mut watcher,
        "mailbox.list_server",
        json!({"account": ACCOUNT}),
    )
    .await;
    assert!(
        listed["mailboxes"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty()),
        "{listed}"
    );
    assert!(
        !listed.to_string().contains("Mailypoppins Notes"),
        "{listed}"
    );
}

/// Every notification of one stream until its finish, by method.
async fn stream(conn: &mut Connection, method: &str) -> Vec<(String, Value)> {
    let started = ok(
        conn,
        method,
        json!({"account": ACCOUNT, "mailbox": "inbox"}),
    )
    .await;
    let id = started["operation_id"].clone();
    let mut seen = Vec::new();
    loop {
        let notification = tokio::time::timeout(DEADLINE, conn.next_notification())
            .await
            .expect("the stream goes on")
            .expect("the daemon keeps the connection open");
        if notification.method == mp_protocol::METHOD_STATE_EVENT
            && notification.params["kind"] == json!("operation.finished")
            && notification.params["payload"]["operation_id"] == id
        {
            return seen;
        }
        seen.push((notification.method, notification.params));
    }
}

/// The rows of the two streamed listings carry the note as `message.list`'s
/// do: a flat row by itself, a conversation by its `latest` row.
#[tokio::test]
async fn the_streamed_rows_carry_the_note() {
    use mp_protocol::listing::{ConversationRowsChunk, MessageRowsChunk};
    use mp_protocol::{METHOD_MESSAGE_CONVERSATIONS, METHOD_MESSAGE_ROWS};

    let slice = Slice::start();
    let mut conn = slice.connect().await;
    ok(
        &mut conn,
        "note.set",
        json!({"selector": THESIS, "text": "Summarize it."}),
    )
    .await;
    ok(&mut conn, "state.bootstrap", json!({})).await;

    let mut flat = Vec::new();
    for (method, params) in stream(&mut conn, "message.list_stream").await {
        if method == METHOD_MESSAGE_ROWS {
            let chunk: MessageRowsChunk = serde_json::from_value(params).unwrap();
            flat.extend(chunk.rows.into_iter().map(|row| (row.selector, row.note)));
        }
    }
    flat.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        flat,
        [
            (BUDGET.to_string(), None),
            (THESIS.to_string(), Some(NoteState::Open))
        ]
    );

    let mut grouped = Vec::new();
    for (method, params) in stream(&mut conn, "message.list_conversations").await {
        if method == METHOD_MESSAGE_CONVERSATIONS {
            let chunk: ConversationRowsChunk = serde_json::from_value(params).unwrap();
            grouped.extend(
                chunk
                    .rows
                    .into_iter()
                    .map(|row| (row.latest.selector, row.latest.note)),
            );
        }
    }
    grouped.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(grouped, flat);
}

/// A conversation carries the most pressing note among its members, here
/// the thesis under a later reply that has none, while its `latest` row
/// carries the reply's own; `message.thread` gives each member its note.
#[tokio::test]
async fn a_conversation_and_its_members_carry_their_notes() {
    use mp_protocol::listing::{ConversationRowsChunk, ThreadListing};
    use mp_protocol::METHOD_MESSAGE_CONVERSATIONS;

    let slice = Slice::start();
    let mut conn = slice.connect().await;
    ok(
        &mut conn,
        "note.set",
        json!({"selector": THESIS, "text": "Summarize it."}),
    )
    .await;
    drop(conn);
    let slice = slice.restarted(|root| {
        ingest_raw(
            root,
            3,
            "From: Stefan Fuchs <stefan.fuchs@tum.de>\r\nTo: alpha@example.com\r\nSubject: Re: Master Thesis Presentation\r\nMessage-ID: <reply@tum.de>\r\nIn-Reply-To: <thesis@tum.de>\r\nReferences: <thesis@tum.de>\r\nDate: Mon, 16 Nov 2026 11:00:00 +0100\r\n\r\nbody\r\n",
        );
    });
    let reply = "mp://alpha/inbox/reply@tum.de";
    let mut conn = slice.connect().await;
    ok(&mut conn, "state.bootstrap", json!({})).await;

    let mut rows = Vec::new();
    for (method, params) in stream(&mut conn, "message.list_conversations").await {
        if method == METHOD_MESSAGE_CONVERSATIONS {
            let chunk: ConversationRowsChunk = serde_json::from_value(params).unwrap();
            rows.extend(chunk.rows);
        }
    }
    let thread = rows
        .iter()
        .find(|row| row.latest.selector == reply)
        .unwrap_or_else(|| panic!("no conversation under {reply}: {rows:?}"));
    assert_eq!(thread.count, 2, "{thread:?}");
    assert_eq!(thread.note, Some(NoteState::Open));
    assert_eq!(thread.latest.note, None);
    let budget = rows
        .iter()
        .find(|row| row.latest.selector == BUDGET)
        .unwrap();
    assert_eq!(budget.note, None);

    let listed: ThreadListing = serde_json::from_value(
        ok(
            &mut conn,
            "message.thread",
            json!({"account": ACCOUNT, "selector": reply}),
        )
        .await,
    )
    .unwrap();
    let notes: Vec<(&str, Option<NoteState>)> = listed
        .messages
        .iter()
        .map(|member| (member.selector.as_str(), member.note))
        .collect();
    assert_eq!(notes, [(THESIS, Some(NoteState::Open)), (reply, None)]);
}

/// Setting a note again replaces it and opens it again; `note.done` closes it
/// with its result, which the row shows as `done`; `note.clear` removes it,
/// with a `note.changed` and a `conversation.patch` of its conversation, and
/// a second clear removes nothing, which publishes nothing.
#[tokio::test]
async fn a_note_is_replaced_closed_and_cleared() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let first = note(
        ok(
            &mut conn,
            "note.set",
            json!({"selector": THESIS, "text": "Summarize it."}),
        )
        .await,
    );
    ok(
        &mut conn,
        "note.done",
        json!({"selector": THESIS, "result": "three lines"}),
    )
    .await;
    let again = note(
        ok(
            &mut conn,
            "note.set",
            json!({"selector": THESIS, "text": "Yes, Thursday works."}),
        )
        .await,
    );
    assert_eq!(again.id, first.id);
    assert_eq!((again.state, again.result), (NoteState::Open, None));
    assert_eq!(again.text, "Yes, Thursday works.");

    let closed = note(
        ok(
            &mut conn,
            "note.done",
            json!({"id": first.id, "result": "Drafted the reply"}),
        )
        .await,
    );
    assert_eq!(closed.state, NoteState::Done);
    assert_eq!(closed.result.as_deref(), Some("Drafted the reply"));
    assert_eq!(row_note(&mut conn, THESIS).await, json!("done"));

    let mut watcher = slice.connect().await;
    bootstrap_past_the_start(&mut watcher).await;
    let cleared = ok(&mut conn, "note.clear", json!({"selector": THESIS})).await;
    assert_eq!(cleared, json!({"removed": 1}));
    assert!(next_notes_event(&mut watcher).await.notes.is_empty());
    // The conversation that held the note follows as a patch without it.
    let patched = loop {
        let event = next_event(&mut watcher, DEADLINE, "the clear's conversation.patch").await;
        if event.kind == KIND_CONVERSATION_PATCH {
            break event.payload;
        }
    };
    let set = &patched["ops"][0];
    assert_eq!(set["thread_id"], json!("<thesis@tum.de>"));
    assert_eq!(set["rows"][0]["note"], Value::Null);
    let cleared = ok(&mut conn, "note.clear", json!({"selector": THESIS})).await;
    assert_eq!(cleared, json!({"removed": 0}));
    assert_eq!(row_note(&mut conn, THESIS).await, Value::Null);
    support::events::assert_no_domain_event_within(
        &mut watcher,
        Duration::from_millis(300),
        "a clear of nothing",
    )
    .await;
}

/// The refusals name what is wrong: no text, a `preset` (PERSO-443), mail
/// the store does not hold, a new email with no
/// account, an id no note has, a note addressed twice, an empty result.
#[tokio::test]
async fn the_refusals_say_why() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let cases = [
        (
            "note.set",
            json!({"selector": THESIS}),
            "a note needs a text",
        ),
        (
            "note.set",
            json!({"selector": THESIS, "preset": "s", "text": "x"}),
            "note.set has no preset parameter",
        ),
        (
            "note.set",
            json!({"selector": "mp://alpha/inbox/nobody@tum.de", "text": "x"}),
            "no match for nobody@tum.de",
        ),
        (
            "note.set",
            json!({"text": "write to Ada"}),
            "a note for a new email names the account it goes out from",
        ),
        (
            "note.set",
            json!({"id": "zzzzzzzz", "text": "x"}),
            "no note has the id zzzzzzzz",
        ),
        (
            "note.set",
            json!({"selector": THESIS, "id": "zzzzzzzz", "text": "x"}),
            "selector and id are two addresses",
        ),
        (
            "note.set",
            json!({"selector": "mp://beta/inbox/x@y", "text": "x"}),
            "no account named beta is configured",
        ),
        (
            "note.done",
            json!({"selector": THESIS, "result": " "}),
            "result is the line a client shows",
        ),
        (
            "note.done",
            json!({"selector": THESIS, "result": "x"}),
            "no note is on the message thesis@tum.de of alpha",
        ),
        (
            "note.clear",
            json!({}),
            "a note is addressed by selector or by id",
        ),
        (
            "note.export",
            json!({"ids": ["zzzzzzzz"]}),
            "no note has the id zzzzzzzz",
        ),
        (
            "note.list",
            json!({"state": "closed"}),
            "the parameters of note.list",
        ),
        (
            "note.list",
            json!({"all": true}),
            "note.list has no all parameter",
        ),
    ];
    for (method, params, sentence) in cases {
        let (code, message) = refused(&mut conn, method, params.clone()).await;
        assert!(
            message.contains(sentence),
            "{method} {params}: {message:?} does not say {sentence:?}"
        );
        let expected = if sentence.starts_with("no account named") {
            -32005
        } else {
            -32602
        };
        assert_eq!(code, expected, "{method} {params}: {message}");
    }
    let listed = listing(ok(&mut conn, "note.list", json!({})).await);
    assert!(listed.notes.is_empty(), "a refusal wrote nothing");
}

/// `note.set_many` sets one note on each mail, a draft's row carries its
/// note, a new-email note is edited by id, and `note.list` filters by state.
#[tokio::test]
async fn several_notes_a_draft_and_a_new_email() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let many = listing(
        ok(
            &mut conn,
            "note.set_many",
            json!({"selectors": [THESIS, BUDGET, THESIS], "text": "Yes."}),
        )
        .await,
    );
    let selectors: Vec<_> = many.notes.iter().map(|n| n.selector.as_deref()).collect();
    assert_eq!(selectors, [Some(THESIS), Some(BUDGET)]);

    let review = note(
        ok(
            &mut conn,
            "note.set",
            json!({"account": ACCOUNT, "selector": "drafts/a3f9c2e1b4d5f607", "text": "Review the draft."}),
        )
        .await,
    );
    assert_eq!(review.selector.as_deref(), Some(DRAFT));
    assert_eq!(review.draft_id.as_deref(), Some("a3f9c2e1b4d5f607"));
    assert_eq!(review.message_id, None);
    assert_eq!(review.to, "Ada Lovelace <ada@example.com>");
    assert_eq!(review.from, "alpha@example.com");
    assert_eq!(review.subject, "Re: Review");
    let drafts = ok(&mut conn, "draft.list", json!({"account": ACCOUNT})).await;
    assert_eq!(drafts["drafts"][0]["note"], json!("open"), "{drafts}");

    let new = note(
        ok(
            &mut conn,
            "note.set",
            json!({"account": ACCOUNT, "text": "Ask Ada about Friday."}),
        )
        .await,
    );
    assert_eq!((new.selector.as_deref(), new.from.as_str()), (None, ""));
    let edited = note(
        ok(
            &mut conn,
            "note.set",
            json!({"id": new.id, "text": "Ask Ada and Bo about Friday."}),
        )
        .await,
    );
    assert_eq!(edited.id, new.id);
    assert_eq!(edited.text, "Ask Ada and Bo about Friday.");

    ok(
        &mut conn,
        "note.done",
        json!({"selector": BUDGET, "result": "Replied"}),
    )
    .await;
    let ids =
        |value: Value| -> Vec<String> { listing(value).notes.into_iter().map(|n| n.id).collect() };
    assert_eq!(
        ids(ok(&mut conn, "note.list", json!({})).await),
        [
            new.id.clone(),
            review.id.clone(),
            many.notes[1].id.clone(),
            many.notes[0].id.clone()
        ],
        "newest first"
    );
    assert_eq!(
        ids(ok(&mut conn, "note.list", json!({"state": "done"})).await),
        [many.notes[1].id.clone()]
    );
    assert_eq!(
        ok(&mut conn, "note.clear_done", json!({})).await,
        json!({"removed": 1})
    );
}

/// `note.export` renders the open notes and changes nothing; `note.handoff`
/// renders the same text and marks them handed off, which the next export no
/// longer gives; named ids are given whatever their state.
#[tokio::test]
async fn the_export_changes_nothing_and_the_hand_off_marks_its_notes() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let thesis = note(
        ok(
            &mut conn,
            "note.set",
            json!({"selector": THESIS, "text": "Summarize it."}),
        )
        .await,
    );
    let new = note(
        ok(
            &mut conn,
            "note.set",
            json!({"account": ACCOUNT, "text": "Ask Ada about Friday."}),
        )
        .await,
    );

    let export: NoteExport =
        serde_json::from_value(ok(&mut conn, "note.export", json!({})).await).unwrap();
    assert_eq!(export.ids, [new.id.clone(), thesis.id.clone()]);
    assert!(export.text.starts_with("I have notes on 2 emails.\n"));
    assert!(export.text.contains(&format!(
        "1. New email from account alpha (note {})\n   Write it with `mp -A alpha draft new <name> --to <address> --subject \"...\" --body-file -`.\n   Ask Ada about Friday.\n2. {THESIS}\n   From Stefan Fuchs <stefan.fuchs@tum.de>, subject \"Master Thesis Presentation\"\n   Summarize it.\n",
        new.id
    )), "{}", export.text);
    let listed = listing(ok(&mut conn, "note.list", json!({})).await);
    assert!(listed.notes.iter().all(|n| n.state == NoteState::Open));

    let mut watcher = slice.connect().await;
    ok(&mut watcher, "state.bootstrap", json!({})).await;
    let handed: NoteExport =
        serde_json::from_value(ok(&mut conn, "note.handoff", json!({})).await).unwrap();
    assert_eq!(handed, export);
    let heard = next_notes_event(&mut watcher).await;
    assert!(heard.notes.iter().all(|n| n.state == NoteState::HandedOff));
    assert_eq!(row_note(&mut conn, THESIS).await, json!("handed_off"));

    let empty: NoteExport =
        serde_json::from_value(ok(&mut conn, "note.export", json!({})).await).unwrap();
    assert_eq!(empty, NoteExport::default());
    let named: NoteExport =
        serde_json::from_value(ok(&mut conn, "note.export", json!({"ids": [thesis.id]})).await)
            .unwrap();
    assert_eq!(named.ids, [thesis.id]);
}

/// The rows `alpha` holds for one Message-ID, in every mailbox.
fn copies_of(root: &Path, message_id: &str) -> Vec<mailypoppins::store::read::MessageRow> {
    let store = Store::open(store_path(root)).unwrap();
    mailypoppins::store::read::find_by_message_id(&store, ACCOUNT, message_id).unwrap()
}

/// A note is on the message, not on a mailbox: with the message archived,
/// the note is not orphaned, its selector names the archived copy, the
/// archived row carries it, and the agent's stale Inbox selector still reads
/// and closes it.
#[tokio::test]
async fn a_note_follows_its_message_into_the_archive() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let set = note(
        ok(
            &mut conn,
            "note.set",
            json!({"selector": THESIS, "text": "Summarize it."}),
        )
        .await,
    );
    drop(conn);
    let slice = slice.restarted(|root| {
        let store = Store::open(store_path(root)).unwrap();
        let row = &copies_of(root, "<thesis@tum.de>")[0];
        mailypoppins::store::write::move_row(&store, row.id, "archive")
            .unwrap()
            .expect("the row moves");
    });
    let archived = "mp://alpha/archive/thesis@tum.de";
    let mut conn = slice.connect().await;

    let listed = listing(ok(&mut conn, "note.list", json!({})).await);
    assert_eq!(listed.notes.len(), 1);
    assert!(!listed.notes[0].orphaned, "{listed:?}");
    assert_eq!(listed.notes[0].selector.as_deref(), Some(archived));
    let rows = ok(
        &mut conn,
        "message.list",
        json!({"account": ACCOUNT, "mailbox": "archive"}),
    )
    .await;
    assert_eq!(rows["messages"][0]["selector"], json!(archived), "{rows}");
    assert_eq!(rows["messages"][0]["note"], json!("open"), "{rows}");

    let got = ok(&mut conn, "note.get", json!({"selector": THESIS})).await;
    assert_eq!(note(got["note"].clone()).id, set.id);
    drop(conn);
    let (out, err, code) = slice.mp(&["notes", "done", THESIS, "--result", "Summed up"]);
    assert_eq!(code, Some(0), "{out}{err}");
    assert!(out.contains(archived), "{out}");
    let mut conn = slice.connect().await;
    let listed = listing(ok(&mut conn, "note.list", json!({})).await);
    assert_eq!(listed.notes[0].state, NoteState::Done);
    assert_eq!(listed.notes[0].result.as_deref(), Some("Summed up"));
}

/// A message no mailbox of its account holds any more orphans its note,
/// which stays, still read by its selector.
#[tokio::test]
async fn a_note_whose_message_is_gone_everywhere_is_orphaned() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    ok(
        &mut conn,
        "note.set",
        json!({"selector": THESIS, "text": "Summarize it."}),
    )
    .await;
    drop(conn);
    let slice = slice.restarted(|root| {
        let store = Store::open(store_path(root)).unwrap();
        let blobs = BlobStore::new(root.join("accounts").join(ACCOUNT).join("blobs"));
        for row in copies_of(root, "<thesis@tum.de>") {
            mailypoppins::store::write::delete_row(&store, &blobs, row.id).unwrap();
        }
    });
    let mut conn = slice.connect().await;
    let listed = listing(ok(&mut conn, "note.list", json!({})).await);
    assert_eq!(listed.notes.len(), 1);
    assert!(listed.notes[0].orphaned, "{listed:?}");
    assert_eq!(listed.notes[0].selector.as_deref(), Some(THESIS));
    let got = ok(&mut conn, "note.get", json!({"selector": THESIS})).await;
    assert_eq!(got["note"]["orphaned"], json!(true), "{got}");
}

/// A note on a message the Inbox holds twice, once stored with angle
/// brackets and once without, names its copy by UID, and that selector reads
/// the note.
#[tokio::test]
async fn a_note_beside_a_twin_stored_without_brackets_names_its_copy_by_uid() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let set = note(
        ok(
            &mut conn,
            "note.set",
            json!({"selector": THESIS, "text": "Summarize it."}),
        )
        .await,
    );
    drop(conn);
    let slice = slice.restarted(|root| {
        ingest(
            root,
            3,
            "twin@tum.de",
            "Stefan Fuchs <stefan.fuchs@tum.de>",
            "Master Thesis Presentation",
        );
        let store = Store::open(store_path(root)).unwrap();
        store
            .conn()
            .execute(
                "UPDATE messages SET message_id = 'thesis@tum.de' WHERE message_id = '<twin@tum.de>'",
                [],
            )
            .unwrap();
    });
    let mut conn = slice.connect().await;

    let listed = listing(ok(&mut conn, "note.list", json!({})).await);
    let first = "mp://alpha/inbox/thesis@tum.de/1";
    assert_eq!(
        listed.notes[0].selector.as_deref(),
        Some(first),
        "{listed:?}"
    );
    let got = ok(&mut conn, "note.get", json!({"selector": first})).await;
    assert_eq!(note(got["note"].clone()).id, set.id);
}

/// An account the configuration no longer names orphans every note on its
/// mail; the notes stay.
#[tokio::test]
async fn dropping_the_account_orphans_its_notes() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    ok(
        &mut conn,
        "note.set",
        json!({"selector": THESIS, "text": "Summarize it."}),
    )
    .await;
    ok(
        &mut conn,
        "note.set",
        json!({"selector": DRAFT, "text": "Review the draft."}),
    )
    .await;
    drop(conn);
    let slice = slice.restarted(|root| {
        std::fs::write(
            root.join("config.toml"),
            CONFIG
                .replace("\"alpha\"", "\"beta\"")
                .replace("alpha@", "beta@"),
        )
        .unwrap();
    });
    let mut conn = slice.connect().await;
    let listed = listing(ok(&mut conn, "note.list", json!({})).await);
    let orphaned: Vec<bool> = listed.notes.iter().map(|n| n.orphaned).collect();
    assert_eq!(orphaned, [true, true], "{listed:?}");
}

/// A draft's note follows the draft when it is sent: it moves onto the
/// Message-ID the send went out with, keeping its id and state, and every
/// client hears `note.changed` with it.
#[tokio::test]
async fn a_sent_drafts_note_follows_the_message_it_went_out_as() {
    use support::send_fixture as fixture;

    let tmp = TempDir::new().unwrap();
    fixture::seed(tmp.path());
    support::parity::pin_font_size(tmp.path());
    // The default account sends over the fake SMTP and IMAP servers
    // (PERSO-331), once the daemon's first drain sent the seeded outbox.
    let wire = support::wire_fixture::WireServers::start();
    wire.wire(tmp.path(), fixture::ACCOUNT);
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wire.await_startup_drain(tmp.path(), fixture::ACCOUNT);
    let mut conn = connect(tmp.path()).await;
    let draft = fixture::selector(fixture::ACCOUNT, fixture::APPROVED);
    let set = note(
        ok(
            &mut conn,
            "note.set",
            json!({"selector": draft, "text": "Review the draft."}),
        )
        .await,
    );
    assert_eq!(set.draft_id.as_deref(), Some(fixture::APPROVED));
    let mut watcher = connect(tmp.path()).await;
    ok(&mut watcher, "state.bootstrap", json!({})).await;

    let started = ok(
        &mut conn,
        "send.draft",
        json!({"account": fixture::ACCOUNT, "selector": draft}),
    )
    .await;
    let id = started["operation_id"].clone();
    let settled = loop {
        let status = ok(&mut conn, "operation.status", json!({"operation_id": id})).await;
        if !matches!(status["state"].as_str(), Some("queued" | "running")) {
            break status;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let sent = settled["result"]["message_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the send names its Message-ID: {settled}"))
        .to_string();
    let key = sent.trim_start_matches('<').trim_end_matches('>');

    let heard = next_notes_event(&mut watcher).await;
    assert_eq!(heard.notes.len(), 1, "{heard:?}");
    let moved = &heard.notes[0];
    assert_eq!(moved.id, set.id);
    assert_eq!(moved.message_id.as_deref(), Some(key));
    assert_eq!(moved.draft_id, None);
    assert_eq!(moved.state, NoteState::Open);
    assert_eq!(moved.subject, set.subject);
    // The send files its copy in the store's Sent mailbox, which the note
    // now names.
    assert!(!moved.orphaned, "{moved:?}");
    assert_eq!(
        moved.selector,
        Some(format!("mp://{}/sent/{key}", fixture::ACCOUNT))
    );
    let listed = listing(ok(&mut conn, "note.list", json!({})).await);
    assert_eq!(listed.notes, heard.notes);
    let got = ok(
        &mut conn,
        "note.get",
        json!({"selector": format!("mp://{}/sent/{key}", fixture::ACCOUNT)}),
    )
    .await;
    assert_eq!(got["note"]["id"], json!(set.id), "{got}");
    drop(daemon);
}

/// The notes outlive the store: with the store deleted and the daemon started
/// again, as a failed integrity check would have it, every note is still
/// listed with the snapshot it took. A store that is not there yet orphans
/// nothing, since the next sync may bring the message back; a draft whose
/// file is gone orphans its note, and nothing is deleted.
#[tokio::test]
async fn the_notes_survive_a_store_rebuild() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let thesis = note(
        ok(
            &mut conn,
            "note.set",
            json!({"selector": THESIS, "text": "Summarize it."}),
        )
        .await,
    );
    let review = note(
        ok(
            &mut conn,
            "note.set",
            json!({"selector": DRAFT, "text": "Review the draft."}),
        )
        .await,
    );
    drop(conn);
    let Slice { daemon, tmp } = slice;
    daemon.stop();

    for file in ["store.sqlite3", "store.sqlite3-wal", "store.sqlite3-shm"] {
        let path = tmp.path().join("accounts").join(ACCOUNT).join(file);
        if path.exists() {
            std::fs::remove_file(path).unwrap();
        }
    }
    std::fs::remove_file(
        tmp.path()
            .join("accounts")
            .join(ACCOUNT)
            .join("drafts")
            .join("2026-11-16-review.md"),
    )
    .unwrap();
    let daemon = DaemonFixture::start(tmp.path());
    let mut conn = connect(tmp.path()).await;
    let listed = listing(ok(&mut conn, "note.list", json!({})).await);
    let orphaned: Vec<bool> = listed.notes.iter().map(|n| n.orphaned).collect();
    assert_eq!(orphaned, [true, false], "{listed:?}");
    let survived: Vec<Note> = listed
        .notes
        .into_iter()
        .map(|n| Note {
            orphaned: false,
            ..n
        })
        .collect();
    assert_eq!(survived, [review, thesis]);
    drop(daemon);
}

/// A `notes.json` written while notes had presets still loads: each note
/// keeps its text, a preset-only one its empty text, and the list, the
/// rows, `message.get` and the batch prompt read them with no preset
/// anywhere.
#[tokio::test]
async fn an_old_notes_file_with_presets_still_loads() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    ok(
        &mut conn,
        "note.set",
        json!({"selector": THESIS, "text": "Say yes."}),
    )
    .await;
    ok(
        &mut conn,
        "note.set",
        json!({"selector": BUDGET, "text": "placeholder"}),
    )
    .await;
    drop(conn);
    let slice = slice.restarted(|root| {
        let path = root.join("notes.json");
        let mut file: Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for note in file["notes"].as_array_mut().unwrap() {
            if note["text"] == "Say yes." {
                note["preset"] = json!("r");
            } else {
                note["preset"] = json!("s");
                note["text"] = json!("");
            }
        }
        std::fs::write(&path, serde_json::to_string_pretty(&file).unwrap()).unwrap();
    });
    let mut conn = slice.connect().await;

    let listed = ok(&mut conn, "note.list", json!({})).await;
    let notes = listed["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 2, "{listed}");
    assert!(notes.iter().all(|n| n.get("preset").is_none()), "{listed}");
    let mut texts: Vec<&str> = notes.iter().map(|n| n["text"].as_str().unwrap()).collect();
    texts.sort();
    assert_eq!(texts, ["", "Say yes."]);

    assert_eq!(row_note(&mut conn, BUDGET).await, json!("open"));
    let got = ok(
        &mut conn,
        "message.get",
        json!({"account": ACCOUNT, "selector": THESIS, "note": true}),
    )
    .await;
    assert_eq!(got["note"]["text"], "Say yes.", "{got}");
    assert!(got.get("note_label").is_none(), "{got}");

    let export: NoteExport =
        serde_json::from_value(ok(&mut conn, "note.export", json!({})).await).unwrap();
    assert_eq!(export.ids.len(), 2);
    assert!(export.text.contains("   Say yes.\n"), "{}", export.text);
    assert!(!export.text.contains("Reply:"), "{}", export.text);
    assert!(!export.text.contains("Preset"), "{}", export.text);
    let opening = export.text.split("\n\n").next().unwrap();
    for checked in [
        "review a draft",
        "spelling and grammar",
        "an attachment the text mentions but the draft lacks",
        "a question from the mail",
        "wrong names or dates",
        "change nothing beyond spelling and grammar",
    ] {
        assert!(opening.contains(checked), "{checked} in {opening}");
    }

    let again = ok(
        &mut conn,
        "note.set",
        json!({"selector": BUDGET, "text": "Summarize it.\n\n"}),
    )
    .await;
    assert_eq!(again["text"], "Summarize it.", "trailing blank lines go");
    assert!(again.get("preset").is_none(), "{again}");
}

/// A configuration that still has the retired `[notes] presets` (PERSO-443)
/// starts the daemon and validates, its presets ignored: a note takes its
/// text alone and `note.presets` is no method.
#[tokio::test]
async fn a_config_with_retired_presets_still_runs() {
    let config = format!(
        "{CONFIG}\n[notes]\npresets = [\n  {{ key = \"x\", label = \"Translate\", instruction = \"Translate it into German.\" }},\n]\n"
    );
    let slice = Slice::with_config(&config);
    let mut conn = slice.connect().await;
    let set = note(
        ok(
            &mut conn,
            "note.set",
            json!({"selector": THESIS, "text": "Translate it."}),
        )
        .await,
    );
    assert_eq!(set.text, "Translate it.");
    refused(&mut conn, "note.presets", json!({})).await;
    let verdict = ok(&mut conn, "config.validate", json!({"toml": config})).await;
    assert_eq!(verdict["ok"], json!(true), "{verdict}");
}

/// `config.validate` refuses an `[agent]` harness no command names, as a
/// reload of the same file would (PERSO-443): the check survives the
/// `[notes]` table's removal.
#[tokio::test]
async fn config_validate_refuses_an_agent_harness_without_a_command() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let config = format!("{CONFIG}\n[agent]\nharness = \"aider\"\n");
    let verdict = ok(&mut conn, "config.validate", json!({"toml": config})).await;
    assert_eq!(verdict["ok"], json!(false), "{verdict}");
    let message = verdict["errors"][0]["message"].as_str().unwrap_or_default();
    assert!(message.contains("agent.harness is \"aider\""), "{verdict}");
}

/// `mp notes` routes every verb through the daemon: add on two selectors,
/// new, edit, list, export with and without the hand-off, done and clear,
/// each printing the daemon's answer; a refusal is the daemon's
/// sentence and exit 1.
#[test]
fn mp_notes_round_trip() {
    let slice = Slice::start();
    let (out, err, code) = slice.mp(&[
        "notes",
        "add",
        "inbox/thesis@tum.de",
        BUDGET,
        "--text",
        "Yes, Thursday works.",
    ]);
    assert_eq!(code, Some(0), "{out}{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "{out}");
    assert!(
        lines[0].ends_with(&format!("open        {THESIS}")),
        "{out}"
    );
    assert!(
        lines[1].ends_with(&format!("open        {BUDGET}")),
        "{out}"
    );

    let (out, _, code) = slice.mp(&["notes", "new", "--text", "Ask Ada about Friday."]);
    assert_eq!(code, Some(0));
    assert!(out.contains("new email from alpha"), "{out}");
    let new_id = out.split_whitespace().nth(1).unwrap().to_string();
    let (out, _, code) = slice.mp(&["notes", "edit", &new_id, "--text", "Ask Ada and Bo."]);
    assert_eq!(code, Some(0), "{out}");
    let thesis_id = lines[0].split_whitespace().nth(1).unwrap().to_string();
    let (out, _, code) = slice.mp(&[
        "notes",
        "edit",
        &thesis_id,
        "--text",
        "Yes, Thursday at two.",
    ]);
    assert_eq!(code, Some(0), "{out}");

    let (out, _, _) = slice.mp(&["notes", "list"]);
    assert!(
        out.starts_with(&format!(
            "{new_id}  open        new email from alpha\n    Ask Ada and Bo.\n"
        )),
        "{out}"
    );
    assert!(
        out.contains(&format!(
            "{THESIS}\n    Master Thesis Presentation, from Stefan Fuchs <stefan.fuchs@tum.de>\n    Yes, Thursday at two.\n"
        )),
        "{out}"
    );

    let (exported, _, code) = slice.mp(&["notes", "export"]);
    assert_eq!(code, Some(0));
    assert!(
        exported.starts_with("I have notes on 3 emails.\n"),
        "{exported}"
    );
    let (json_out, _, _) = slice.mp(&["notes", "export", "--json"]);
    let answer: Value = serde_json::from_str(&json_out).unwrap();
    assert_eq!(answer["text"], json!(exported));
    let (handed, _, _) = slice.mp(&["notes", "export", "--handoff"]);
    assert_eq!(handed, exported);
    let (out, err, _) = slice.mp(&["notes", "export"]);
    assert_eq!(out, "");
    assert!(err.ends_with("No open notes to export\n"), "{err}");

    let (out, _, code) = slice.mp(&["notes", "done", THESIS, "--result", "Drafted the reply"]);
    assert_eq!(code, Some(0));
    assert!(out.contains("Done: ") && out.contains("done  "), "{out}");
    let (out, _, code) = slice.mp(&["notes", "done", "--id", &new_id, "--result", "Wrote it"]);
    assert_eq!(code, Some(0), "{out}");
    let (out, _, _) = slice.mp(&["notes", "list", "--state", "done"]);
    assert!(out.contains("    = Drafted the reply\n"), "{out}");
    let (json_out, _, _) = slice.mp(&["notes", "list", "--json"]);
    let listed: NoteListing = serde_json::from_str(&json_out).unwrap();
    assert_eq!(listed.notes.len(), 3);

    let (out, _, _) = slice.mp(&["notes", "clear", BUDGET]);
    assert_eq!(out, "\u{2713} Cleared 1 note\n");
    let (out, _, _) = slice.mp(&["notes", "clear", "--done"]);
    assert_eq!(out, "\u{2713} Cleared 2 notes\n");
    let (out, _, _) = slice.mp(&["notes", "clear", "--id", &new_id]);
    assert_eq!(out, "No note to clear\n");
    let (out, _, _) = slice.mp(&["notes", "list"]);
    assert_eq!(out, "No notes\n");

    let (_, err, code) = slice.mp(&["notes", "add", THESIS, "--text", " "]);
    assert_eq!(code, Some(1));
    assert!(err.contains("a note needs a text"), "{err}");
}

/// `mp notes send` against the daemon with `bin` as the whole PATH.
fn mp_send(slice: &Slice, bin: &Path, args: &[&str]) -> (String, String, Option<i32>) {
    let out = support::parity::mp_command(slice.root())
        .env(support::parity::REQUIRE_ENV, "1")
        .env("PATH", bin)
        .args(["notes", "send"])
        .args(args)
        .output()
        .expect("run `mp notes send`");
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code(),
    )
}

/// The states of every note, in the daemon's order.
fn note_states(slice: &Slice) -> Vec<NoteState> {
    let (json_out, _, _) = slice.mp(&["notes", "list", "--json"]);
    let listed: NoteListing = serde_json::from_str(&json_out).unwrap();
    listed.notes.iter().map(|note| note.state).collect()
}

/// `mp notes send` gives the open notes to the agent as the TUI's `x` does:
/// with no `hc` on PATH it says so and leaves them open; with one that lists
/// no agent it writes the batch, starts a pi named `email` in the background
/// on it, marks the notes handed off and says so, and a second send finds
/// none left.
#[test]
fn mp_notes_send_gives_the_open_notes_to_the_agent() {
    use std::os::unix::fs::PermissionsExt;

    let slice = Slice::with_config(&format!("{CONFIG}\n[agent]\ncwd = \"~\"\n"));
    let (out, err, code) = slice.mp(&["notes", "add", THESIS, BUDGET, "--text", "Reply."]);
    assert_eq!(code, Some(0), "{out}{err}");

    let empty = slice.root().join("empty-bin");
    std::fs::create_dir_all(&empty).unwrap();
    let (out, err, code) = mp_send(&slice, &empty, &[]);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(
        err.contains("no `hc` on PATH") && err.contains("the notes stay open"),
        "{err}"
    );
    assert_eq!(note_states(&slice), vec![NoteState::Open; 2]);

    let bin = slice.root().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let log = slice.root().join("hc.log");
    let hc = bin.join("hc");
    std::fs::write(
        &hc,
        format!(
            "#!/bin/sh\necho \"$@\" >> {}\ncase \"$1\" in\n  ls) echo '{{\"terminals\":[]}}' ;;\n  *) echo '{{}}' ;;\nesac\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (out, err, code) = mp_send(&slice, &bin, &["--json"]);
    assert_eq!(code, Some(0), "{out}{err}");
    let answer: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(answer["outcome"], "started");
    assert_eq!(answer["ids"].as_array().map(Vec::len), Some(2), "{out}");
    let batch = std::path::PathBuf::from(answer["batch"].as_str().unwrap());
    assert!(batch.starts_with(slice.root().join("notes")), "{out}");
    assert!(
        std::fs::read_to_string(&batch)
            .unwrap()
            .starts_with("I have notes on 2 emails.\n"),
        "{out}"
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    let run = calls.lines().nth(1).unwrap_or_default();
    assert!(
        run.starts_with(&format!(
            "run --bg --no-parent --name email --cwd {}",
            slice.root().display()
        )),
        "{calls}"
    );
    assert!(run.contains(&batch.display().to_string()), "{calls}");
    assert_eq!(note_states(&slice), vec![NoteState::HandedOff; 2]);

    let (out, err, code) = mp_send(&slice, &bin, &[]);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(err.ends_with("No open notes to send\n"), "{err}");

    let (out, err, code) = slice.mp(&["notes", "new", "--text", "Ask Ada."]);
    assert_eq!(code, Some(0), "{out}{err}");
    let (out, err, code) = mp_send(&slice, &bin, &[]);
    assert_eq!(code, Some(0), "{out}{err}");
    assert_eq!(out, "\u{2713} Started the agent on 1 note\n");
}
