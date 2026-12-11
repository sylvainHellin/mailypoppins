//! The TUI folds the daemon's `list.patch` and `conversation.patch` events
//! into the list it holds instead of reading the list again (T3).
//!
//! Every row runs the real daemon over a store seeded as
//! `tests/daemon_conversation_patch_replay.rs` seeds its own: a thread across
//! the Inbox, Later and the Archive, a thread of the Inbox a block reaches
//! into, conversations of one. The events are the ones the daemon queued for a
//! subscribed connection, handed to `App::apply_event` in revision order as
//! the session hands them, after each step of that test's sequence. After each
//! step the list the `App` holds must equal a fresh read, with the cursor, the
//! mark and the expanded conversation where they were, and no list read sent.

use serde_json::{json, Value};

use mp_protocol::state::Bootstrap;
use mp_protocol::EventEnvelope;

use super::daemon::{CallLog, TestDaemon};
use crate::catalogue::ListedFolder;
use crate::config::GlobalConfig;
use crate::ingest::{ingest_message, record_mailbox_cursor, IngestInput, MailboxCursor};
use crate::store::{BlobStore, Store};
use crate::tui::app::{
    build_mailboxes, mailbox_key, Action, App, BgResult, EntryKey, MailboxInfo, MailboxKind,
};
use crate::tui::bg::handle_bg_result;
use crate::tui::patch::{CONVERSATION_PATCH_COMPLETE, LIST_PATCH_COMPLETE};
use crate::tui::queries::{list_mailbox, Queries};

const A: &str = "t3";
const INSTANCE: &str = "tui-test";
const MAILBOXES: [&str; 4] = ["inbox", "Later", "archive", "Junk"];

const CONFIG: &str = r#"
[[accounts]]
name = "t3"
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

/// The daemon methods that read a whole list.
const LIST_READS: [&str; 3] = [
    "message.list",
    "message.list_stream",
    mp_protocol::listing::METHOD_MESSAGE_LIST_CONVERSATIONS,
];

fn store() -> Store {
    Store::open(crate::config::store_path(A)).expect("a store")
}

/// Ingest `<id>` into `mailbox`, a reply to `<parent>` when one is named.
fn ingest(mailbox: &str, uid: i64, id: &str, parent: Option<&str>, from: &str, day: u32) {
    let reply = parent
        .map(|p| format!("In-Reply-To: <{p}>\r\nReferences: <{p}>\r\n"))
        .unwrap_or_default();
    let raw = format!(
        "From: {from}\r\nTo: alpha@example.com\r\nSubject: {id}\r\nMessage-ID: <{id}>\r\n\
         {reply}Date: {:02} Oct 2026 10:{:02}:00 +0000\r\n\r\nbody\r\n",
        1 + day % 28,
        day % 60
    );
    let email = crate::parse::parse_rfc822_to_fetched_email(raw.as_bytes()).expect("a message");
    ingest_message(
        &store(),
        &BlobStore::for_account(A),
        &IngestInput {
            account: A,
            mailbox,
            uid,
            email: &email,
            raw: Some(raw.as_bytes()),
        },
    )
    .expect("ingest a fixture message");
}

fn seed() {
    std::fs::create_dir_all(crate::config::account_dir(A)).expect("an account dir");
    let store = store();
    let listed = vec![
        ListedFolder::named("INBOX").with_attributes(&["\\Inbox"]),
        ListedFolder::named("Junk").with_attributes(&["\\Junk"]),
        ListedFolder::named("Later"),
        ListedFolder::named("Archive").with_attributes(&["\\Archive"]),
    ];
    crate::catalogue::listing::replace(&store, A, &listed).expect("the folders");
    for mailbox in MAILBOXES {
        let cursor = MailboxCursor {
            uidvalidity: Some(7),
            last_uid: Some(100_000),
            ..MailboxCursor::default()
        };
        record_mailbox_cursor(&store, A, mailbox, &cursor).expect("a cursor");
    }
    drop(store);
    let ok = "Friend <friend@ok.example>";
    let other = "Other <other@ok.example>";
    let spam = "Spam <spam@x.com>";
    ingest("inbox", 11, "t1r@x", None, ok, 10);
    ingest("Later", 12, "t1a@x", Some("t1r@x"), other, 12);
    ingest("archive", 13, "t1b@x", Some("t1a@x"), ok, 14);
    ingest("inbox", 14, "t1c@x", Some("t1b@x"), other, 16);
    ingest("inbox", 15, "t2r@x", None, ok, 20);
    ingest("inbox", 16, "t2a@x", Some("t2r@x"), other, 22);
    ingest("inbox", 17, "t2s@x", Some("t2a@x"), spam, 24);
    for i in 0..4 {
        ingest("inbox", 20 + i, &format!("s{i}@x"), None, ok, 30 + i as u32);
    }
    ingest("inbox", 30, "sp0@x", None, spam, 5);
    ingest("Later", 31, "l0@x", None, ok, 8);
}

