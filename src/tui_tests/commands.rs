//! The command layer over a real daemon (P5-U6, #0124).
//!
//! Every row here drives `crate::tui::commands` against the in-process
//! dispatcher of [`super::daemon`] over a seeded store, which is what makes it
//! the root crate's test and not `src/tui/commands.rs`'s own since #0126
//! (P5-U10e): a client crate cannot link the daemon it talks to.

use serde_json::{json, Value};

use crate::selector::Selector;
use crate::tui::app::{App, EmailEntry, MessageRef, StatusLevel};
use crate::tui::commands::*;
use crate::tui::events::Awaited;
use crate::tui::queries::Queries;

use super::daemon::TestDaemon;

const ACCOUNT: &str = "alice";

/// A daemon over a fixture data root, reachable as a [`Queries`].
///
/// [`TestDaemon`](super::daemon::TestDaemon) is the shared
/// fixture; what is added here is the seeded account it serves and the
/// tempdir that holds it, which lives as long as the fixture because every
/// path in sight resolves under it.
struct Daemon {
    daemon: TestDaemon,
    _data: crate::config::test_env::TestDataDir,
}

impl Daemon {
    fn new() -> Daemon {
        let data = crate::config::test_env::TestDataDir::new();
        std::fs::create_dir_all(crate::config::account_dir(ACCOUNT)).expect("an account dir");
        drop(crate::store::Store::open(crate::config::store_path(ACCOUNT)).expect("a store"));
        Daemon {
            daemon: TestDaemon::new(&[ACCOUNT]),
            _data: data,
        }
    }
}

impl Queries for Daemon {
    fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.daemon.call(method, params)
    }
}

