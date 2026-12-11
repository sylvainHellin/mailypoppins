//! The net under `list.patch.complete` (D3i): a client that holds every flat
//! list of the account whole and only folds the `list.patch`es it hears ends
//! each randomised sequence of writes with the rows, the order and the total
//! a fresh `message.list_window` of every mailbox answers.
//!
//! The writes are the daemon's own, against the fake IMAP and SMTP servers:
//! a message delivered on the server, a flag another client set there, a
//! message gone from it, a pass that fetches nothing new, a read or flag
//! change, an archive, a move back, a delete, and a reply sent, which files a
//! copy in Sent and marks the message it answers. The client reads a mailbox
//! again only on a `reset`, as the protocol text says it may.
//!
//! A sequence ends once the daemon is quiet: the fold is compared with fresh
//! reads until they agree or the deadline passes, so a publish that comes a
//! moment after its commit is waited for and a missing one fails.
//!
//! `MP_MODEL_SEQUENCES` sets how many sequences run (the default keeps the
//! suite fast; the acceptance run of D3i used 500) and `MP_MODEL_SEED` the
//! seed, which a failure prints.

mod support;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde_json::{json, Value};

use mp_client::{ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::{EventEnvelope, METHOD_STATE_EVENT};

use support::parity::socket_path;
use support::wire_fixture::{assert_ok, WireRoot, ACCOUNT, ADDRESS, INBOX};

/// How long any answer, or a sequence's settling, may take: a bound.
const DEADLINE: Duration = Duration::from_secs(30);
/// How long the client listens before it compares again.
const LISTEN: Duration = Duration::from_millis(250);
const KIND_LIST_PATCH: &str = "list.patch";
/// The flat lists the client holds.
const MAILBOXES: [&str; 4] = ["inbox", "archive", "sent", "trash"];
/// Sequences run when `MP_MODEL_SEQUENCES` is unset.
const DEFAULT_SEQUENCES: usize = 12;

/// A message `<id@example.org>` dated `day` of July 2026.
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
    tokio::time::timeout(DEADLINE, conn.call(method, params.clone()))
        .await
        .unwrap_or_else(|_| panic!("{method} went unanswered"))
        .unwrap_or_else(|e| panic!("{method} {params}: {e}"))
}

/// A write on a row the client picked, named for a failure message. The
/// patch that removed the row may still be on its way, so a refusal that the
/// row is gone is a no-op: the fold must agree with fresh reads anyway.
async fn act(conn: &mut Connection, method: &str, params: Value, name: String) -> String {
    match tokio::time::timeout(DEADLINE, conn.call(method, params.clone()))
        .await
        .unwrap_or_else(|_| panic!("{method} went unanswered"))
    {
        Ok(_) => name,
        Err(e) if e.to_string().contains("holds no message") => format!("{name} (gone)"),
        Err(e) => panic!("{method} {params}: {e}"),
    }
}

/// A whole mailbox as the client holds it.
#[derive(Debug, Clone, PartialEq)]
struct Held {
    rows: Vec<Value>,
    total: u64,
    as_of: u64,
}

async fn read_whole(conn: &mut Connection, mailbox: &str) -> Held {
    let window = call(
        conn,
        "message.list_window",
        json!({"account": ACCOUNT, "mailbox": mailbox, "anchor": {"edge": "start"}, "after": 5000}),
    )
    .await;
    Held {
        rows: window["rows"].as_array().unwrap().clone(),
        total: window["total"].as_u64().unwrap(),
        as_of: window["as_of"].as_u64().unwrap(),
    }
}

fn ord_of(row: &Value) -> (i64, i64) {
    (
        row["ord"][0].as_i64().unwrap(),
        row["ord"][1].as_i64().unwrap(),
    )
}

/// The client: every flat list read once, then edited by patches only.
struct Client {
    conn: Connection,
    held: BTreeMap<String, Held>,
    /// What it heard, for a failure message.
    log: Vec<String>,
}

