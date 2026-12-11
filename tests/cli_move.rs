//! `mp mail move <SELECTOR> <MAILBOX>` (PERSO-235): the CLI side of the TUI's `M`.
//!
//! The command is `mp mail archive` with a destination of the user's choosing, so it
//! is measured against the mutation slice's fixture the same way: no account
//! has credentials and nothing listens on a port, so the settled move refuses
//! with [`fixture::CREDENTIALS_REFUSAL`] before the store is touched, and every
//! refusal that comes before that one (an unknown destination, the mailbox the
//! message is already in, an ambiguous selector, a drafts selector) is reached
//! with no server. The successful row move is asserted on `message.move` with
//! `settle: false`, the TUI's contract, which needs no backend and answers with
//! the selector `mp mail move` prints.
//!
//! There is no pre-daemon oracle to compare against: the command is new, so
//! these are plain assertions over the routed client rather than parity rows.

mod support;

use std::process::Output;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};

use mailypoppins::pending_ops;
use mailypoppins::store::read;

use support::mutation_fixture as fixture;
use support::parity::{mp_no_daemon, socket_path, DaemonFixture, EXIT_UNAVAILABLE};
use support::read_fixture::KICKOFF;

/// Upper bound on any single wait: a connection, a handshake, one call.
const DEADLINE: Duration = Duration::from_secs(20);

/// A seeded root and a daemon serving it, dropped in that order.
struct Slice {
    daemon: DaemonFixture,
    tmp: TempDir,
}

impl Slice {
    fn start() -> Slice {
        Slice::start_with(|_| {})
    }

    /// [`Slice::start`] with `extra` run over the seeded root before the
    /// daemon starts.
    fn start_with(extra: impl FnOnce(&std::path::Path)) -> Slice {
        let tmp = TempDir::new().expect("a temporary move root");
        fixture::seed(tmp.path());
        extra(tmp.path());
        let daemon = DaemonFixture::start(tmp.path());
        Slice { daemon, tmp }
    }

    fn routed(&self, args: &[&str]) -> Output {
        self.daemon.mp_routed(args)
    }

    /// `(mailbox, uid, message_id)` for every row of the first account.
    fn rows(&self) -> Vec<(String, i64, String)> {
        let store = fixture::store(self.tmp.path(), fixture::ACCOUNT);
        let mut rows = Vec::new();
        for mailbox in ["archive", "inbox", "sent", "Team/Reports"] {
            for row in read::list_mailbox(&store, fixture::ACCOUNT, mailbox)
                .unwrap_or_else(|e| panic!("list {mailbox}: {e:#}"))
            {
                rows.push((row.mailbox.clone(), row.uid, row.message_id.clone()));
            }
        }
        rows.sort();
        rows
    }

    async fn connect(&self) -> Connection {
        let mut conn =
            tokio::time::timeout(DEADLINE, Connection::connect(&socket_path(self.tmp.path())))
                .await
                .expect("connect within the deadline")
                .expect("connecting to a live daemon socket succeeds");
        tokio::time::timeout(
            DEADLINE,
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
            ),
        )
        .await
        .expect("initialize within the deadline")
        .expect("a compatible handshake succeeds");
        conn
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).expect("UTF-8 stdout")
}

fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).expect("UTF-8 stderr")
}

/// Assert a failing run exited 1 with `sentence` in its `Error:` line, and
/// printed nothing on stdout.
fn assert_refused(out: &Output, sentence: &str) {
    assert_eq!(out.status.code(), Some(1), "a refusal exits 1: {out:?}");
    assert!(
        stderr(out).contains(&format!("Error: {sentence}")),
        "expected the refusal {sentence:?}, got:\n{}",
        stderr(out)
    );
    assert_eq!(stdout(out), "", "a refusal prints no selector");
}

fn kickoff_in_inbox() -> String {
    fixture::message_selector(fixture::ACCOUNT, "inbox", KICKOFF)
}

/// The destination is resolved the way `--mailbox` resolves a name, and one
/// the account does not have is refused with the mailboxes it does have.
#[test]
fn an_unknown_destination_is_refused_with_the_known_mailboxes() {
    let slice = Slice::start();
    let before = slice.rows();

    let out = slice.routed(&["mail", "move", &kickoff_in_inbox(), "Nowhere"]);
    assert_refused(&out, "'Nowhere' is not a mailbox of alpha (known: ");
    assert!(stderr(&out).contains("inbox"), "{}", stderr(&out));

    // Drafts is not a destination for a received message either.
    let out = slice.routed(&["mail", "move", &kickoff_in_inbox(), "drafts"]);
    assert_refused(&out, "'drafts' is not a mailbox of alpha");

    assert_eq!(slice.rows(), before, "a refused move moves nothing");
}