/// One list row, everything about it derived from `subject`.
fn entry(subject: &str, id: i64, is_invite: bool) -> EmailEntry {
    EmailEntry {
        draft_sync: None,
        msg: Some(MessageRef::new(id)),
        draft_id: None,
        skip: None,
        selector: None,
        from: "Sender <s@example.com>".to_string(),
        to: "me@example.com".to_string(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: subject.to_string(),
        status: "inbox".to_string(),
        date_display: "2026-07-01".to_string(),
        date_sort: "2026-07-01T00:00:00".to_string(),
        has_attachments: false,
        read: false,
        answered: false,
        forwarded: false,
        flagged: false,
        is_invite,
        note: None,
        conv: None,
    }
}

/// One drafts row under the cursor, in the state the file is in.
fn draft_entry(id: &str, status: &str) -> EmailEntry {
    EmailEntry {
        draft_sync: None,
        msg: None,
        draft_id: Some(id.to_string()),
        skip: None,
        selector: None,
        from: String::new(),
        to: "alice@example.com".to_string(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: "Re: Hello".to_string(),
        status: status.to_string(),
        date_display: "2026-07-01".to_string(),
        date_sort: "2026-07-01T00:00:00".to_string(),
        has_attachments: false,
        read: true,
        answered: false,
        forwarded: false,
        flagged: false,
        is_invite: false,
        note: None,
        conv: None,
    }
}

/// An app on `ACCOUNT` whose cursor sits on `id`'s Drafts row.
fn app_on_draft(id: &str, status: &str) -> App {
    let mut app = App::default_for_tests();
    app.account_config.name = ACCOUNT.to_string();
    app.emails = std::sync::Arc::new(vec![draft_entry(id, status)]);
    app.rebuild_visible();
    app
}

/// Write one draft file and index it, handing back its id.
fn a_draft(id: &str) -> String {
    let dir = crate::config::drafts_dir(ACCOUNT);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{id}.md")),
        format!(
            "---\nid: {id}\nfrom: me@example.com\nto: you@example.com\nsubject: Hello\n\
             status: draft\ndate: 2024-01-01T09:00:00+00:00\n---\n\nBody.\n"
        ),
    )
    .unwrap();
    crate::store::drafts::refresh_account(ACCOUNT).unwrap();
    id.to_string()
}

/// The mark that rides on an explicit open (#0110) is a real mutation, not
/// an intent: the store row gains `\Seen` and exactly one `SetRead` op is
/// owed to the server, because `message.set_read` queues the pair (#0039).
/// A second call over the same row is a no-op, so re-opening does not queue
/// a duplicate op.
///
/// It was `actions.rs`'s until P5-U6 moved the mutation here; what is new
/// is the door, and that the row is written by the daemon over an account
/// with no credentials, which only a queueing call can do.
#[test]
fn an_open_marks_the_row_it_resolved_and_queues_one_server_op() {
    let daemon = Daemon::new();
    let store = crate::store::Store::open(crate::config::store_path(ACCOUNT)).unwrap();
    let blobs = crate::store::BlobStore::for_account(ACCOUNT);
    let email = crate::parse::FetchedEmail {
        from: "Sender <s@example.com>".into(),
        to: "me@example.com".into(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: "Unread".into(),
        date: "Mon, 20 Jul 2026 09:00:00 +0000".into(),
        body_text: "Hello.".into(),
        html_body: None,
        has_attachments: false,
        server_has_attachments: None,
        message_id: Some("<inbox-1@example.com>".into()),
        attachments: Vec::new(),
        flags: Default::default(),
        calendar_ics: None,
        event: None,
    };
    let row_id = crate::ingest::ingest_message(
        &store,
        &blobs,
        &crate::ingest::IngestInput {
            account: ACCOUNT,
            mailbox: "inbox",
            uid: 1,
            email: &email,
            raw: None,
        },
    )
    .unwrap()
    .row_id;
    drop(store);

    let mut app = App::default_for_tests();
    app.account_config.name = ACCOUNT.to_string();
    // The cursor sits on a *different* row than the one that was opened,
    // which is what a `Tab` and a `J` coalesced into one batch produce
    // (#0108): the mark must follow the ref it was given, not the cursor.
    app.emails = std::sync::Arc::new(vec![
        entry("Unread", row_id, false),
        entry("Moved onto", row_id + 1, false),
    ]);
    app.visible = vec![0, 1];
    app.list_index = 1;

    let msg = MessageRef::new(row_id);
    assert!(
        mark_open_read(&mut app, &daemon, msg),
        "the open marked nothing"
    );
    assert!(app.emails[0].read, "the opened list row is stale");
    assert!(!app.emails[1].read, "the row under the cursor was marked");

    let store = crate::store::open_store(ACCOUNT).unwrap();
    assert!(crate::store::read::find_by_id(&store, row_id)
        .unwrap()
        .unwrap()
        .is_read());
    let queued = crate::pending_ops::queued_ops(&store, ACCOUNT).unwrap();
    assert_eq!(queued.len(), 1, "expected exactly one owed server op");
    assert_eq!(
        queued[0].op,
        crate::ops::ServerOp::SetRead {
            message_id: "<inbox-1@example.com>".to_string(),
            // The row's own mailbox as the daemon's catalogue spells it
            // (`Catalogue::server_for_key`, #0141), which for an account the
            // server was never listed for and with no mapping is the role
            // verbatim. It is the daemon's spelling since P4-U8 and it
            // addresses the row's mailbox rather than the open one.
            mailbox: "inbox".to_string(),
            read: true,
            // The row's own server copy (PERSO-238).
            copy: crate::ops::ServerCopy::of_row(1, None),
            graph_copy: None,
        }
    );
    drop(store);

    assert!(
        !mark_open_read(&mut app, &daemon, msg),
        "an already-read row re-marked"
    );
    let store = crate::store::open_store(ACCOUNT).unwrap();
    assert_eq!(
        crate::pending_ops::queued_ops(&store, ACCOUNT)
            .unwrap()
            .len(),
        1,
        "re-opening queued a duplicate op"
    );
}

/// The agenda is only rebuilt when a mutation actually touched an invite,
/// which is read off the list rows *before* they are removed.
#[test]
fn only_a_mutation_that_touches_an_invite_asks_for_an_agenda_rebuild() {
    let mut app = App::default_for_tests();
    app.emails = std::sync::Arc::new(vec![entry("Standup", 1, true), entry("Receipt", 2, false)]);

    assert!(any_invite(&app, &[MessageRef::new(1)]));
    assert!(any_invite(&app, &[MessageRef::new(2), MessageRef::new(1)]));
    assert!(!any_invite(&app, &[MessageRef::new(2)]));
    assert!(!any_invite(&app, &[MessageRef::new(404)]));
}

/// Approve and mark-draft flip the file `mp draft approve` /
/// `mp draft unapprove` flip, name the draft by its selector, and leave the file
/// holding the new status.
///
/// "Already approved" is read off the row the user is looking at rather
/// than off the library's return sentence, which the daemon does not carry:
/// the list column and the status line therefore cannot disagree.
#[test]
fn approve_and_mark_draft_flip_the_indexed_status() {
    let daemon = Daemon::new();
    let id = a_draft("one");
    let selector = Selector::for_draft(ACCOUNT, &id);
    let mut app = app_on_draft(&id, "draft");

    status_flip(&mut app, &daemon, Flip::Approve);
    assert_eq!(
        app.status_message.as_deref(),
        Some(&*format!("Approved {selector}"))
    );
    assert!(draft_file_says(&id, "status: approved"));

    // The reload the flip triggers emptied the list (the fixture app has
    // no session to load from), so the cursor is put back by hand, on the
    // row as the flip left it.
    app.emails = std::sync::Arc::new(vec![draft_entry(&id, "approved")]);
    app.rebuild_visible();
    status_flip(&mut app, &daemon, Flip::Approve);
    assert_eq!(
        app.status_message.as_deref(),
        Some(&*format!("Already approved: {selector}"))
    );

    app.emails = std::sync::Arc::new(vec![draft_entry(&id, "approved")]);
    app.rebuild_visible();
    status_flip(&mut app, &daemon, Flip::Demote);
    assert_eq!(
        app.status_message.as_deref(),
        Some(&*format!("Demoted {selector}"))
    );
    assert!(draft_file_says(&id, "status: draft"));
}

/// An illegal transition fails with the daemon's own error text, which is
/// the sentence `mp draft unapprove` prints: a sent email has left the draft
/// pipeline and is not rewritten back into it.
#[test]
fn marking_a_sent_draft_back_to_draft_fails_like_the_cli() {
    let daemon = Daemon::new();
    let id = a_draft("one");
    let dir = crate::config::drafts_dir(ACCOUNT);
    let path = dir.join("one.md");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replace("status: draft", "status: sent")).unwrap();
    crate::store::drafts::refresh_account(ACCOUNT).unwrap();

    let mut app = app_on_draft(&id, "sent");
    status_flip(&mut app, &daemon, Flip::Demote);

    let status = app.status_message.clone().unwrap();
    assert!(
        status.starts_with("Mark-draft failed:")
            && status.contains("Cannot revert a sent email back to draft"),
        "{status}"
    );
}

/// The batch flips every selected draft and counts what it could not do,
/// which is the pre-nuke build's contract: one refusal is one failure, not
/// an abort.
#[test]
fn the_batch_flips_every_selected_draft_and_counts_the_refusals() {
    let daemon = Daemon::new();
    let one = a_draft("one");
    let two = a_draft("two");
    let mut app = App::default_for_tests();
    app.account_config.name = ACCOUNT.to_string();

    status_flip_batch(
        &mut app,
        &daemon,
        &[one.clone(), two.clone()],
        Flip::Approve,
    );
    assert_eq!(app.status_message.as_deref(), Some("Approved 2 drafts"));
    assert!(draft_file_says(&one, "status: approved"));
    assert!(draft_file_says(&two, "status: approved"));

    status_flip_batch(
        &mut app,
        &daemon,
        &[one.clone(), "not-in-the-index".to_string()],
        Flip::Demote,
    );
    assert_eq!(
        app.status_message.as_deref(),
        Some("Marked 1/2 as draft (1 failed)")
    );
    assert!(draft_file_says(&one, "status: draft"));
    assert!(draft_file_says(&two, "status: approved"));
}

// -----------------------------------------------------------------------
// The operations, started here and finished by event (P5-U8)
// -----------------------------------------------------------------------

/// A started operation is remembered by id and counted as background
/// work, and its finished event lands as the `BgResult` its arm posted.
///
/// `calendar.rebuild` is the cheapest real operation the fixture can run:
/// it folds the stored replies onto the stored invitations of an account
/// with neither, so what is pinned is the machinery every sync,
/// send-approved and RSVP arm rides on, not the fold. The finish itself
/// arrives over a socket in a real run (`tests/tui_daemon_recovery.rs`),
/// so here the settled payload is handed to [`settled`] directly.
#[test]
fn a_started_operation_is_remembered_until_its_finish_lands() {
    let daemon = Daemon::new();
    let mut app = App::default_for_tests();

    assert!(start_operation(
        &mut app,
        &daemon,
        "calendar.rebuild",
        json!({"account": ACCOUNT}),
        Awaited::Quick {
            account_index: 0,
            account: ACCOUNT.to_string(),
        },
    ));
    assert_eq!(app.bg_count, 1, "an operation is background work");

    let landed = settled(
        &Awaited::Quick {
            account_index: 0,
            account: ACCOUNT.to_string(),
        },
        &json!({
            "operation_id": "whatever",
            "state": "succeeded",
            "result": {"blocked": false, "outcome": {
                "account": ACCOUNT, "severity": "ok", "saved": 1, "skipped": 2,
                "flags_updated": 0, "pruned": 0, "prunes_deferred": 0, "uid_rebound": 0,
                "uidvalidity_resets": 0, "bodies_truncated": 0, "non_converging": [],
                "failed_mutations": 0, "error": null,
            }},
        }),
    );
    match landed {
        crate::tui::app::BgResult::Fetch { result, .. } => assert_eq!(
            result.expect("a settled pass"),
            "Synced: 1 new, 2 existing",
            "the line the polled answer produced, from the same pure function"
        ),
        other => panic!("a quick pass lands as a Fetch, got {other:?}"),
    }
}

/// A refused operation never starts, and the daemon's own sentence is what
/// the status line says.
///
/// An account with no server configured is refused by `sync.quick` before
/// an operation is created at all, which is the branch a sync over a
/// local-only account takes.
#[test]
fn a_refused_sync_is_the_sentence_the_daemon_gave() {
    let daemon = Daemon::new();
    let mut app = App::default_for_tests();

    assert!(
        !start_operation(
            &mut app,
            &daemon,
            "sync.quick",
            json!({"account": ACCOUNT}),
            Awaited::Quick {
                account_index: 0,
                account: ACCOUNT.to_string(),
            },
        ),
        "an account with no server has nothing to sync"
    );
    let line = app.status_message.clone().expect("a refusal is shown");
    assert!(
        line.contains("configures no server"),
        "the daemon's own refusal, verbatim: {line}"
    );
    assert_eq!(app.bg_count, 0, "nothing started, so nothing is pending");
}

/// The local search pass answers the rows the index holds, addressed by
/// the query rendered back into the grammar `message.search` parses.
///
/// The round trip is what this pins beyond `search::to_query_string`'s own
/// tests: the overlay's AST, rendered, sent, re-parsed daemon-side and run
/// against the FTS index, finds the row a store-backed `search_ast` found.
/// The body travels with the hit, because the overlay renders it from the
/// `fetched` payload rather than from a second read.
#[test]
fn the_local_pass_finds_the_row_the_index_holds() {
    let daemon = Daemon::new();
    let store = crate::store::Store::open(crate::config::store_path(ACCOUNT)).unwrap();
    let blobs = crate::store::BlobStore::for_account(ACCOUNT);
    let email = crate::parse::FetchedEmail {
        from: "Sender <s@example.com>".into(),
        to: "me@example.com".into(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: "Quarterly zolvertrix".into(),
        date: "Mon, 20 Jul 2026 09:00:00 +0000".into(),
        body_text: "The zolvertrix is in the ledger.".into(),
        html_body: None,
        has_attachments: false,
        server_has_attachments: None,
        message_id: Some("<hit-1@example.com>".into()),
        attachments: Vec::new(),
        flags: Default::default(),
        calendar_ics: None,
        event: None,
    };
    crate::ingest::ingest_message(
        &store,
        &blobs,
        &crate::ingest::IngestInput {
            account: ACCOUNT,
            mailbox: "inbox",
            uid: 1,
            email: &email,
            raw: None,
        },
    )
    .unwrap();
    drop(store);

    let query = crate::search::parse("zolvertrix").unwrap();
    let pass = local_search(
        &daemon,
        ACCOUNT,
        &query,
        Some("inbox"),
        50,
        mp_protocol::listing::SearchOrder::Newest,
    );
    assert_eq!(pass.order, Some(mp_protocol::listing::SearchOrder::Newest));
    let hits = pass.hits;
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].entry.subject, "Quarterly zolvertrix");
    assert_eq!(hits[0].source_label, "inbox");
    assert!(
        hits[0].fetched.body_text.contains("zolvertrix"),
        "the hit carries its body: {:?}",
        hits[0].fetched.body_text
    );

    // A query nothing matches is an empty pass, not a failure: the server
    // leg is what answers next either way.
    let miss = crate::search::parse("nothingmatchesthis").unwrap();
    assert!(local_search(
        &daemon,
        ACCOUNT,
        &miss,
        None,
        50,
        mp_protocol::listing::SearchOrder::Newest
    )
    .hits
    .is_empty());
}

