//! The net under `conversation.patch.complete` (D3j): a client that holds
//! the conversation list of every mailbox whole and only folds the
//! `conversation.patch`es it hears ends each randomised sequence of writes
//! with the rows and the order a fresh `message.list_conversations` of every
//! mailbox answers.
//!
//! The writes are the daemon's own, against the fake IMAP and SMTP servers:
//! a delivery that starts a conversation and one that answers a held one, a
//! flag another client set on the server, a message gone from it, a read or
//! flag change, an archive, a move back, a delete, a reply sent (a Sent copy
//! joining the conversation and the flag on its source), a reply draft saved
//! and later discarded (`has_draft`), and a note set and later cleared
//! (`note`). The client reads a mailbox again only on a `reset`, as the
//! protocol text says it may.
//!
//! A sequence ends once the daemon is quiet: the fold is compared with fresh
//! listings until they agree or the deadline passes, so a publish that comes
//! a moment after its commit is waited for and a missing one fails. A write
//! whose target is already gone (the patch removing it was still on its
//! way) settles at once and the client must then no longer hold the row: no
//! step is excused from the comparison.
//!
//! `MP_MODEL_SEQUENCES` sets how many sequences run (the default keeps the
//! suite fast; the acceptance run of D3j used 500) and `MP_MODEL_SEED` the
//! seed, which a failure prints.

mod support;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde_json::{json, Value};

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::listing::{
    ConversationPatch, ConversationPatchOp, ConversationRow, ConversationRowsChunk,
    MessageListStreamStarted, CONVERSATION_PATCH_COMPLETE, METHOD_MESSAGE_LIST_CONVERSATIONS,
};
use mp_protocol::{EventEnvelope, METHOD_MESSAGE_CONVERSATIONS, METHOD_STATE_EVENT};

use support::parity::socket_path;
use support::wire_fixture::{assert_ok, WireRoot, ACCOUNT, ADDRESS, INBOX};

/// How long any answer, or a sequence's settling, may take: a bound.
const DEADLINE: Duration = Duration::from_secs(30);
/// How long the client listens before it compares again.
const LISTEN: Duration = Duration::from_millis(250);
const KIND_CONVERSATION_PATCH: &str = "conversation.patch";
/// The conversation lists the client holds.
const MAILBOXES: [&str; 4] = ["inbox", "archive", "sent", "trash"];
/// Sequences run when `MP_MODEL_SEQUENCES` is unset.
const DEFAULT_SEQUENCES: usize = 12;

/// A message `<id@example.org>` dated `day` of July 2026, answering
/// `parent` (a `Message-ID` with its brackets) when one is named.
fn message(id: &str, day: u32, parent: Option<&str>) -> Vec<u8> {
    let reply = parent
        .map(|p| format!("In-Reply-To: {p}\r\nReferences: {p}\r\n"))
        .unwrap_or_default();
    format!(
        "Message-ID: <{id}@example.org>\r\nFrom: ada@example.org\r\nTo: {ADDRESS}\r\n\
         Subject: {id}\r\n{reply}Date: {day:02} Jul 2026 09:00:00 +0000\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\nbody\r\n"
    )
    .into_bytes()
}

/// Two connections: `conn` makes the calls and reads the listings, whose
/// chunks only it receives; `watcher` only hears the patches, so none is
/// skipped while a listing streams.
async fn connect(root: &Path) -> Connection {
    let mut conn = tokio::time::timeout(DEADLINE, Connection::connect(&socket_path(root)))
        .await
        .unwrap()
        .unwrap();
    let agreed = tokio::time::timeout(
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
            &[METHOD_MESSAGE_LIST_CONVERSATIONS],
            &[CONVERSATION_PATCH_COMPLETE],
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        agreed
            .capabilities
            .iter()
            .any(|c| c == CONVERSATION_PATCH_COMPLETE),
        "the daemon names the promise this test holds it to"
    );
    call(&mut conn, "state.bootstrap", json!({})).await;
    conn
}

async fn try_call(
    conn: &mut Connection,
    method: &str,
    params: Value,
) -> Result<Value, ClientError> {
    tokio::time::timeout(DEADLINE, conn.call(method, params))
        .await
        .unwrap_or_else(|_| panic!("{method} went unanswered"))
}