/// A move into the mailbox the message already sits in is refused, however
/// the user spells that mailbox, before any credential is asked for.
#[test]
fn a_move_into_the_messages_own_mailbox_is_refused() {
    let slice = Slice::start();
    let before = slice.rows();
    let selector = kickoff_in_inbox();
    for spelling in ["inbox", "Inbox", "INBOX"] {
        let out = slice.routed(&["mail", "move", &selector, spelling]);
        assert_refused(&out, &format!("{selector} is already in inbox"));
    }
    assert_eq!(slice.rows(), before);
}

/// The same refusal reaches a caller who addresses the row by `row_id`, as the
/// TUI and the desktop app do: the desktop picker over search results can
/// offer a hit's own mailbox, and that row fails alone with `-32602`.
#[tokio::test]
async fn message_move_by_row_id_into_its_own_mailbox_is_refused() {
    let slice = Slice::start();
    let before = slice.rows();
    let store = fixture::store(slice.tmp.path(), fixture::ACCOUNT);
    let stored = format!("<{KICKOFF}>");
    let row = read::list_mailbox(&store, fixture::ACCOUNT, "inbox")
        .expect("list inbox")
        .into_iter()
        .find(|row| row.message_id == stored)
        .expect("the kickoff row in inbox");
    drop(store);

    let mut conn = slice.connect().await;
    let error = tokio::time::timeout(
        DEADLINE,
        conn.call(
            "message.move",
            json!({
                "account": fixture::ACCOUNT,
                "row_id": row.id,
                "destination": "inbox",
                "settle": false,
            }),
        ),
    )
    .await
    .expect("message.move within the deadline")
    .expect_err("a move into the row's own mailbox is refused");
    let ClientError::Rpc(error) = error else {
        panic!("expected a typed RPC error, got {error:?}");
    };
    assert_eq!(error.code, -32602, "{error:?}");
    assert_eq!(
        error.message,
        format!("{} is already in inbox", kickoff_in_inbox()),
    );
    assert_eq!(slice.rows(), before, "a refused move moves nothing");
}

/// Past every address check, an account with no credentials refuses with the
/// secret store's sentence and the row stays where it was: the same ordering
/// `mp mail archive` keeps.
#[test]
fn a_move_refuses_before_it_touches_the_store_without_credentials() {
    let slice = Slice::start();
    let before = slice.rows();
    let out = slice.routed(&["mail", "move", &kickoff_in_inbox(), "archive"]);
    assert_refused(&out, fixture::CREDENTIALS_REFUSAL);
    assert_eq!(slice.rows(), before);
}

/// A bare message-id held in two mailboxes is ambiguous, and `--mailbox`
/// settles it the way it does for `mp mail archive`.
#[test]
fn mailbox_narrows_an_ambiguous_selector() {
    let slice = Slice::start();
    let out = slice.routed(&["mail", "move", fixture::SHARED, "sent"]);
    assert_refused(&out, "shared@example.com matches 2 messages in alpha");

    let out = slice.routed(&[
        "mail",
        "move",
        "--mailbox",
        "inbox",
        fixture::SHARED,
        "sent",
    ]);
    assert_refused(&out, fixture::CREDENTIALS_REFUSAL);
}

/// `mp mail move` and `mp mail archive` take several selectors before the destination:
/// each refusal is reported against its own selector, every selector is tried,
/// and the run fails naming how many did.
#[test]
fn several_selectors_are_each_tried_and_each_refusal_is_reported() {
    let slice = Slice::start();
    let before = slice.rows();
    let shared_in_inbox = fixture::message_selector(fixture::ACCOUNT, "inbox", fixture::SHARED);
    let selectors = [kickoff_in_inbox(), shared_in_inbox];
    for (args, summary) in [
        (
            vec!["mail", "move", &selectors[0], &selectors[1], "archive"],
            "2 of 2 moves failed",
        ),
        (
            vec!["mail", "archive", &selectors[0], &selectors[1]],
            "2 of 2 archives failed",
        ),
    ] {
        let out = slice.routed(&args);
        assert!(!out.status.success(), "{}", stderr(&out));
        let err = stderr(&out);
        for selector in &selectors {
            assert!(
                err.contains(&format!("{selector}: {}", fixture::CREDENTIALS_REFUSAL)),
                "{err}"
            );
        }
        assert!(err.contains(summary), "{err}");
    }
    assert_eq!(slice.rows(), before, "a refused move moves nothing");
}