/// The three sentences a finished `send.draft` shows, which are the ones
/// the send key has posted since #0037.
///
/// They were built from the engine's own `SendReport` until P6-U2 moved
/// the send behind `send.draft`; they are built from the `SendOutcome` the
/// daemon settles with now, and they may not have been reworded on the
/// way. A send nobody took is an `Err`, because the message is parked in
/// the outbox for a human rather than gone.
#[test]
fn the_send_lines_are_the_ones_the_send_key_has_always_shown() {
    let outcome = |delivered: &[bool]| {
        json!({
            "account": ACCOUNT,
            "selector": null,
            "message_id": "<x@example.com>",
            "status_line": "queued for delivery",
            "recipients": delivered
                .iter()
                .enumerate()
                .map(|(at, ok)| json!({
                    "address": format!("r{at}@example.com"),
                    "role": "To",
                    "delivered": ok,
                    "error": null,
                }))
                .collect::<Vec<_>>(),
            "sent_copy": "pending",
            "settle_error": null,
        })
    };

    assert_eq!(
        sent_line(&outcome(&[true, true])),
        Ok((
            "Sent to 2 recipient(s) [queued for delivery]".to_string(),
            StatusLevel::Success
        ))
    );
    assert_eq!(
        sent_line(&outcome(&[true, false])),
        Ok((
            "Partial: 1/2 succeeded -- failed: r1@example.com [queued for delivery]".to_string(),
            StatusLevel::Success
        ))
    );
    assert_eq!(
        sent_line(&outcome(&[false, false])),
        Err("Failed to send to all 2 recipient(s)".to_string())
    );
}