impl Client {
    async fn new(root: &Path) -> Client {
        let mut conn = connect(root).await;
        call(&mut conn, "state.bootstrap", json!({})).await;
        let mut held = BTreeMap::new();
        for mailbox in MAILBOXES {
            held.insert(mailbox.to_string(), read_whole(&mut conn, mailbox).await);
        }
        Client {
            conn,
            held,
            log: Vec::new(),
        }
    }

    /// Fold every patch heard within [`LISTEN`] of the last one.
    async fn listen(&mut self) {
        let mut heard: Vec<EventEnvelope> = Vec::new();
        while let Ok(Some(notification)) =
            tokio::time::timeout(LISTEN, self.conn.next_notification()).await
        {
            if notification.method == METHOD_STATE_EVENT {
                heard.push(serde_json::from_value(notification.params).unwrap());
            }
        }
        for event in heard {
            if event.kind != KIND_LIST_PATCH || event.payload["account"] != ACCOUNT {
                continue;
            }
            let mailbox = event.payload["mailbox"].as_str().unwrap().to_string();
            self.log
                .push(format!("{} {}", event.revision, event.payload));
            let Some(held) = self.held.get(&mailbox) else {
                continue;
            };
            if event.revision <= held.as_of {
                continue;
            }
            let mut held = held.clone();
            let mut reset = false;
            for op in event.payload["ops"].as_array().unwrap() {
                match op["op"].as_str().unwrap() {
                    "insert" | "update" => {
                        let row = op["row"].clone();
                        let known = held.rows.iter().any(|r| r["id"] == row["id"]);
                        held.rows.retain(|r| r["id"] != row["id"]);
                        if op["op"] == "insert" || known {
                            held.rows.push(row);
                        }
                    }
                    "remove" => held.rows.retain(|r| r["id"] != op["id"]),
                    _ => reset = true,
                }
            }
            if reset {
                held = read_whole(&mut self.conn, &mailbox).await;
            } else {
                held.rows.sort_by_key(|row| std::cmp::Reverse(ord_of(row)));
                held.total = event.payload["total"].as_u64().unwrap();
                held.as_of = event.revision;
            }
            self.held.insert(mailbox, held);
        }
    }

    /// The first mailbox whose fold differs from a fresh read, if any.
    async fn differs(&mut self) -> Option<(String, Held, Held)> {
        for mailbox in MAILBOXES {
            let fresh = read_whole(&mut self.conn, mailbox).await;
            let held = &self.held[mailbox];
            if held.rows != fresh.rows || held.total != fresh.total {
                return Some((mailbox.to_string(), held.clone(), fresh));
            }
        }
        None
    }