async fn call(conn: &mut Connection, method: &str, params: Value) -> Value {
    try_call(conn, method, params.clone())
        .await
        .unwrap_or_else(|e| panic!("{method} {params}: {e}"))
}

/// `mailbox`'s conversations as `message.list_conversations` streams them.
async fn conversations(conn: &mut Connection, mailbox: &str) -> Vec<ConversationRow> {
    let answer = call(
        conn,
        METHOD_MESSAGE_LIST_CONVERSATIONS,
        json!({"account": ACCOUNT, "mailbox": mailbox}),
    )
    .await;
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

/// A member the client picked: its row, the mailbox the client holds it
/// in, and the conversation's newest message.
struct Picked {
    id: i64,
    mailbox: &'static str,
    message_id: String,
    selector: String,
    subject: String,
}

/// The client: every conversation list read once, then edited by patches
/// only.
struct Client {
    conn: Connection,
    watcher: Connection,
    held: BTreeMap<String, Vec<ConversationRow>>,
    /// What it heard, for a failure message.
    log: Vec<String>,
    resets: usize,
}

impl Client {
    async fn new(root: &Path) -> Client {
        let watcher = connect(root).await;
        let mut conn = connect(root).await;
        let mut held = BTreeMap::new();
        for mailbox in MAILBOXES {
            held.insert(mailbox.to_string(), conversations(&mut conn, mailbox).await);
        }
        Client {
            conn,
            watcher,
            held,
            log: Vec::new(),
            resets: 0,
        }
    }

    /// Fold every patch heard within [`LISTEN`] of the last one, in order.
    async fn listen(&mut self) {
        while let Ok(Some(notification)) =
            tokio::time::timeout(LISTEN, self.watcher.next_notification()).await
        {
            if notification.method != METHOD_STATE_EVENT {
                continue;
            }
            let event: EventEnvelope = serde_json::from_value(notification.params).unwrap();
            if event.kind != KIND_CONVERSATION_PATCH {
                continue;
            }
            let patch: ConversationPatch = serde_json::from_value(event.payload.clone()).unwrap();
            if patch.account != ACCOUNT {
                continue;
            }
            self.log
                .push(format!("{} {}", event.revision, event.payload));
            let Some(held) = self.held.get_mut(&patch.mailbox) else {
                continue;
            };
            if apply(held, patch.ops) {
                self.resets += 1;
                *held = conversations(&mut self.conn, &patch.mailbox).await;
            }
        }
    }

    /// The first mailbox whose fold differs from a fresh listing, if any.
    async fn differs(&mut self) -> Option<(String, Vec<ConversationRow>, Vec<ConversationRow>)> {
        for mailbox in MAILBOXES {
            let fresh = conversations(&mut self.conn, mailbox).await;
            let held = &self.held[mailbox];
            if *held != fresh {
                return Some((mailbox.to_string(), held.clone(), fresh));
            }
        }
        None
    }

    /// Listen and compare until the fold agrees with fresh listings.
    async fn settle(&mut self, seed: u64, sequence: usize, steps: &[String]) {
        let start = Instant::now();
        loop {
            self.listen().await;
            let Some((mailbox, held, fresh)) = self.differs().await else {
                return;
            };
            if start.elapsed() > DEADLINE {
                panic!(
                    "seed {seed}, sequence {sequence} ({steps:?}): the fold of {mailbox} \
                     is not what a fresh listing answers\nfold:  {held:#?}\nfresh: {fresh:#?}\n\
                     heard: {:#?}",
                    self.log
                );
            }
        }
    }

    /// A random member of a random conversation the client holds in one of
    /// `mailboxes`, once the patches an earlier step published are folded.
    async fn pick(&mut self, rng: &mut StdRng, mailboxes: &[&'static str]) -> Option<Picked> {
        self.listen().await;
        let mailbox = mailboxes[rng.gen_range(0..mailboxes.len())];
        let rows = &self.held[mailbox];
        if rows.is_empty() {
            return None;
        }
        let row = &rows[rng.gen_range(0..rows.len())];
        let id = row.member_ids[rng.gen_range(0..row.member_ids.len())];
        Some(Picked {
            id,
            mailbox,
            message_id: row.latest.message_id.clone(),
            selector: row.latest.selector.clone(),
            subject: row.latest.subject.clone(),
        })
    }

    fn holds(&self, mailbox: &str, id: i64) -> bool {
        self.held[mailbox]
            .iter()
            .any(|row| row.member_ids.contains(&id))
    }
}

async fn mp(wire: &Arc<WireRoot>, args: Vec<String>) -> std::process::Output {
    let wire = Arc::clone(wire);
    tokio::task::spawn_blocking(move || {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        wire.mp(&args)
    })
    .await
    .unwrap()
}

/// What the test delivers next, and what it left open.
struct Server {
    next: u32,
    next_day: u32,
    sends: u32,
    /// Reply drafts saved and not yet discarded.
    drafts: Vec<String>,
    /// Notes set, still open and not yet cleared.
    notes: Vec<String>,
    /// Notes closed by `note.done` and not yet cleared.
    closed: Vec<String>,
}

/// The context a failed step prints.
struct Run<'a> {
    seed: u64,
    sequence: usize,
    steps: &'a [String],
}

/// A write on a member the client picked. When the daemon answers that the
/// row is gone, the patch removing it was still on its way: the client
/// settles at once and must then no longer hold the row.
async fn act(
    client: &mut Client,
    run: &Run<'_>,
    method: &str,
    params: Value,
    picked: &Picked,
    name: String,
) -> String {
    match try_call(&mut client.conn, method, params.clone()).await {
        Ok(_) => name,
        Err(e) if e.to_string().contains("holds no message") => {
            let mut steps = run.steps.to_vec();
            steps.push(format!("{name} (gone)"));
            client.settle(run.seed, run.sequence, &steps).await;
            assert!(
                !client.holds(picked.mailbox, picked.id),
                "seed {}, sequence {} ({steps:?}): the daemon says row {} is gone \
                 but the settled fold of {} still holds it",
                run.seed,
                run.sequence,
                picked.id,
                picked.mailbox
            );
            format!("{name} (gone, settled)")
        }
        Err(e) => panic!("{method} {params}: {e}"),
    }
}

/// One random write, named for a failure message.
async fn step(
    rng: &mut StdRng,
    run: &Run<'_>,
    wire: &Arc<WireRoot>,
    client: &mut Client,
    server: &mut Server,
) -> String {
    let account = ACCOUNT;
    match rng.gen_range(0..13) {
        0 | 1 => {
            // A new conversation, or a message answering a held one, announced
            // to an idling session, so the push ingest may land it before, or
            // instead of, the pass a sync runs.
            let parent = if rng.gen_bool(0.5) {
                client
                    .pick(rng, &["inbox", "archive", "sent"])
                    .await
                    .map(|p| p.message_id)
            } else {
                None
            };
            let id = format!("m{}", server.next);
            server.next += 1;
            server.next_day = server.next_day % 28 + 1;
            let uid = wire
                .imap
                .deliver(INBOX, message(&id, server.next_day, parent.as_deref()));
            let what = match &parent {
                Some(p) => format!("deliver {id} as {uid} answering {p}"),
                None => format!("deliver {id} as {uid}, a new conversation"),
            };
            if rng.gen_bool(0.5) {
                assert_ok(&mp(wire, vec!["sync".into()]).await, "mp sync");
                format!("{what}, then sync")
            } else {
                what
            }
        }
        2 => {
            let held = wire.imap.contents(INBOX);
            if held.is_empty() {
                return "flag on the server (none)".into();
            }
            let uid = held[rng.gen_range(0..held.len())].uid;
            let flags: &[&str] = match rng.gen_range(0..3) {
                0 => &["\\Seen"],
                1 => &["\\Flagged"],
                _ => &[],
            };
            wire.imap.set_flags(INBOX, uid, flags);
            assert_ok(&mp(wire, vec!["sync".into()]).await, "mp sync");
            format!("server flags {uid} {flags:?}")
        }
        3 => {
            // Another client expunges a message that is not the last, so no
            // UID is reused: the rest are served again with their flags.
            let held = wire.imap.contents(INBOX);
            if held.len() < 3 {
                return "remove on the server (too few)".into();
            }
            let gone = held[rng.gen_range(0..held.len() - 1)].uid;
            let kept: Vec<_> = held.iter().filter(|m| m.uid != gone).cloned().collect();
            wire.imap.set_mail(
                INBOX,
                11,
                kept.iter()
                    .map(|m| (m.uid, m.raw.clone().expect("a delivered message")))
                    .collect(),
            );
            for m in &kept {
                let flags: Vec<&str> = m.flags.iter().map(String::as_str).collect();
                wire.imap.set_flags(INBOX, m.uid, &flags);
            }
            assert_ok(&mp(wire, vec!["sync".into()]).await, "mp sync");
            format!("server removes {gone}")
        }
        4 => {
            let Some(p) = client.pick(rng, &["inbox"]).await else {
                return "read (empty)".into();
            };
            let read = rng.gen_bool(0.5);
            let params = json!({"account": account, "row_id": p.id, "read": read, "settle": false});
            let name = format!("set_read {} {read}", p.id);
            act(client, run, "message.set_read", params, &p, name).await
        }
        5 => {
            let Some(p) = client.pick(rng, &["inbox", "archive"]).await else {
                return "flag (empty)".into();
            };
            let flagged = rng.gen_bool(0.5);
            let params =
                json!({"account": account, "row_id": p.id, "flagged": flagged, "settle": false});
            let name = format!("set_flag {} {} {flagged}", p.mailbox, p.id);
            act(client, run, "message.set_flag", params, &p, name).await
        }
        6 => {
            if rng.gen_bool(0.5) {
                let Some(p) = client.pick(rng, &["inbox"]).await else {
                    return "archive (empty)".into();
                };
                let params = json!({"account": account, "row_id": p.id, "settle": false});
                let name = format!("archive {}", p.id);
                act(client, run, "message.archive", params, &p, name).await
            } else {
                let Some(p) = client.pick(rng, &["archive"]).await else {
                    return "move back (empty)".into();
                };
                let params = json!({"account": account, "row_id": p.id,
                    "destination": "inbox", "settle": false});
                let name = format!("move {} to inbox", p.id);
                act(client, run, "message.move", params, &p, name).await
            }
        }
        7 => {
            let Some(p) = client.pick(rng, &["inbox", "archive"]).await else {
                return "delete (empty)".into();
            };
            let params = json!({"account": account, "row_id": p.id, "settle": false});
            let name = format!("delete {} {}", p.mailbox, p.id);
            act(client, run, "message.delete", params, &p, name).await
        }
        8 | 9 => {
            // A reply draft saved on a member, or one saved earlier discarded.
            if !server.drafts.is_empty() && rng.gen_bool(0.5) {
                let draft = server
                    .drafts
                    .swap_remove(rng.gen_range(0..server.drafts.len()));
                call(
                    &mut client.conn,
                    "draft.discard",
                    json!({"account": account, "id": draft}),
                )
                .await;
                return format!("discard draft {draft}");
            }
            let Some(p) = client.pick(rng, &["inbox", "archive", "sent"]).await else {
                return "reply draft (empty)".into();
            };
            let params = json!({"account": account, "source": {"row_id": p.id}});
            match try_call(&mut client.conn, "draft.reply", params.clone()).await {
                Ok(draft) => {
                    let id = draft["id"].as_str().unwrap().to_string();
                    server.drafts.push(id.clone());
                    format!("reply draft {id} on {} {}", p.mailbox, p.id)
                }
                Err(e) if e.to_string().contains("holds no message") => {
                    let name = format!("reply draft on {} {}", p.mailbox, p.id);
                    act(client, run, "draft.reply", params, &p, name).await
                }
                Err(e) => panic!("draft.reply {params}: {e}"),
            }
        }
        10 | 11 => {
            // A note set on a conversation's newest message, an open one
            // closed, or one cleared.
            let kept = server.notes.len() + server.closed.len();
            if kept > 0 && rng.gen_bool(0.5) {
                if !server.notes.is_empty() && rng.gen_bool(0.5) {
                    let note = server
                        .notes
                        .swap_remove(rng.gen_range(0..server.notes.len()));
                    call(
                        &mut client.conn,
                        "note.done",
                        json!({"id": note, "result": "answered"}),
                    )
                    .await;
                    server.closed.push(note.clone());
                    return format!("close note {note}");
                }
                let at = rng.gen_range(0..kept);
                let note = if at < server.notes.len() {
                    server.notes.swap_remove(at)
                } else {
                    server.closed.swap_remove(at - server.notes.len())
                };
                call(&mut client.conn, "note.clear", json!({"id": note})).await;
                return format!("clear note {note}");
            }
            let Some(p) = client.pick(rng, &["inbox", "archive", "sent"]).await else {
                return "note (empty)".into();
            };
            let params =
                json!({"account": account, "text": "Summarize it.", "selector": p.selector});
            match try_call(&mut client.conn, "note.set", params.clone()).await {
                Ok(note) => {
                    // A message that already has a note gets it back, by
                    // the same id: file it once, by the state it now has.
                    let id = note["id"].as_str().unwrap().to_string();
                    server.notes.retain(|n| *n != id);
                    server.closed.retain(|n| *n != id);
                    if note["state"] == "done" {
                        server.closed.push(id.clone());
                    } else {
                        server.notes.push(id.clone());
                    }
                    format!("note {id} on {}", p.selector)
                }
                Err(e) => {
                    // The message left the mailbox while the patch saying so
                    // was on its way: settle, and the fold must agree.
                    let mut steps = run.steps.to_vec();
                    steps.push(format!("note on {} refused: {e}", p.selector));
                    client.settle(run.seed, run.sequence, &steps).await;
                    format!("note on {} (refused, settled)", p.selector)
                }
            }
        }
        _ => {
            let Some(p) = client.pick(rng, &["inbox"]).await else {
                return "reply (empty)".into();
            };
            server.sends += 1;
            let draft = format!("a11ce{:011x}", server.sends);
            let selector = wire.draft(
                &draft,
                "ada@example.org",
                &format!("Re: {}", p.subject),
                "ok",
            );
            let path = wire.drafts_dir().join(format!("{draft}.md"));
            let text = std::fs::read_to_string(&path).unwrap().replacen(
                &format!("id: {draft}\n"),
                &format!("id: {draft}\nin_reply_to: \"{}\"\n", p.message_id),
                1,
            );
            std::fs::write(&path, text).unwrap();
            assert_ok(
                &mp(
                    wire,
                    vec!["draft".into(), "send".into(), selector, "-y".into()],
                )
                .await,
                "mp draft send",
            );
            let settled = Arc::clone(wire);
            tokio::task::spawn_blocking(move || settled.sent_once_settled())
                .await
                .unwrap();
            format!("reply to {}", p.message_id)
        }
    }
}

/// Randomised sequences of every write the fake servers can drive end with
/// the fold equal to fresh listings of every conversation list.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_folding_conversation_patches_ends_every_random_sequence_with_fresh_lists() {
    let sequences = std::env::var("MP_MODEL_SEQUENCES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(DEFAULT_SEQUENCES);
    let seed = std::env::var("MP_MODEL_SEED")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| rand::thread_rng().gen());
    let mut rng = StdRng::seed_from_u64(seed);

    let mut server = Server {
        next: 7,
        next_day: 6,
        sends: 0,
        drafts: Vec::new(),
        notes: Vec::new(),
        closed: Vec::new(),
    };
    let mut wire = WireRoot::new();
    // Six messages, two of which answer earlier ones: conversations of one
    // and of three to start from.
    let parent = |uid: u32| match uid {
        4 => Some("<m2@example.org>"),
        6 => Some("<m4@example.org>"),
        _ => None,
    };
    wire.imap.set_mail(
        INBOX,
        11,
        (1..=6)
            .map(|uid| (uid, message(&format!("m{uid}"), uid, parent(uid))))
            .collect(),
    );
    wire.start(&[]);
    let wire = Arc::new(wire);
    assert_ok(&mp(&wire, vec!["sync".into()]).await, "the first mp sync");

    let mut client = Client::new(wire.root()).await;
    assert!(
        client.held["inbox"].iter().any(|r| r.member_ids.len() == 3),
        "the seeded thread is one conversation: {:#?}",
        client.held["inbox"]
    );
    for sequence in 0..sequences {
        let length = rng.gen_range(1..=4);
        let mut steps = Vec::new();
        for _ in 0..length {
            let run = Run {
                seed,
                sequence,
                steps: &steps,
            };
            let done = step(&mut rng, &run, &wire, &mut client, &mut server).await;
            steps.push(done);
        }
        client.settle(seed, sequence, &steps).await;
        // Shown with `--nocapture`: which writes a run drew.
        eprintln!("seed {seed}, sequence {sequence}: {steps:?}");
    }
}