/// PERSO-330: a send whose recipients the transport never reached waits in
/// the outbox, whose drains send it on their own for a day, so the line it
/// lands on says it is not sent yet, why, and until when, as a warning:
/// neither the green line of a send nor the "Send failed" of a parked one.
#[test]
fn a_send_that_reached_no_server_lands_as_not_sent_yet() {
    let until = 1_790_086_400;
    let reason = "could not connect to smtp.example.com:587: connection refused; nothing was sent";
    let outcome = json!({
        "account": ACCOUNT,
        "selector": null,
        "message_id": "<x@example.com>",
        "status_line": "not sent yet, the outbox retries it (see `mp outbox list`)",
        "recipients": [{
            "address": "r0@example.com",
            "role": "To",
            "delivered": false,
            "error": reason,
            "nothing_sent": true,
        }],
        "sent_copy": "pending",
        "settle_error": null,
        "retry_until": until,
    });
    let mut app = App::default_for_tests();

    crate::tui::bg::handle_bg_result(
        &mut app,
        settled(
            &Awaited::Send {
                account_index: 0,
                drafts: Default::default(),
            },
            &json!({"operation_id": "send-1", "state": "succeeded", "result": outcome}),
        ),
    );

    let said = format!(
        "Not sent yet: {reason}; the outbox retries it on its own, {}",
        mp_client::format::retry_until_phrase(until)
    );
    assert_eq!(app.status_message.as_deref(), Some(said.as_str()));
    let level = &app.status_log.back().expect("the line is logged").level;
    assert_eq!(level, &StatusLevel::Warning);
}