    /// Listen and compare until the fold agrees with fresh reads.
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
                     is not what a fresh read answers\nfold:  {:?}\nfresh: {:?}\nheard: {:#?}",
                    held.rows, fresh.rows, self.log
                );
            }
        }
    }

    /// A random row the client holds in `mailbox`, by id, once the patches
    /// an earlier step of the sequence published are folded.
    async fn pick(&mut self, rng: &mut StdRng, mailbox: &str) -> Option<i64> {
        self.listen().await;
        let rows = &self.held[mailbox].rows;
        (!rows.is_empty()).then(|| rows[rng.gen_range(0..rows.len())]["id"].as_i64().unwrap())
    }

    fn subject_of(&self, mailbox: &str, id: i64) -> String {
        self.held[mailbox]
            .rows
            .iter()
            .find(|r| r["id"] == id)
            .and_then(|r| r["subject"].as_str())
            .unwrap_or_default()
            .to_string()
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

/// What the test delivers next: a fresh Message-ID and a date.
struct Server {
    next: u32,
    next_day: u32,
}

/// One random write, named for a failure message.
async fn step(
    rng: &mut StdRng,
    wire: &Arc<WireRoot>,
    client: &mut Client,
    server: &mut Server,
    sends: &mut u32,
) -> String {
    let account = ACCOUNT;
    match rng.gen_range(0..10) {
        0 | 1 => {
            // Announced to an idling session, so the push ingest may land it
            // before, or instead of, the pass a sync runs.
            let id = format!("m{}", server.next);
            server.next += 1;
            server.next_day = server.next_day % 28 + 1;
            let uid = wire.imap.deliver(INBOX, dated(&id, server.next_day));
            if rng.gen_bool(0.5) {
                assert_ok(&mp(wire, vec!["sync".into()]).await, "mp sync");
                format!("deliver {id} as {uid}, then sync")
            } else {
                format!("deliver {id} as {uid}")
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
            assert_ok(&mp(wire, vec!["sync".into()]).await, "mp sync");
            "sync, nothing new".into()
        }
        5 => {
            let Some(id) = client.pick(rng, "inbox").await else {
                return "read (empty)".into();
            };
            let read = rng.gen_bool(0.5);
            let params = json!({"account": account, "row_id": id, "read": read, "settle": false});
            let name = format!("set_read {id} {read}");
            act(&mut client.conn, "message.set_read", params, name).await
        }
        6 => {
            let mailbox = MAILBOXES[rng.gen_range(0..2)];
            let Some(id) = client.pick(rng, mailbox).await else {
                return "flag (empty)".into();
            };
            let flagged = rng.gen_bool(0.5);
            let params =
                json!({"account": account, "row_id": id, "flagged": flagged, "settle": false});
            let name = format!("set_flag {mailbox} {id} {flagged}");
            act(&mut client.conn, "message.set_flag", params, name).await
        }
        7 => {
            if rng.gen_bool(0.5) {
                let Some(id) = client.pick(rng, "inbox").await else {
                    return "archive (empty)".into();
                };
                let params = json!({"account": account, "row_id": id, "settle": false});
                let name = format!("archive {id}");
                act(&mut client.conn, "message.archive", params, name).await
            } else {
                let Some(id) = client.pick(rng, "archive").await else {
                    return "move back (empty)".into();
                };
                let params = json!({"account": account, "row_id": id,
                    "destination": "inbox", "settle": false});
                let name = format!("move {id} to inbox");
                act(&mut client.conn, "message.move", params, name).await
            }
        }
        8 => {
            let mailbox = MAILBOXES[rng.gen_range(0..2)];
            let Some(id) = client.pick(rng, mailbox).await else {
                return "delete (empty)".into();
            };
            let params = json!({"account": account, "row_id": id, "settle": false});
            let name = format!("delete {mailbox} {id}");
            act(&mut client.conn, "message.delete", params, name).await
        }
        _ => {
            let Some(id) = client.pick(rng, "inbox").await else {
                return "reply (empty)".into();
            };
            let subject = client.subject_of("inbox", id);
            *sends += 1;
            let draft = format!("a11ce{:011x}", *sends);
            let selector = wire.draft(&draft, "ada@example.org", &format!("Re: {subject}"), "ok");
            let path = wire.drafts_dir().join(format!("{draft}.md"));
            let text = std::fs::read_to_string(&path).unwrap().replacen(
                &format!("id: {draft}\n"),
                &format!("id: {draft}\nin_reply_to: \"<{subject}@example.org>\"\n"),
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
            format!("reply to {subject}")
        }
    }
}

/// Randomised sequences of every write the fake servers can drive end with
/// the fold equal to fresh reads of every flat list.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_folding_patches_ends_every_random_sequence_with_fresh_lists() {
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
    };
    let mut wire = WireRoot::new();
    wire.imap.set_mail(
        INBOX,
        11,
        (1..=6)
            .map(|uid| (uid, dated(&format!("m{uid}"), uid)))
            .collect(),
    );
    wire.start(&[]);
    let wire = Arc::new(wire);
    assert_ok(&mp(&wire, vec!["sync".into()]).await, "the first mp sync");

    let mut client = Client::new(wire.root()).await;
    let mut sends = 0;
    for sequence in 0..sequences {
        let length = rng.gen_range(1..=4);
        let mut steps = Vec::new();
        for _ in 0..length {
            steps.push(step(&mut rng, &wire, &mut client, &mut server, &mut sends).await);
        }
        client.settle(seed, sequence, &steps).await;
    }
}