/// The row id of `<mid>` in `mailbox`.
fn id_in(mid: &str, mailbox: &str) -> i64 {
    store()
        .conn()
        .query_row(
            "SELECT id FROM messages WHERE message_id = ?1 AND mailbox = ?2 ORDER BY id",
            [format!("<{mid}>"), mailbox.to_string()],
            |r| r.get(0),
        )
        .unwrap_or_else(|e| panic!("{mid} in {mailbox}: {e}"))
}

/// The replayed changes: `tests/daemon_conversation_patch_replay.rs`'s
/// sequence, as (method, Message-ID, its mailbox, extra params).
fn steps() -> Vec<(&'static str, &'static str, &'static str, Value)> {
    vec![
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
        ("sender.block", "", "", json!({"address": "spam@x.com"})),
        (
            "message.move",
            "t2s@x",
            "Junk",
            json!({"destination": "inbox"}),
        ),
        ("message.delete", "t2a@x", "inbox", json!({})),
    ]
}

/// A seeded data root and an `App` on one of its mailboxes, flat or as
/// conversations, over a recording session, loaded, whose daemon promised
/// `capabilities` at the handshake.
struct Fixture {
    app: App,
    log: CallLog,
    queue: crate::daemon::state::EventQueue,
    canonical: std::sync::Arc<crate::daemon::state::CanonicalState>,
    mailbox: String,
    _data: crate::config::test_env::TestDataDir,
    /// Held for the fixture's life, dropped last: the TUI keeps the uid of
    /// each listed row in a process-wide table keyed by account and mailbox
    /// (`queries::remember_mailbox`), so two fixtures at once would fold
    /// their removes against each other's listing.
    _serial: std::sync::MutexGuard<'static, ()>,
}