/// The confirmed `cL` / `cS` (PERSO-395) is the daemon's `draft.resolve` on
/// the row's id: keeping the server's text retires the conflict copy, keeping
/// the local text leaves the copy under its own id at its draft's name, and
/// the status line names what stayed and what went, as `mp draft resolve`
/// does. A row no longer in conflict is refused in the daemon's words.
#[test]
fn the_confirmed_resolve_settles_the_conflict_through_the_daemon() {
    let daemon = Daemon::new();
    let dir = crate::config::drafts_dir(ACCOUNT);
    let conflict = |of: &str, copy: &str| {
        let id = a_draft(of);
        let text = std::fs::read_to_string(dir.join(format!("{of}.md"))).unwrap();
        let path = dir.join(format!("{of}.conflict.md"));
        std::fs::write(&path, text.replace("Body.", "Local text.")).unwrap();
        crate::draft::mark_conflict_copy(&path, copy, &id).unwrap();
        crate::store::drafts::refresh_account(ACCOUNT).unwrap();
        id
    };
    let resolve = |app: &mut App, id: &str, keep| {
        let action = crate::tui::app::Action::ResolveConflict {
            id: id.to_string(),
            keep,
        };
        assert!(dispatch(app, &daemon, &action));
        app.status_message.clone().unwrap_or_default()
    };
    let mut app = app_on_draft("copy-1", "draft");

    let one = conflict("one", "copy-1");
    let said = resolve(&mut app, "copy-1", crate::tui::app::ResolveKeep::Server);
    assert_eq!(
        said,
        format!(
            "Kept the server text in {}; {} went to drafts/.retired/",
            Selector::for_draft(ACCOUNT, &one),
            Selector::for_draft(ACCOUNT, "copy-1")
        )
    );
    assert!(!dir.join("one.conflict.md").exists(), "the copy is retired");
    assert!(draft_file_says("one", "Body."), "the draft is untouched");

    let two = conflict("two", "copy-2");
    let said = resolve(&mut app, &two, crate::tui::app::ResolveKeep::Local);
    assert_eq!(
        said,
        format!(
            "Kept the local text in {}; {} went to drafts/.retired/",
            Selector::for_draft(ACCOUNT, "copy-2"),
            Selector::for_draft(ACCOUNT, &two)
        )
    );
    assert!(draft_file_says("two", "copy-2") && draft_file_says("two", "Local text."));
    assert!(!dir.join("two.conflict.md").exists());

    let said = resolve(&mut app, "copy-2", crate::tui::app::ResolveKeep::Server);
    assert!(
        said.starts_with("Resolve failed:") && said.contains("is not in conflict"),
        "{said}"
    );
}