/// A second server copy of [`fixture::SHARED`] in archive, on UID 9 beside the
/// seeded one on UID 1: two rows under one Message-ID in one mailbox, as a
/// move that ran twice leaves them (PERSO-236).
fn seed_second_archive_copy(root: &std::path::Path) {
    let copy = support::read_fixture::email(
        "list@example.com",
        "sylvain@example.com",
        "Copied everywhere",
        "Sat, 27 Jun 2026 06:00:00 +0000",
        "one message, two copies in archive\n",
    );
    support::read_fixture::ingest(root, fixture::ACCOUNT, "archive", 9, &copy);
    // Ingest would rebind a second UID of a Message-ID onto the first row, so
    // the copy is ingested under its own id and renamed to the shared one.
    let store = fixture::store(root, fixture::ACCOUNT);
    let renamed = store
        .conn()
        .execute(
            "UPDATE messages SET message_id = ?1 WHERE account = ?2 AND mailbox = 'archive' AND uid = 9",
            [format!("<{}>", fixture::SHARED), fixture::ACCOUNT.to_string()],
        )
        .expect("rename the second copy");
    assert_eq!(renamed, 1);
}

/// Two copies of one Message-ID in one mailbox are refused as ambiguous with
/// two *different* selectors, each ending in its copy's UID, and each of them
/// resolves to its own row (PERSO-239). `--mailbox` cannot tell them apart,
/// so the refusal asks for the selector instead.
#[tokio::test]
async fn two_copies_in_one_mailbox_are_listed_by_uid_and_each_resolves() {
    let slice = Slice::start_with(seed_second_archive_copy);
    let in_archive = fixture::message_selector(fixture::ACCOUNT, "archive", fixture::SHARED);

    let out = slice.routed(&["mail", "move", &in_archive, "inbox"]);
    assert_refused(
        &out,
        "shared@example.com matches 2 messages in alpha; name one by its selector:",
    );
    let listed: Vec<String> = stderr(&out)
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("mp://"))
        .map(str::to_string)
        .collect();
    assert_eq!(
        listed,
        [format!("{in_archive}/1"), format!("{in_archive}/9")],
        "{}",
        stderr(&out)
    );

    // Each listed selector names one row: the CLI gets past the address to the
    // missing credentials, for archive and delete as for move.
    for selector in &listed {
        let out = slice.routed(&["mail", "move", selector, "inbox"]);
        assert_refused(&out, fixture::CREDENTIALS_REFUSAL);
        let out = slice.routed(&["mail", "archive", selector]);
        assert_refused(&out, fixture::CREDENTIALS_REFUSAL);
        let out = slice.routed(&["mail", "delete", selector]);
        assert_refused(&out, fixture::CREDENTIALS_REFUSAL);
    }
    let out = slice.routed(&["mail", "move", &format!("{in_archive}/4"), "inbox"]);
    assert_refused(
        &out,
        "no match for shared@example.com at UID 4 in the received mail index of alpha/archive",
    );

    // And the move takes the copy the selector named: the row on UID 9 leaves
    // archive, the row on UID 1 stays, and the queued server op names UID 9.
    let mut conn = slice.connect().await;
    tokio::time::timeout(
        DEADLINE,
        conn.call(
            "message.move",
            json!({
                "account": fixture::ACCOUNT,
                "selector": listed[1],
                "destination": "inbox",
                "settle": false,
            }),
        ),
    )
    .await
    .expect("message.move within the deadline")
    .unwrap_or_else(|e| panic!("message.move failed: {e:?}"));
    let shared = format!("<{}>", fixture::SHARED);
    let archived: Vec<i64> = slice
        .rows()
        .into_iter()
        .filter(|(mailbox, _, id)| mailbox == "archive" && *id == shared)
        .map(|(_, uid, _)| uid)
        .collect();
    assert_eq!(archived, [1], "the copy on UID 9 moved");
    let store = fixture::store(slice.tmp.path(), fixture::ACCOUNT);
    let owed = pending_ops::queued_ops(&store, fixture::ACCOUNT).expect("read the queue");
    assert!(
        matches!(
            &owed[..],
            [op] if matches!(
                &op.op,
                mailypoppins::ops::ServerOp::Move { copy: Some(copy), .. } if copy.uid == 9
            )
        ),
        "{owed:?}"
    );
}