/// Taken by every [`Fixture`]; see its `_serial`.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl Fixture {
    fn new(mailbox: &str, conversations: bool, capabilities: &[&str]) -> Fixture {
        let serial = SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let data = crate::config::test_env::TestDataDir::new();
        seed();
        let global: GlobalConfig = toml::from_str(CONFIG).expect("the config");
        let account = global.accounts[0].clone();
        let daemon = TestDaemon::with_config(global);
        let (queue, revision, canonical) = daemon.events();
        let log = CallLog::default();
        let mut app = App::default_for_tests();
        app.account_config = account;
        app.mailboxes = build_mailboxes(&app.account_config);
        // The folders a tick's listing adds to the sidebar.
        for folder in ["Later", "Junk"] {
            app.mailboxes.push(MailboxInfo {
                label: folder.to_string(),
                icon: "",
                id: folder.to_string(),
                kind: MailboxKind::Extra,
                server_name: Some(folder.to_string()),
            });
        }
        app.mailbox_counts = vec![0; app.mailboxes.len()];
        app.email_cache = vec![None; app.mailboxes.len()];
        app.active_mailbox = app
            .mailboxes
            .iter()
            .position(|mb| mailbox_key(mb) == mailbox)
            .unwrap_or_else(|| panic!("a mailbox {mailbox} in {:?}", app.mailboxes));
        app.sidebar_index = app.active_mailbox;
        app.session = Some(daemon.recording_session(log.clone()));
        app.apply_bootstrap(&Bootstrap {
            instance_id: INSTANCE.to_string(),
            revision,
            capabilities: capabilities.iter().map(|c| c.to_string()).collect(),
            ..Bootstrap::default()
        });
        app.set_conversation_mode(conversations);
        app.reload_current_mailbox();
        while run_load(&mut app).is_some() {}
        let mut fx = Fixture {
            app,
            log,
            queue,
            canonical,
            mailbox: mailbox.to_string(),
            _data: data,
            _serial: serial,
        };
        fx.pump();
        while run_load(&mut fx.app).is_some() {}
        fx.forget();
        fx
    }

    fn methods(&self) -> Vec<String> {
        self.log
            .lock()
            .expect("the call log")
            .iter()
            .map(|(method, _)| method.clone())
            .collect()
    }

    fn list_reads(&self) -> usize {
        self.methods()
            .iter()
            .filter(|m| LIST_READS.contains(&m.as_str()))
            .count()
    }

    fn forget(&self) {
        self.log.lock().expect("the call log").clear();
    }

    /// Hand every event the daemon queued to the `App`, in revision order,
    /// answering how many were patches, once the account's publisher has
    /// published the patches of every call made so far.
    fn pump(&mut self) -> usize {
        crate::daemon::list_patch::flush(&self.canonical, A);
        let mut patches = 0;
        for (revision, event) in self.queue.drain_all() {
            if event.kind().ends_with(".patch") {
                patches += 1;
            }
            self.app.apply_event(&EventEnvelope {
                instance_id: INSTANCE.to_string(),
                revision: revision.get(),
                kind: event.kind().to_string(),
                payload: event.payload(),
            });
        }
        patches
    }

    /// Run one replayed change through the daemon, as another client would.
    fn act(&mut self, method: &str, mid: &str, mailbox: &str, extra: &Value) {
        let mut params = if mid.is_empty() {
            json!({})
        } else {
            json!({"account": A, "row_id": id_in(mid, mailbox), "settle": false})
        };
        for (k, v) in extra.as_object().expect("an object") {
            params[k] = v.clone();
        }
        let door: &dyn Queries = self.app.session.as_ref().expect("a session");
        door.call(method, params)
            .unwrap_or_else(|e| panic!("{method} {mid} {extra}: {e:#}"));
    }

    /// The list as a fresh read answers it now, expanded as the `App` holds
    /// it, without recording the read.
    fn fresh(&self) -> String {
        let expanded = self
            .app
            .conversation_mode()
            .then(|| self.app.expanded_threads());
        let before = self.log.lock().expect("the call log").len();
        let door: &dyn Queries = self.app.session.as_ref().expect("a session");
        let rows = list_mailbox(door, A, &self.mailbox, expanded.as_deref()).expect("a fresh read");
        self.log.lock().expect("the call log").truncate(before);
        format!("{rows:#?}")
    }

    fn held(&self) -> String {
        format!("{:#?}", self.app.emails.as_ref())
    }

    /// The key of the visible row whose subject is `mid`.
    fn key_of(&self, mid: &str) -> EntryKey {
        self.app
            .visible_emails()
            .find(|e| e.subject == mid)
            .and_then(|e| e.key())
            .unwrap_or_else(|| panic!("a row {mid}"))
    }

    fn cursor_on(&mut self, mid: &str) {
        let at = self
            .app
            .visible_emails()
            .position(|e| e.subject == mid)
            .unwrap_or_else(|| panic!("a row {mid}"));
        self.app.list_index = at;
    }
}