/// The refusal the daemon gives for a draft whose `attachments:` key is
/// written twice, on lines 11 and 12 of its frontmatter (PERSO-359).
const DUPLICATE_KEY: &str =
    "line 12: Failed to parse frontmatter: the key \"attachments\" is written more than once";

/// Write a draft file whose frontmatter does not parse, the key
/// `attachments:` on its lines 11 and 12, and hand back the Drafts row the
/// listing makes of it: a skip, with no `id:` and no draft id.
fn a_broken_draft(stem: &str) -> EmailEntry {
    let dir = crate::config::drafts_dir(ACCOUNT);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{stem}.md"));
    std::fs::write(
        &path,
        "---\nid: broken\nfrom: me@example.com\nto: you@example.com\ncc: \"\"\nbcc: \"\"\n\
         subject: Hello\nstatus: draft\ndate: 2024-01-01T09:00:00+00:00\nsignature: none\n\
         attachments: [a.pdf]\nattachments: [b.pdf]\n---\n\nBody.\n",
    )
    .unwrap();
    crate::tui::app::entry_from_skip(mp_protocol::draft::DraftSkip {
        path: path.display().to_string(),
        error: DUPLICATE_KEY.to_string(),
    })
}

/// An app on `ACCOUNT`'s Drafts mailbox whose cursor sits on the skipped row
/// `entry`.
fn app_on_skip(entry: EmailEntry) -> App {
    let mut app = App::default_for_tests();
    app.account_config.name = ACCOUNT.to_string();
    app.mailboxes = vec![crate::tui::app::MailboxInfo {
        label: "Drafts".to_string(),
        icon: "",
        id: crate::selector::DRAFTS_MAILBOX.to_string(),
        kind: crate::tui::app::MailboxKind::Drafts,
        server_name: None,
    }];
    app.mailbox_counts = vec![1];
    app.email_cache = vec![None];
    app.emails = std::sync::Arc::new(vec![entry]);
    app.rebuild_visible();
    app
}