/// Every command that takes a selector resolves a copy's UID-qualified one
/// the way `mp mail show` does: `mp mail export` asks the daemon twice, once to resolve
/// and once to export, and the second call is phrased in the selector the
/// first answered with, so that answer keeps the UID that names the copy.
/// The fixture's rows carry no raw message, so an export that got past the
/// address goes to the server and stops at the missing credentials.
#[test]
fn each_copys_selector_is_taken_by_show_export_and_save() {
    let slice = Slice::start_with(seed_second_archive_copy);
    let in_archive = fixture::message_selector(fixture::ACCOUNT, "archive", fixture::SHARED);
    for uid in [1, 9] {
        let selector = format!("{in_archive}/{uid}");
        let dest = TempDir::new().expect("an export directory");
        let dir = dest.path().to_str().expect("a UTF-8 path");
        let out = slice.routed(&["mail", "export", &selector, "-o", dir]);
        assert_refused(&out, fixture::CREDENTIALS_REFUSAL);

        // The selector `mp mail show` prints names the copy it showed.
        let shown = slice.routed(&["mail", "show", "--json", &selector]);
        assert_eq!(shown.status.code(), Some(0), "{shown:?}");
        let shown: Value = serde_json::from_slice(&shown.stdout).expect("show --json");
        assert_eq!(shown["selector"], json!(selector), "{shown}");

        // `mp attachment save` resolves the copy, and its refusal names that copy.
        let out = slice.routed(&["attachment", "save", &selector, "-o", dir]);
        assert_refused(&out, &format!("{selector} has no attachments"));
    }
}

/// The selectors of `out`'s stdout that name [`fixture::SHARED`], in the order
/// they print.
fn shared_selectors(out: &Output) -> Vec<String> {
    stdout(out)
        .split_whitespace()
        .map(|word| word.trim_matches(|c| c == '"' || c == ','))
        .filter(|word| word.starts_with("mp://") && word.contains(fixture::SHARED))
        .map(str::to_string)
        .collect()
}

/// The row a printed selector resolves to, through the resolver every
/// received command uses: `(mailbox, uid)`.
fn resolved(slice: &Slice, selector: &str) -> (String, i64) {
    let store = fixture::store(slice.tmp.path(), fixture::ACCOUNT);
    let query = mailypoppins::selector::parse_in(
        selector,
        mailypoppins::selector::Namespace::Received,
        fixture::ACCOUNT,
        None,
    )
    .unwrap_or_else(|e| panic!("{selector} parses: {e:#}"));
    let (row, _) = mailypoppins::selector::resolve_received(&store, &query)
        .unwrap_or_else(|e| panic!("{selector} resolves to one row: {e:#}"));
    (row.mailbox, row.uid)
}