/// Run the oldest queued mailbox load the way `Action::LoadMailbox` does,
/// answering whether it was current, or `None` when none was queued.
fn run_load(app: &mut App) -> Option<bool> {
    let at = app
        .pending_actions
        .iter()
        .position(|a| matches!(a, Action::LoadMailbox { .. }))?;
    let Some(Action::LoadMailbox {
        mailbox_idx,
        generation,
    }) = app.pending_actions.remove(at)
    else {
        unreachable!("the position was a load");
    };
    let mailbox = mailbox_key(&app.mailboxes[mailbox_idx]);
    let expanded = app
        .mailbox_lists_conversations(mailbox_idx)
        .then(|| app.expanded_threads());
    let entries = {
        let door: &dyn Queries = app.session.as_ref().expect("a session");
        list_mailbox(door, A, &mailbox, expanded.as_deref()).expect("the mailbox lists")
    };
    let current = generation == app.mailbox_load_generation;
    app.bg_count += 1;
    handle_bg_result(
        app,
        BgResult::MailboxLoaded {
            account_index: app.active_account,
            mailbox_idx,
            generation,
            entries,
        },
    );
    Some(current)
}

/// Fail with the lines where `held` and `fresh` part, which a whole-list
/// `assert_eq!` cuts off.
fn assert_same(held: &str, fresh: &str, context: &str) {
    if held == fresh {
        return;
    }
    let (h, f): (Vec<&str>, Vec<&str>) = (held.lines().collect(), fresh.lines().collect());
    let head = h.iter().zip(&f).take_while(|(a, b)| a == b).count();
    let tail = h[head..]
        .iter()
        .rev()
        .zip(f[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let from = head.saturating_sub(30);
    panic!(
        "{context}: the held list parts from a fresh read at line {head}\n\
         -- common --\n{}\n-- held --\n{}\n-- fresh --\n{}",
        h[from..head].join("\n"),
        h[head..h.len() - tail].join("\n"),
        f[head..f.len() - tail].join("\n"),
    );
}

fn queued_loads(app: &App) -> usize {
    app.pending_actions
        .iter()
        .filter(|a| matches!(a, Action::LoadMailbox { .. }))
        .count()
}

/// What one replayed step cost the `App`: the list reads it sent and the
/// patches the daemon published for it.
#[derive(Debug, PartialEq)]
struct Cost {
    step: String,
    list_reads: usize,
    patches: usize,
    /// The held list differed from a fresh read after the step, which only
    /// a list whose patches were not promised may.
    stale: bool,
    /// The cursor, the mark or the expansion left its item although the item
    /// is still listed, which again only an unpromised list may.
    lost: Vec<&'static str>,
}

/// Replay [`steps`] over the list `fx` holds, with the cursor on `s3@x`, a
/// mark on `s2@x` and, as conversations, the inbox's second thread expanded.
///
/// After each step the events are handed over and any read they queued is
/// run, and then the held list must equal a fresh read, and the cursor, the
/// mark and the expansion must be where they were.
fn replay(fx: &mut Fixture) -> Vec<Cost> {
    let expanded = if fx.app.conversation_mode() && fx.mailbox == "inbox" {
        fx.cursor_on("t2s@x");
        fx.app.handle_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('l'),
            crossterm::event::KeyModifiers::NONE,
        ));
        let threads = fx.app.expanded_threads();
        assert_eq!(threads.len(), 1, "one thread expanded: {}", fx.held());
        threads.into_iter().next()
    } else {
        None
    };
    let (cursor, mark) = if fx.mailbox == "inbox" {
        ("s3@x", "s2@x")
    } else {
        ("l0@x", "t1a@x")
    };
    fx.cursor_on(cursor);
    let cursor_key = fx.key_of(cursor);
    let mark_key = fx.key_of(mark);
    fx.app.selection.insert(mark_key.clone());
    assert_same(&fx.held(), &fx.fresh(), "the first read");
    fx.forget();
    let promised = if fx.app.conversation_mode() {
        fx.app.patches.conversations
    } else {
        fx.app.patches.list
    };

    let mut costs = Vec::new();
    for (method, mid, mailbox, extra) in steps() {
        let step = format!("{method} {mid} {extra}");
        fx.act(method, mid, mailbox, &extra);
        let patches = fx.pump();
        while run_load(&mut fx.app).is_some() {}
        let list_reads = fx.list_reads();
        fx.forget();
        let (held, fresh) = (fx.held(), fx.fresh());
        if promised {
            assert_same(&held, &fresh, &format!("after {step}"));
        }
        assert_eq!(queued_loads(&fx.app), 0, "after {step}");
        // What left the item it was on while that item is still listed.
        let mut lost = Vec::new();
        let held_keys: Vec<EntryKey> = fx.app.emails.iter().filter_map(|e| e.key()).collect();
        if held_keys.contains(&cursor_key)
            && fx.app.selected_email().and_then(|e| e.key()).as_ref() != Some(&cursor_key)
        {
            lost.push("cursor");
        }
        if held_keys.contains(&mark_key) && !fx.app.selection.contains(&mark_key) {
            lost.push("mark");
        }
        if let Some(thread) = &expanded {
            let listed = fx
                .app
                .emails
                .iter()
                .any(|e| e.header().is_some_and(|h| &h.thread_id == thread));
            if listed && !fx.app.expanded_threads().contains(thread) {
                lost.push("expansion");
            }
        }
        if promised {
            assert_eq!(lost, Vec::<&str>::new(), "after {step}");
        }
        costs.push(Cost {
            step,
            list_reads,
            patches,
            stale: held != fresh,
            lost,
        });
    }
    costs
}