/// [`app_on_skip`] with a session over the fixture daemon, which is the door
/// the action handlers reach the daemon through.
fn app_on_skip_with_session(entry: EmailEntry) -> App {
    let mut app = app_on_skip(entry);
    app.session = Some(TestDaemon::new(&[ACCOUNT]).session());
    app
}

/// Press the two keys of a chord.
fn chord(app: &mut App, keys: &str) {
    for c in keys.chars() {
        app.handle_key(crossterm::event::KeyEvent::from(
            crossterm::event::KeyCode::Char(c),
        ));
    }
}

/// The status line says `what` failed for the daemon's refusal of the
/// broken draft, and the Activity pane shows that line whole.
fn refused_whole(app: &mut App, what: &str) {
    let status = app.status_message.clone().unwrap_or_default();
    assert!(
        status.starts_with(&format!("{what} failed:")) && status.ends_with(DUPLICATE_KEY),
        "{status}"
    );
    let pane = activity_pane(app);
    assert!(pane.contains(&status), "{pane}");
}

/// A door over the fixture daemon that writes down every method it is asked
/// for, so a test can tell a refusal the daemon gave from a guard that never
/// asked.
struct Logged<'a> {
    daemon: &'a Daemon,
    methods: std::cell::RefCell<Vec<String>>,
}

impl<'a> Logged<'a> {
    fn over(daemon: &'a Daemon) -> Logged<'a> {
        Logged {
            daemon,
            methods: std::cell::RefCell::new(Vec::new()),
        }
    }

    fn asked(&self) -> Vec<String> {
        self.methods.borrow().clone()
    }
}

impl Queries for Logged<'_> {
    fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.methods.borrow_mut().push(method.to_string());
        self.daemon.call(method, params)
    }
}