/// A listing of a mailbox that holds two copies of one Message-ID prints each
/// copy under its own UID-qualified selector, which resolves to that copy's
/// row, while a message alone in its mailbox keeps the plain selector
/// (PERSO-244): `mp mail list` as text and as JSON, a page that shows
/// one copy of the two, `mp mail search --local` and `message.thread`.
#[tokio::test]
async fn a_listing_names_each_of_two_copies_by_its_own_selector() {
    let slice = Slice::start_with(seed_second_archive_copy);
    let in_archive = fixture::message_selector(fixture::ACCOUNT, "archive", fixture::SHARED);
    let in_inbox = fixture::message_selector(fixture::ACCOUNT, "inbox", fixture::SHARED);
    let both = [format!("{in_archive}/1"), format!("{in_archive}/9")];
    let sorted = |mut selectors: Vec<String>| {
        selectors.sort();
        selectors
    };

    let text = slice.routed(&["mail", "list", "--mailbox", "archive"]);
    assert!(text.status.success(), "{}", stderr(&text));
    assert_eq!(sorted(shared_selectors(&text)), both, "{}", stdout(&text));
    let json = slice.routed(&["mail", "list", "--mailbox", "archive", "--json"]);
    assert!(json.status.success(), "{}", stderr(&json));
    assert_eq!(sorted(shared_selectors(&json)), both, "{}", stdout(&json));
    for (selector, uid) in both.iter().zip([1, 9]) {
        assert_eq!(resolved(&slice, selector), ("archive".to_string(), uid));
    }

    // A page that shows one copy still names it, since its plain selector
    // names the copy the limit left out too.
    let page = slice.routed(&["mail", "list", "--mailbox", "archive", "-n", "1"]);
    assert!(page.status.success(), "{}", stderr(&page));
    let shown = shared_selectors(&page);
    assert!(
        matches!(&shown[..], [one] if both.contains(one)),
        "{}",
        stdout(&page)
    );

    // The inbox holds the message once, and its line is the canonical one.
    let inbox = slice.routed(&["mail", "list", "--mailbox", "inbox", "--json"]);
    assert!(inbox.status.success(), "{}", stderr(&inbox));
    assert_eq!(shared_selectors(&inbox), std::slice::from_ref(&in_inbox));
    assert_eq!(resolved(&slice, &in_inbox), ("inbox".to_string(), 5));

    let hits = slice.routed(&["mail", "search", "--local", "Copied"]);
    assert!(hits.status.success(), "{}", stderr(&hits));
    assert_eq!(
        sorted(shared_selectors(&hits)),
        [both[0].clone(), both[1].clone(), in_inbox.clone()],
        "{}",
        stdout(&hits)
    );

    let mut conn = slice.connect().await;
    let thread = tokio::time::timeout(
        DEADLINE,
        conn.call(
            "message.thread",
            json!({
                "account": fixture::ACCOUNT,
                "selector": both[0],
                "prefer_mailbox": "archive",
            }),
        ),
    )
    .await
    .expect("message.thread within the deadline")
    .unwrap_or_else(|e| panic!("message.thread failed: {e:?}"));
    let members: Vec<&str> = thread["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("a member array: {thread}"))
        .iter()
        .filter_map(|member| member["selector"].as_str())
        .collect();
    assert_eq!(members, [both[0].as_str()], "{thread}");
}

/// A draft is not a received message, so a drafts selector is refused rather
/// than moved.
#[test]
fn a_drafts_selector_is_refused() {
    let slice = Slice::start();
    let draft = fixture::draft_selector(fixture::ACCOUNT, fixture::VALID_DRAFT);
    let out = slice.routed(&["mail", "move", &draft, "inbox"]);
    assert_refused(
        &out,
        &format!("{draft} names the reserved mailbox `drafts`, which holds local drafts"),
    );
}

/// With nothing listening and auto-start off, the command has no in-process
/// path to fall back on.
#[test]
fn mp_move_needs_a_daemon() {
    let tmp = TempDir::new().expect("a temporary root");
    fixture::seed(tmp.path());
    let out = mp_no_daemon(
        &["mail", "move", &kickoff_in_inbox(), "archive"],
        tmp.path(),
    );
    assert_eq!(out.status.code(), Some(EXIT_UNAVAILABLE), "{out:?}");
}

/// The row move itself, through the method `mp mail move` calls: the row lands in
/// the destination, resolved from a label, and the answer carries the new
/// selector, which is what `mp mail move` hands back.
#[tokio::test]
async fn message_move_lands_the_row_and_answers_the_new_selector() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let moved: Value = tokio::time::timeout(
        DEADLINE,
        conn.call(
            "message.move",
            json!({
                "account": fixture::ACCOUNT,
                "selector": kickoff_in_inbox(),
                "destination": "Archive",
                "settle": false,
            }),
        ),
    )
    .await
    .expect("message.move within the deadline")
    .unwrap_or_else(|e| panic!("message.move failed: {e:?}"));

    // `moved_to.selector` is the canonical selector, the Message-ID without
    // its angle brackets, as every other command prints one (PERSO-210).
    let now = fixture::message_selector(fixture::ACCOUNT, "archive", KICKOFF);
    assert_eq!(moved["selector"], json!(kickoff_in_inbox()));
    assert_eq!(moved["moved_to"]["mailbox"], json!("archive"));
    assert_eq!(moved["moved_to"]["selector"], json!(now));

    // The store keeps the Message-ID with its angle brackets.
    let stored = format!("<{KICKOFF}>");
    let mailboxes_of_kickoff: Vec<String> = slice
        .rows()
        .into_iter()
        .filter(|(_, _, id)| *id == stored)
        .map(|(mailbox, _, _)| mailbox)
        .collect();
    assert_eq!(mailboxes_of_kickoff, ["archive"], "the row moved, once");

    // `settle: false` commits the server move for the drain, `queued`, not
    // `settling` for a caller that never runs it (PERSO-236): a drain leaves
    // a `settling` row alone, so the move would never reach the server.
    let store = fixture::store(slice.tmp.path(), fixture::ACCOUNT);
    let owed = pending_ops::queued_ops(&store, fixture::ACCOUNT).expect("read the queue");
    assert_eq!(
        owed.iter().map(|op| op.kind.as_str()).collect::<Vec<_>>(),
        ["move"],
        "the move is the drain's: {owed:?}"
    );
    drop(store);

    // The selector `mp mail move` hands back resolves, so a caller can chain
    // `mp mail show` or `mp draft reply` on it.
    let shown = slice.routed(&["mail", "show", &now]);
    assert_eq!(shown.status.code(), Some(0), "{shown:?}");

    // And a second move of the same message out of its new mailbox resolves
    // the moved row, then refuses on the missing credentials, not the address.
    let out = slice.routed(&["mail", "move", &now, "inbox"]);
    assert_refused(&out, fixture::CREDENTIALS_REFUSAL);
}