/// The steps whose list reads were not zero.
fn reads(costs: &[Cost]) -> Vec<(&str, usize)> {
    costs
        .iter()
        .filter(|c| c.list_reads > 0)
        .map(|c| (c.step.as_str(), c.list_reads))
        .collect()
}

#[test]
fn list_patches_keep_the_flat_list_a_fresh_read_without_reading_it() {
    for mailbox in ["inbox", "Later"] {
        let mut fx = Fixture::new(mailbox, false, &[LIST_PATCH_COMPLETE]);
        let costs = replay(&mut fx);
        drop(fx);
        assert!(costs.iter().any(|c| c.patches > 0), "{mailbox}: {costs:#?}");
        assert_eq!(reads(&costs), [], "{mailbox}: no list read");
    }
}

#[test]
fn conversation_patches_keep_the_list_a_fresh_read_without_reading_it() {
    for mailbox in ["inbox", "Later"] {
        let mut fx = Fixture::new(mailbox, true, &[CONVERSATION_PATCH_COMPLETE]);
        let costs = replay(&mut fx);
        drop(fx);
        assert!(costs.iter().any(|c| c.patches > 0), "{mailbox}: {costs:#?}");
        assert_eq!(reads(&costs), [], "{mailbox}: no list read");
    }
}

/// A `state.remove` a flat list folds without any promise keeps the cursor
/// and the mark on their messages: a row removed above the cursor used to
/// leave the cursor on its index, one message further down.
#[test]
fn a_folded_remove_keeps_the_cursor_on_its_message() {
    let mut fx = Fixture::new("inbox", false, &[]);
    let costs = replay(&mut fx);
    drop(fx);
    let lost: Vec<_> = costs
        .iter()
        .filter(|c| !c.lost.is_empty())
        .map(|c| (c.step.as_str(), &c.lost))
        .collect();
    assert_eq!(lost, [], "nothing leaves its message");
}

/// A daemon that promised nothing gets the requests it got before T3, and
/// the list is as fresh or as stale as it was: the patches are ignored, a
/// flat list reloads on the invalidates and removes of its mailbox, and a
/// conversation list re-streams on every change of the account.
#[test]
fn without_the_promise_the_requests_are_unchanged() {
    // One fixture at a time: each owns the ambient data root.
    let run = |conversations: bool, capabilities: &[&str]| {
        let mut fx = Fixture::new("inbox", conversations, capabilities);
        let costs = replay(&mut fx);
        costs
            .iter()
            .map(|c| (c.step.clone(), c.list_reads, c.stale, c.lost.clone()))
            .collect::<Vec<_>>()
    };
    let flat = run(false, &[]);
    insta::assert_debug_snapshot!("unpromised_flat_reads", flat);
    let threads = run(true, &[]);
    insta::assert_debug_snapshot!("unpromised_conversation_reads", threads);
    // Each promise is its own list's.
    assert_eq!(run(true, &[LIST_PATCH_COMPLETE]), threads);
    assert_eq!(run(false, &[CONVERSATION_PATCH_COMPLETE]), flat);
}