/// The text of the Activity pane of a full frame, its rows joined and its
/// whitespace collapsed, so a sentence wrapped over several rows reads as one.
fn activity_pane(app: &mut App) -> String {
    const WIDTH: u16 = 160;
    const HEIGHT: u16 = 48;
    let backend = ratatui::backend::TestBackend::new(WIDTH, HEIGHT);
    let mut terminal = ratatui::Terminal::new(backend).expect("a terminal");
    app.terminal_width = WIDTH;
    app.terminal_height = HEIGHT;
    crate::tui::ui::prepare(app);
    app.settle_preview();
    terminal
        .draw(|frame| crate::tui::ui::view(app, frame))
        .expect("a frame");
    let buffer = terminal.backend().buffer().clone();
    let row = |y: u16| -> Vec<String> {
        (0..WIDTH)
            .map(|x| buffer[(x, y)].symbol().to_string())
            .collect()
    };
    let (top, left) = (0..HEIGHT)
        .find_map(|y| {
            let cells = row(y);
            cells
                .windows(9)
                .position(|w| w.concat() == "╭ activit")
                .map(|x| (y, x))
        })
        .expect("the activity card in the frame");
    let cells = row(top);
    let right = (left + 1..WIDTH as usize)
        .find(|&x| cells[x] == "╮")
        .expect("the pane's right corner");
    let mut text = Vec::new();
    for y in top + 1..HEIGHT {
        let cells = row(y);
        if cells[left] == "╰" {
            break;
        }
        text.push(cells[left + 1..right].concat());
    }
    text.join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Approve on a Drafts row whose file does not parse (PERSO-359) asks the
/// daemon, naming the file by its stem, and the Activity pane shows the
/// daemon's refusal whole, its line and its reason, rather than the sentence
/// meant for received mail or a line cut at the pane's edge.
#[test]
fn approve_on_a_draft_that_does_not_parse_shows_the_daemons_refusal_whole() {
    let daemon = Daemon::new();
    let door = Logged::over(&daemon);
    let mut app = app_on_skip(a_broken_draft("broken-draft"));

    status_flip(&mut app, &door, Flip::Approve);

    assert_eq!(door.asked(), ["draft.approve"]);
    refused_whole(&mut app, "Approve");
}

/// Mark-draft on the same row is the same daemon call's other direction and
/// the same refusal.
#[test]
fn mark_draft_on_a_draft_that_does_not_parse_shows_the_daemons_refusal_whole() {
    let daemon = Daemon::new();
    let door = Logged::over(&daemon);
    let mut app = app_on_skip(a_broken_draft("broken-draft"));

    status_flip(&mut app, &door, Flip::Demote);

    assert_eq!(door.asked(), ["draft.demote"]);
    refused_whole(&mut app, "Mark-draft");
}

/// Send on the same row asks the daemon for the file by its stem and says
/// why it will not go, rather than the sentence meant for received mail.
#[test]
fn send_on_a_draft_that_does_not_parse_shows_the_daemons_refusal_whole() {
    let _daemon = Daemon::new();
    let mut app = app_on_skip_with_session(a_broken_draft("broken-draft"));

    crate::tui::actions::send_cursor_draft(&mut app);

    refused_whole(&mut app, "Send");
}

/// `o` on the same row asks the daemon for the attachments the file lists,
/// and says why it cannot read them.
#[test]
fn attachments_on_a_draft_that_does_not_parse_show_the_daemons_refusal_whole() {
    let _daemon = Daemon::new();
    let mut app = app_on_skip_with_session(a_broken_draft("broken-draft"));

    assert_eq!(crate::tui::actions::cursor_attachment_files(&mut app), None);

    refused_whole(&mut app, "Attachments");
}

/// `ta` on the same row asks the daemon before it prompts for a path, so the
/// refusal comes before a path is typed that could not be attached.
#[test]
fn attach_on_a_draft_that_does_not_parse_shows_the_daemons_refusal_whole() {
    let _daemon = Daemon::new();
    let mut app = app_on_skip_with_session(a_broken_draft("broken-draft"));

    chord(&mut app, "ta");

    assert_eq!(app.attach_file_input, None, "no prompt for a path");
    refused_whole(&mut app, "Attach");
}

/// `ce` on the same row asks the daemon instead of doing nothing, and opens
/// no wizard over a file whose recipients cannot be read.
#[test]
fn edit_recipients_on_a_draft_that_does_not_parse_shows_the_daemons_refusal_whole() {
    let _daemon = Daemon::new();
    let mut app = app_on_skip_with_session(a_broken_draft("broken-draft"));

    chord(&mut app, "ce");

    assert!(
        app.pending_actions.is_empty(),
        "no wizard queued: {:?}",
        app.pending_actions
    );
    refused_whole(&mut app, "Edit recipients");
}

/// `tb` on the same row asks the daemon for the draft's HTML instead of
/// doing nothing, and says why there is none.
#[test]
fn open_in_browser_on_a_draft_that_does_not_parse_shows_the_daemons_refusal_whole() {
    let _daemon = Daemon::new();
    let mut app = app_on_skip_with_session(a_broken_draft("broken-draft"));

    chord(&mut app, "tb");

    assert!(
        app.pending_actions.is_empty(),
        "no browser opened: {:?}",
        app.pending_actions
    );
    refused_whole(&mut app, "Draft preview");
}

/// True when the draft file `id` names contains `needle`.
fn draft_file_says(id: &str, needle: &str) -> bool {
    let path = crate::config::drafts_dir(ACCOUNT).join(format!("{id}.md"));
    std::fs::read_to_string(path)
        .map(|text| text.contains(needle))
        .unwrap_or(false)
}
