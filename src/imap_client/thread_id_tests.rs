//! Gmail's thread id as the second threading signal of an IMAP row
//! (PERSO-211): a sync of the fake server of `tests/support/fake_imap.rs`,
//! which is Gmail when a test says so, through the transport, the engine and
//! ingest into a store, and the commands a server that is not Gmail is sent.

use super::fake_imap::{LoginPolicy, RejectingImapServer};
use crate::config::ImapConfig;
use crate::store::{BlobStore, Store};
use crate::sync::engine::{run_sync, SyncRun};
use crate::sync::{Finish, ObservationSink, Stop, StopPoint, SyncBackend, SyncTarget};
use crate::types::MailboxRole;

/// One account's store, and the server it syncs from.
struct Account {
    server: RejectingImapServer,
    _tmp: tempfile::TempDir,
    store: Store,
    blobs: BlobStore,
}

impl Account {
    /// An account on a server that offers `X-GM-EXT-1`.
    fn gmail() -> Account {
        let account = Account::plain();
        account.server.set_gmail(true);
        account
    }

    /// An account on a server that offers no Gmail extension.
    fn plain() -> Account {
        let server = RejectingImapServer::start_with(LoginPolicy::Accept);
        server.set_folders(Vec::new());
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(tmp.path().join("blobs"));
        Account {
            server,
            _tmp: tmp,
            store,
            blobs,
        }
    }

    /// The account's login as `user`: a user of its own per server, so the
    /// session pool, which reads a server's capabilities once per connection,
    /// keeps this server's sessions apart from every other test's.
    fn config(&self, user: &str) -> ImapConfig {
        ImapConfig {
            account: format!("thrid-{}", self.server.port()),
            host: "127.0.0.1".into(),
            port: self.server.port(),
            username: format!("{user}-{}@example.com", self.server.port()),
            password: "thrid".into(),
            accept_invalid_certs: true,
            fetch_concurrency: 1,
            body_fetch_deadline_secs: 0,
        }
    }

    /// Serve `folder` with `messages`, UIDs from 1, each `(id, extra
    /// headers, thread id)`.
    fn hold(&self, folder: &str, messages: &[(&str, &str, Option<u64>)]) {
        self.server.set_mail(
            folder,
            7,
            messages
                .iter()
                .zip(1u32..)
                .map(|((id, headers, _), uid)| (uid, mail(id, headers)))
                .collect(),
        );
        for (id, _, thread) in messages {
            if let Some(thread) = thread {
                self.server.set_thread_id(&mid(id), *thread);
            }
        }
    }

    /// One full pass over `targets`, as the user `user`.
    fn sync_as(&self, user: &str, targets: &[SyncTarget]) {
        self.sync_until(user, targets, None);
    }

    /// One full pass over `targets`, as the user `user`, that stops where
    /// `stop` says.
    fn sync_until(&self, user: &str, targets: &[SyncTarget], stop: Option<&Stop>) {
        self.pass(user, targets, usize::MAX, stop);
    }

    /// One pass over the inbox that downloads its newest `limit` messages.
    fn sync_newest(&self, limit: usize) {
        self.pass("thrid", &[inbox()], limit, None);
    }

    fn pass(&self, user: &str, targets: &[SyncTarget], limit: usize, stop: Option<&Stop>) {
        futures::executor::block_on(run_sync(
            &mut super::store_sync::ImapBackend::new(&self.config(user)),
            &SyncRun {
                store: &self.store,
                blobs: &self.blobs,
                account: "acct",
                targets,
                limit,
                dry_run: false,
                stop,
                observations: &ObservationSink::default(),
            },
            &mut crate::timing::TimingSpan::new("test"),
        ))
        .expect("the pass ran");
    }

    /// The two ends of a pass over the inbox with nothing new in it, as the
    /// transport runs them: the listing, then `between`, then the work the
    /// backend does once the engine has closed the mailbox.
    fn list_then_finish(&self, between: impl FnOnce()) {
        let config = self.config("thrid");
        let targets = [inbox()];
        let mut backend = super::store_sync::ImapBackend::new(&config);
        let known =
            super::store_sync::ImapBackend::known(&self.store, "acct", &targets[0]).unwrap();
        futures::executor::block_on(async {
            let listed = backend
                .list_targets(&targets, usize::MAX, vec![known], None)
                .await;
            assert!(listed[0].is_ok(), "the inbox listed");
            between();
            backend
                .finish_target(
                    0,
                    &Finish {
                        store: &self.store,
                        blobs: &self.blobs,
                        account: "acct",
                        target: &targets[0],
                        stopped: false,
                    },
                )
                .await;
        });
    }

    /// One full pass over the inbox.
    fn sync(&self) {
        self.sync_as("thrid", &[inbox()]);
    }

    /// `(thread_id, conversation_id)` of the row of `id` in `mailbox`.
    fn row(&self, mailbox: &str, id: &str) -> (String, Option<String>) {
        self.store
            .conn()
            .query_row(
                "SELECT thread_id, conversation_id FROM messages
                 WHERE account = 'acct' AND mailbox = ?1 AND message_id = ?2",
                (mailbox, mid(id)),
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap_or_else(|e| panic!("the row of {id} in {mailbox}: {e}"))
    }

    /// The conversation id the inbox row on `uid` holds.
    fn conversation_on(&self, uid: u32) -> Option<String> {
        self.store
            .conn()
            .query_row(
                "SELECT conversation_id FROM messages
                 WHERE account = 'acct' AND mailbox = 'inbox' AND uid = ?1",
                [uid],
                |row| row.get(0),
            )
            .unwrap_or_else(|e| panic!("the row on UID {uid}: {e}"))
    }

    /// The thread the inbox row of `id` is in.
    fn thread(&self, id: &str) -> String {
        self.row("inbox", id).0
    }

    /// The conversation id the inbox row of `id` holds.
    fn conversation(&self, id: &str) -> Option<String> {
        self.row("inbox", id).1
    }

    /// The commands the server was sent that name `X-GM-THRID`.
    fn thread_id_commands(&self) -> Vec<String> {
        self.server
            .commands()
            .into_iter()
            .filter(|command| command.contains("X-GM-THRID"))
            .collect()
    }

    /// The commands of the re-thread among them, which ask for no bytes.
    fn rethread_commands(&self) -> Vec<String> {
        self.thread_id_commands()
            .into_iter()
            .filter(|command| command.ends_with(" (UID X-GM-THRID)"))
            .collect()
    }

    /// An account whose inbox holds `messages`, stored by a build that asked
    /// for no thread id, on a server found to be Gmail since.
    fn stored_before(messages: &[(&str, &str, Option<u64>)]) -> Account {
        let account = Account::plain();
        account.hold("INBOX", messages);
        account.sync_as("before", &[inbox()]);
        account.server.set_gmail(true);
        account
    }
}

fn inbox() -> SyncTarget {
    SyncTarget::new(MailboxRole::Inbox, "INBOX")
}

fn mid(id: &str) -> String {
    format!("<{id}@example.com>")
}

/// A message whose Message-ID is `<id@example.com>`, with `headers` (each
/// ending in CRLF) among its own.
fn mail(id: &str, headers: &str) -> Vec<u8> {
    format!(
        "Message-ID: <{id}@example.com>\r\n{headers}From: ada@example.org\r\n\
         To: bob@example.org\r\nSubject: about {id}\r\n\
         Date: Thu, 7 Aug 2025 10:00:00 +0000\r\n\r\nthe body of {id}\r\n"
    )
    .into_bytes()
}

/// Two messages whose headers link them to nothing and that Gmail files in
/// one thread are one conversation, and a third of another Gmail thread stays
/// out of it. The id is stored as Gmail states it, in decimal.
#[test]
fn messages_of_one_gmail_thread_are_one_conversation_and_another_thread_stays_apart() {
    let account = Account::gmail();
    account.hold(
        "INBOX",
        &[
            ("one", "", Some(1_278_455_344_230_334_865)),
            ("two", "", Some(1_278_455_344_230_334_865)),
            ("other", "", Some(42)),
        ],
    );
    account.sync();

    assert_eq!(account.thread("two"), account.thread("one"));
    assert_ne!(account.thread("other"), account.thread("one"));
    assert_eq!(
        account.conversation("one").as_deref(),
        Some("1278455344230334865")
    );
    assert_eq!(
        account.conversation("two").as_deref(),
        Some("1278455344230334865")
    );
    assert_eq!(account.conversation("other").as_deref(), Some("42"));
}

/// The headers win where they and Gmail disagree, as they do on a Graph row:
/// a reply whose `In-Reply-To` names a stored message joins that message's
/// thread though Gmail files it with another.
#[test]
fn the_headers_beat_the_gmail_thread_id() {
    let account = Account::gmail();
    account.hold(
        "INBOX",
        &[
            ("parent", "", Some(1)),
            ("stranger", "", Some(2)),
            (
                "reply",
                "In-Reply-To: <parent@example.com>\r\nReferences: <parent@example.com>\r\n",
                Some(2),
            ),
        ],
    );
    account.sync();

    assert_eq!(account.thread("reply"), account.thread("parent"));
    assert_ne!(account.thread("reply"), account.thread("stranger"));
    assert_eq!(account.conversation("reply").as_deref(), Some("2"));
}

/// A reply stored first roots its own thread, its parent not being there;
/// the parent that arrives later, whose own headers name nothing stored,
/// joins it by the Gmail thread they share. On headers alone the parent
/// rooted a second thread and the two never met.
#[test]
fn a_parent_stored_after_its_reply_joins_it_by_the_gmail_thread_id() {
    let account = Account::gmail();
    account.hold(
        "INBOX",
        &[(
            "reply",
            "In-Reply-To: <parent@example.com>\r\nReferences: <parent@example.com>\r\n",
            Some(77),
        )],
    );
    account.sync();

    account.server.set_thread_id(&mid("parent"), 77);
    account.server.deliver(
        "INBOX",
        mail("parent", "In-Reply-To: <never-stored@example.com>\r\n"),
    );
    account.sync();

    assert_eq!(account.thread("parent"), account.thread("reply"));
    assert_eq!(account.conversation("parent").as_deref(), Some("77"));
}

/// The defensive case: Google's documentation shows `X-GM-THRID` in every
/// answer to a `FETCH` that asks for it, and nothing says a message can lack
/// one. Should a Gmail server answer a message's bytes without the
/// attribute all the same, the row holds the empty string, "asked, and the
/// server named none", and threads by its headers alone, its parent's
/// thread or one of its own.
#[test]
fn a_message_gmail_names_no_thread_for_threads_by_its_headers_alone() {
    let account = Account::gmail();
    account.hold(
        "INBOX",
        &[
            ("parent", "", Some(5)),
            ("reply", "In-Reply-To: <parent@example.com>\r\n", None),
            ("alone", "", None),
        ],
    );
    account.sync();

    assert_eq!(account.conversation("reply").as_deref(), Some(""));
    assert_eq!(account.conversation("alone").as_deref(), Some(""));
    assert_eq!(account.thread("reply"), account.thread("parent"));
    assert_eq!(account.thread("alone"), mid("alone"));
    assert_ne!(account.thread("alone"), account.thread("parent"));
}

/// Gmail lists one message in several folders, All Mail beside the Inbox and
/// beside Sent, and a pass reaches the Inbox first: the reply is stored
/// before either listing of the parent it answers. Gmail files the parent in
/// the reply's own thread, so every listing of both lands in one thread. On
/// headers alone the Inbox reply rooted a thread, the parent's listings a
/// second one, and the reply's All Mail listing joined the parent's: one
/// message in two conversations.
///
/// A reply whose headers name a parent Gmail files in another thread is
/// covered by the merge the next test pins.
#[test]
fn the_listings_of_a_reply_and_of_a_parent_in_its_gmail_thread_are_one_thread() {
    let account = Account::gmail();
    let reply = (
        "reply",
        "In-Reply-To: <parent@example.com>\r\nReferences: <parent@example.com>\r\n",
        Some(9),
    );
    account.hold("INBOX", &[reply]);
    account.hold("[Gmail]/All Mail", &[("parent", "", Some(9)), reply]);
    account.hold("[Gmail]/Sent Mail", &[("parent", "", Some(9))]);
    account.sync_as(
        "thrid",
        &[
            inbox(),
            SyncTarget::new(MailboxRole::Archive, "[Gmail]/All Mail"),
            SyncTarget::new(MailboxRole::Sent, "[Gmail]/Sent Mail"),
        ],
    );

    let thread = account.thread("reply");
    for (mailbox, id) in [
        ("archive", "parent"),
        ("archive", "reply"),
        ("sent", "parent"),
    ] {
        assert_eq!(
            account.row(mailbox, id),
            (thread.clone(), Some("9".to_string())),
            "{id} in {mailbox}"
        );
    }
}

/// PERSO-363: a reply whose headers name a parent Gmail files in a thread
/// of its own, listed in the Inbox and in All Mail, the parent in All Mail
/// only. Whichever folder a pass reaches first, every listing of both lands
/// in one thread: a listing stored before the parent roots the reply's
/// thread by its Gmail id, and the listing stored after it, which follows
/// the headers, takes that thread along into the parent's.
#[test]
fn a_reply_gmail_files_apart_from_its_parent_is_one_thread_in_either_folder_order() {
    let all_mail = || SyncTarget::new(MailboxRole::Archive, "[Gmail]/All Mail");
    for inbox_first in [true, false] {
        let account = Account::gmail();
        let reply = (
            "reply",
            "In-Reply-To: <parent@example.com>\r\nReferences: <parent@example.com>\r\n",
            Some(20),
        );
        account.hold("INBOX", &[reply]);
        account.hold("[Gmail]/All Mail", &[("parent", "", Some(10)), reply]);
        let targets = if inbox_first {
            [inbox(), all_mail()]
        } else {
            [all_mail(), inbox()]
        };
        account.sync_as("thrid", &targets);

        let thread = account.row("archive", "parent").0;
        for (mailbox, id) in [("inbox", "reply"), ("archive", "reply")] {
            assert_eq!(
                account.row(mailbox, id).0,
                thread,
                "{id} in {mailbox}, inbox first: {inbox_first}"
            );
        }
        assert_eq!(account.conversation("reply").as_deref(), Some("20"));
    }
}

/// PERSO-363, the reply listed before its parent in All Mail: with the Inbox
/// first, both listings of the reply are stored before the parent, and the
/// parent's arrival gathers them into its thread; with All Mail first, the
/// parent's arrival gathers the All Mail listing and the Inbox listing
/// follows the headers.
#[test]
fn a_reply_listed_before_its_parent_is_one_thread_in_either_folder_order() {
    let all_mail = || SyncTarget::new(MailboxRole::Archive, "[Gmail]/All Mail");
    for inbox_first in [true, false] {
        let account = Account::gmail();
        let reply = (
            "reply",
            "In-Reply-To: <parent@example.com>\r\nReferences: <parent@example.com>\r\n",
            Some(20),
        );
        account.hold("INBOX", &[reply]);
        account.hold("[Gmail]/All Mail", &[reply, ("parent", "", Some(10))]);
        let targets = if inbox_first {
            [inbox(), all_mail()]
        } else {
            [all_mail(), inbox()]
        };
        account.sync_as("thrid", &targets);

        let thread = account.row("archive", "parent").0;
        for (mailbox, id) in [("inbox", "reply"), ("archive", "reply")] {
            assert_eq!(
                account.row(mailbox, id).0,
                thread,
                "{id} in {mailbox}, inbox first: {inbox_first}"
            );
        }
    }
}

/// The rows a build that asked for no thread id stored are given theirs
/// once, by the first pass that finds the server is Gmail, and re-threaded:
/// the parent that rooted its own thread joins the reply stored before it.
/// The pass after it has nothing left to ask.
#[test]
fn rows_stored_without_a_thread_id_are_rethreaded_once() {
    let account = Account::plain();
    account.hold(
        "INBOX",
        &[
            (
                "reply",
                "In-Reply-To: <never-stored@example.com>\r\n",
                Some(9),
            ),
            ("parent", "", Some(9)),
            ("other", "", Some(8)),
            ("unnamed", "", None),
        ],
    );
    // The older build: the server's Gmail extension is not looked at.
    account.sync_as("before", &[inbox()]);
    assert_ne!(account.thread("parent"), account.thread("reply"));
    assert_eq!(account.conversation("parent"), None);
    assert!(account.thread_id_commands().is_empty());

    account.server.set_gmail(true);
    account.sync();
    assert_eq!(account.thread("parent"), account.thread("reply"));
    assert_ne!(account.thread("other"), account.thread("reply"));
    assert_eq!(account.conversation("reply").as_deref(), Some("9"));
    assert_eq!(account.conversation("parent").as_deref(), Some("9"));
    assert_eq!(account.conversation("other").as_deref(), Some("8"));
    assert_eq!(account.conversation("unnamed").as_deref(), Some(""));
    let asked = account.thread_id_commands();
    assert_eq!(asked, vec!["UID FETCH 1:4 (UID X-GM-THRID)".to_string()]);

    account.sync();
    assert_eq!(account.thread_id_commands(), asked, "asked once");
}

/// The re-thread asks about the rows that owe it and no other: a row that
/// holds an answer already, the empty one included, is not named.
#[test]
fn the_rethread_names_only_the_rows_stored_without_a_thread_id() {
    let account = Account::plain();
    account.hold(
        "INBOX",
        &[
            ("one", "", Some(3)),
            ("two", "", Some(3)),
            ("three", "", Some(3)),
        ],
    );
    account.sync_as("before", &[inbox()]);
    account
        .store
        .conn()
        .execute(
            "UPDATE messages SET conversation_id = '' WHERE message_id = ?1",
            [mid("two")],
        )
        .unwrap();

    account.server.set_gmail(true);
    account.sync();
    assert_eq!(
        account.thread_id_commands(),
        vec!["UID FETCH 1,3 (UID X-GM-THRID)".to_string()]
    );
    assert_eq!(account.thread("three"), account.thread("one"));
    assert_eq!(account.conversation("two").as_deref(), Some(""));
    assert_eq!(account.thread("two"), mid("two"));
}

/// Two copies of one Message-ID in one mailbox are two rows, and Gmail may
/// file them in two threads. The re-thread gives each row the id the server
/// answered for its own UID, as a pass that downloads the two copies does.
/// Matched by Message-ID, both rows took the id of whichever copy the answer
/// named last.
#[test]
fn the_rethread_gives_each_copy_of_one_message_id_its_own_thread_id() {
    let twins = |account: &Account| {
        account.server.set_mail(
            "INBOX",
            7,
            vec![(1, mail("twin", "")), (2, mail("twin", ""))],
        );
        account.server.set_thread_id_of("INBOX", 1, 10);
        account.server.set_thread_id_of("INBOX", 2, 20);
    };
    let fresh = Account::gmail();
    twins(&fresh);
    fresh.sync();
    let downloaded = (fresh.conversation_on(1), fresh.conversation_on(2));
    assert_eq!(downloaded, (Some("10".into()), Some("20".into())));

    let account = Account::plain();
    twins(&account);
    account.sync_as("before", &[inbox()]);
    assert_eq!(
        (account.conversation_on(1), account.conversation_on(2)),
        (None, None)
    );
    account.server.set_gmail(true);
    account.sync();
    assert_eq!(
        (account.conversation_on(1), account.conversation_on(2)),
        downloaded
    );
}

/// A mailbox the server renumbered is downloaded again, and each stored row
/// is bound to its message's new UID. Rows a build that asked for no thread
/// id stored still owe the re-thread when that happens on the first pass
/// that finds the server is Gmail: the download leaves their conversation
/// unasked, so the pass's own re-thread visits them, and the parent joins
/// the reply stored before it. Written by the download, the id took both
/// rows out of the rows owed a look while each kept its old thread.
#[test]
fn rows_rebound_by_a_gmail_download_still_owe_the_rethread() {
    let account = Account::plain();
    let messages = [
        (
            "reply",
            "In-Reply-To: <never-stored@example.com>\r\n",
            Some(9),
        ),
        ("parent", "", Some(9)),
    ];
    account.hold("INBOX", &messages);
    account.sync_as("before", &[inbox()]);
    assert_ne!(account.thread("parent"), account.thread("reply"));

    // The server renumbers the mailbox: the same messages, a new UIDVALIDITY.
    account.server.set_gmail(true);
    account.server.set_mail(
        "INBOX",
        8,
        vec![(11, mail("reply", messages[0].1)), (12, mail("parent", ""))],
    );
    account.sync();

    assert_eq!(
        account.thread_id_commands().last().map(String::as_str),
        Some("UID FETCH 11:12 (UID X-GM-THRID)")
    );
    assert_eq!(account.conversation("reply").as_deref(), Some("9"));
    assert_eq!(account.conversation("parent").as_deref(), Some("9"));
    assert_eq!(account.thread("parent"), account.thread("reply"));
}

/// The reply and the parent Gmail files in thread 9, which threads only by
/// that id, and a message of another thread.
const OWED: [(&str, &str, Option<u64>); 3] = [
    (
        "reply",
        "In-Reply-To: <never-stored@example.com>\r\n",
        Some(9),
    ),
    ("parent", "", Some(9)),
    ("other", "", Some(8)),
];

/// The re-thread names a thousand rows a command, so neither the command's
/// length nor the answer held in memory grows with the mailbox, and what the
/// commands answer is one re-thread: the first row and the last, a command
/// apart, land in the Gmail thread they share.
#[test]
fn the_rethread_asks_a_thousand_rows_a_command() {
    let ids: Vec<String> = (1..=1001).map(|n| format!("m{n}")).collect();
    let messages: Vec<(&str, &str, Option<u64>)> =
        ids.iter().map(|id| (id.as_str(), "", None)).collect();
    let account = Account::stored_before(&messages);
    account.server.set_thread_id(&mid("m1"), 5);
    account.server.set_thread_id(&mid("m1001"), 5);
    account.sync();

    assert_eq!(
        account.rethread_commands(),
        vec![
            "UID FETCH 1:1000 (UID X-GM-THRID)".to_string(),
            "UID FETCH 1001 (UID X-GM-THRID)".to_string(),
        ]
    );
    assert_eq!(account.conversation("m1001").as_deref(), Some("5"));
    assert_eq!(account.thread("m1001"), account.thread("m1"));
    assert_eq!(account.conversation("m500").as_deref(), Some(""));
}

/// A re-thread command the server refuses ends the re-thread of its mailbox
/// with nothing written: the rows the commands before it were answered for
/// stay owed like the rest, and the next pass asks about all of them again.
/// Settled from the answers that did come, every row the refused command
/// named would hold the empty string for good, although Gmail names a
/// thread for it.
#[test]
fn a_refused_rethread_command_writes_nothing_and_the_next_pass_asks_again() {
    let ids: Vec<String> = (1..=1001).map(|n| format!("m{n}")).collect();
    let messages: Vec<(&str, &str, Option<u64>)> =
        ids.iter().map(|id| (id.as_str(), "", None)).collect();
    let account = Account::stored_before(&messages);
    for id in ["m1", "m2", "m1000", "m1001"] {
        account.server.set_thread_id(&mid(id), 5);
    }
    // The second command, of UID 1001 alone, is the one refused.
    account
        .server
        .refuse_thread_ids_of(Some((1001, "NO [UNAVAILABLE] Temporary failure")));
    account.sync();

    let commands = vec![
        "UID FETCH 1:1000 (UID X-GM-THRID)".to_string(),
        "UID FETCH 1001 (UID X-GM-THRID)".to_string(),
    ];
    assert_eq!(account.rethread_commands(), commands);
    let owed: i64 = account
        .store
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE conversation_id IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(owed, 1001, "no row was written, answered or not");
    assert_ne!(account.thread("m2"), account.thread("m1"));

    account.server.refuse_thread_ids_of(None);
    account.sync();
    assert_eq!(
        account.rethread_commands(),
        [commands.clone(), commands].concat(),
        "both commands asked again"
    );
    for id in ["m1", "m2", "m1000", "m1001"] {
        assert_eq!(account.conversation(id).as_deref(), Some("5"), "{id}");
        assert_eq!(account.thread(id), account.thread("m1"), "{id}");
    }
    assert_eq!(account.conversation("m500").as_deref(), Some(""));
}

/// A row parked on its `-id` move sentinel has no UID the server could be
/// asked about it by, so the re-thread leaves it out: the rows of its
/// mailbox that sit on a server UID are asked about and re-threaded, the
/// command names none but theirs, and the parked row stays owed for the pass
/// that binds it. Taken for a candidate, its negative UID fails the reading
/// of the candidates, and no row of the mailbox is re-threaded for as long
/// as it waits there.
#[test]
fn a_row_parked_on_its_move_sentinel_is_left_out_of_the_rethread() {
    let account = Account::stored_before(&[
        OWED[0],
        OWED[1],
        // A local move took this one to the inbox, where the server does not
        // list it yet.
        ("moved", "", Some(9)),
    ]);
    account.server.set_mail(
        "INBOX",
        7,
        vec![(1, mail("reply", OWED[0].1)), (2, mail("parent", ""))],
    );
    let parked = account
        .store
        .conn()
        .execute(
            "UPDATE messages SET uid = -id WHERE message_id = ?1",
            [mid("moved")],
        )
        .unwrap();
    assert_eq!(parked, 1);
    account.sync();

    assert_eq!(
        account.rethread_commands(),
        vec!["UID FETCH 1:2 (UID X-GM-THRID)".to_string()]
    );
    assert_eq!(account.conversation("reply").as_deref(), Some("9"));
    assert_eq!(account.conversation("parent").as_deref(), Some("9"));
    assert_eq!(account.thread("parent"), account.thread("reply"));
    let (uid, conversation): (i64, Option<String>) = account
        .store
        .conn()
        .query_row(
            "SELECT uid, conversation_id FROM messages WHERE message_id = ?1",
            [mid("moved")],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert!(uid < 0, "still parked, on {uid}");
    assert_eq!(conversation, None, "and owed until it is bound");
}

/// A pass the user stopped does what is local and leaves its network work:
/// the mailbox it stopped in is asked for no thread id, and the rows stay
/// owed to the next pass, which asks.
#[test]
fn a_stopped_pass_leaves_the_rethread_to_the_next_one() {
    let account = Account::stored_before(&OWED);
    account.server.set_thread_id(&mid("new"), 3);
    account.server.deliver("INBOX", mail("new", ""));
    let stop = Stop::new(|point| point == StopPoint::Chunk);
    account.sync_until("thrid", &[inbox()], Some(&stop));

    assert_eq!(account.conversation("new").as_deref(), Some("3"));
    assert!(account.rethread_commands().is_empty(), "stopped");
    assert_eq!(account.conversation("parent"), None, "still owed");

    account.sync();
    assert_eq!(
        account.rethread_commands(),
        vec!["UID FETCH 1:3 (UID X-GM-THRID)".to_string()]
    );
    assert_eq!(account.thread("parent"), account.thread("reply"));
}

/// A mailbox the server renumbers between the pass's listing and its
/// re-thread is asked nothing: the UIDs the rows are on now name other
/// messages, whose thread ids would be written on them. The rows stay owed.
#[test]
fn a_mailbox_renumbered_since_its_listing_is_not_rethreaded() {
    let account = Account::stored_before(&OWED);
    account.list_then_finish(|| {
        account.server.set_mail(
            "INBOX",
            8,
            vec![(1, mail("stranger", "")), (2, mail("stranger-too", ""))],
        );
        account.server.set_thread_id(&mid("stranger"), 66);
        account.server.set_thread_id(&mid("stranger-too"), 66);
    });

    assert!(account.rethread_commands().is_empty());
    for id in ["reply", "parent", "other"] {
        assert_eq!(account.conversation(id), None, "{id} stays owed");
    }
    assert_ne!(account.thread("parent"), account.thread("reply"));
}

/// A row whose UID the server holds no more when the re-thread asks, a
/// message another client took away since the listing, is settled with the
/// empty string like a row Gmail names no thread for, so the next pass does
/// not ask about it again; the rows the server answered are re-threaded.
#[test]
fn a_row_whose_uid_the_server_dropped_is_settled_by_the_rethread() {
    let account = Account::stored_before(&OWED);
    account.list_then_finish(|| {
        account.server.set_mail(
            "INBOX",
            7,
            vec![(1, mail("reply", OWED[0].1)), (2, mail("parent", ""))],
        );
    });

    assert_eq!(
        account.rethread_commands(),
        vec!["UID FETCH 1:3 (UID X-GM-THRID)".to_string()]
    );
    assert_eq!(account.conversation("other").as_deref(), Some(""));
    assert_eq!(account.thread("parent"), account.thread("reply"));

    account.list_then_finish(|| {});
    assert_eq!(account.rethread_commands().len(), 1, "asked once");
}

/// The re-thread asks only on a connection that offered the extension
/// itself. A connection that logged in before the server offered it, or
/// whose `CAPABILITY` could not be read, is one of the pool's like any
/// other, while the account's record says Gmail from a later connection: on
/// it the rows are asked nothing and stay owed.
#[test]
fn the_rethread_asks_nothing_on_a_connection_that_did_not_offer_the_extension() {
    let account = Account::plain();
    account.hold("INBOX", &OWED);
    account.sync_as("before", &[inbox()]);
    let config = account.config("thrid");
    futures::executor::block_on(async {
        let unoffered = super::pool::checkout(&config).await.unwrap();
        account.server.set_gmail(true);
        let offered = super::pool::checkout(&config).await.unwrap();
        assert!(super::is_gmail(&config), "the later connection reported");
        // The pool hands out the session returned last.
        drop(offered);
        drop(unoffered);
    });
    account.sync();

    assert!(account.thread_id_commands().is_empty());
    for id in ["reply", "parent", "other"] {
        assert_eq!(account.conversation(id), None, "{id} stays owed");
    }
}

/// A pass over a renumbered mailbox that downloads only its newest messages
/// leaves an older row on the UID it had under the old numbering, which the
/// new one does not hold. The re-thread asks by that UID, gets no answer and
/// settles the row with the empty string. The pass that later downloads the
/// row's message under its new UID, with the thread id Gmail names for it,
/// makes the row owed again, so its own re-thread puts it in the thread of
/// the Gmail thread it shares. Kept settled, the row took the id from the
/// download and stayed in its old thread, with no pass left to visit it.
#[test]
fn a_row_settled_on_a_stale_uid_is_rethreaded_once_its_message_is_downloaded() {
    let reply = mail("reply", "In-Reply-To: <never-stored@example.com>\r\n");
    let account = Account::plain();
    account.server.set_mail(
        "INBOX",
        7,
        vec![(11, reply.clone()), (12, mail("parent", ""))],
    );
    account.server.set_thread_id(&mid("reply"), 9);
    account.server.set_thread_id(&mid("parent"), 9);
    account.sync_as("before", &[inbox()]);
    assert_ne!(account.thread("parent"), account.thread("reply"));

    // The server renumbers the mailbox, and the pass takes its newest message.
    account.server.set_gmail(true);
    account
        .server
        .set_mail("INBOX", 8, vec![(1, reply), (2, mail("parent", ""))]);
    account.sync_newest(1);
    assert_eq!(
        account.rethread_commands(),
        vec!["UID FETCH 2,11 (UID X-GM-THRID)".to_string()],
        "the reply's row is asked about by the UID the old numbering gave it"
    );
    assert_eq!(account.conversation("reply").as_deref(), Some(""));

    account.sync();
    assert_eq!(
        account.rethread_commands().last().map(String::as_str),
        Some("UID FETCH 1 (UID X-GM-THRID)")
    );
    assert_eq!(account.conversation("reply").as_deref(), Some("9"));
    assert_eq!(account.conversation("parent").as_deref(), Some("9"));
    assert_eq!(account.thread("parent"), account.thread("reply"));

    account.sync();
    assert_eq!(account.rethread_commands().len(), 2, "and never again");
}

/// A server reports a flag another client changed with an untagged `FETCH`
/// nobody asked for, in the middle of any answer; Gmail sent
/// `365022 (UID 601722 FLAGS (\\Seen))` after the two answers of a
/// `UID FETCH 12,13 (X-GM-THRID)`. Such a `FETCH` carries no thread id and
/// says nothing about one: the re-thread keeps the id the command's own
/// answer gave the row, whether the update is about a message the command
/// named (UID 1) or another (UID 2). Read as an answer, it stored "no
/// thread" on the row for good, since the row then owed no further look.
#[test]
fn an_unsolicited_flag_update_takes_no_thread_id_from_the_rethread() {
    let account = Account::plain();
    account.hold(
        "INBOX",
        &[
            (
                "reply",
                "In-Reply-To: <never-stored@example.com>\r\n",
                Some(9),
            ),
            ("bystander", "", Some(4)),
            ("parent", "", Some(9)),
        ],
    );
    account.sync_as("before", &[inbox()]);
    // The bystander owes no look, so the re-thread names UIDs 1 and 3 only.
    account
        .store
        .conn()
        .execute(
            "UPDATE messages SET conversation_id = '4' WHERE message_id = ?1",
            [mid("bystander")],
        )
        .unwrap();

    account.server.set_gmail(true);
    account.server.set_flags("INBOX", 1, &["\\Seen"]);
    account.server.report_flags_of(&[1, 2], false);
    account.sync();

    assert_eq!(
        account.thread_id_commands(),
        vec!["UID FETCH 1,3 (UID X-GM-THRID)".to_string()]
    );
    assert_eq!(account.conversation("reply").as_deref(), Some("9"));
    assert_eq!(account.conversation("parent").as_deref(), Some("9"));
    assert_eq!(account.conversation("bystander").as_deref(), Some("4"));
    assert_eq!(account.thread("parent"), account.thread("reply"));
}

/// The fetches of a whole message read the thread id off the `FETCH` that
/// carries the bytes, so a flag update nobody asked for, before or after it,
/// about the same message, neither blanks the id nor stands in for the
/// message: the sync download and the fetch by Message-ID.
#[test]
fn an_unsolicited_flag_update_takes_no_thread_id_from_a_whole_message_fetch() {
    for first in [false, true] {
        let account = Account::gmail();
        account.hold("INBOX", &[("one", "", Some(31)), ("two", "", Some(31))]);
        account.server.report_flags_of(&[1, 2], first);
        account.sync();
        assert_eq!(account.conversation("one").as_deref(), Some("31"));
        assert_eq!(account.conversation("two").as_deref(), Some("31"));
        assert_eq!(account.thread("two"), account.thread("one"));

        let config = account.config("thrid");
        futures::executor::block_on(async {
            let mut session = super::open_imap_session(&config).await.unwrap();
            let found = super::fetch_raw_by_message_id(&mut session, "INBOX", &mid("two"))
                .await
                .unwrap()
                .expect("the message");
            assert_eq!((found.0, found.3.as_deref()), (2, Some("31")), "{first}");
            session.logout().await.ok();
        });
    }
}

/// The copy a refused delete named is fetched whole and checked against its
/// Message-ID. A flag update about that copy, sent before or after its
/// bytes, is no copy: read as one, an update that came first held no
/// Message-ID at all, and the copy was reported gone from a folder that
/// holds it, so the deleted row was never restored.
#[test]
fn a_flag_update_beside_a_resolved_copy_is_not_read_as_the_copy() {
    for first in [false, true] {
        let account = Account::gmail();
        account.hold("INBOX", &[("one", "", Some(31)), ("two", "", Some(31))]);
        account.sync();
        account.server.report_flags_of(&[2], first);
        let found = futures::executor::block_on(super::fetch_resolved_copy(
            &account.config("thrid"),
            "INBOX",
            &mid("two"),
            None,
        ))
        .unwrap();
        match found {
            super::ResolvedCopy::Found {
                uid,
                conversation_id,
                ..
            } => assert_eq!((uid, conversation_id.as_deref()), (2, Some("31"))),
            other => panic!("with the update first ({first}), the copy read as {other:?}"),
        }
    }
}

/// A fetch of one whole message outside a sync, by its Message-ID (the
/// search overlay's fetch into the store) and as the copy a refused delete
/// named, asks a Gmail server for the thread id too.
#[test]
fn a_fetch_of_one_message_asks_gmail_for_its_thread_id() {
    let account = Account::gmail();
    account.hold("INBOX", &[("one", "", Some(31))]);
    // The pass is what reads the server's capabilities.
    account.sync();
    let config = account.config("thrid");
    let before = account.thread_id_commands().len();

    futures::executor::block_on(async {
        let mut session = super::open_imap_session(&config).await.unwrap();
        super::fetch_raw_by_message_id(&mut session, "INBOX", &mid("one"))
            .await
            .unwrap()
            .expect("the message");
        session.logout().await.ok();
        super::fetch_resolved_copy(&config, "INBOX", &mid("one"), None)
            .await
            .unwrap();
    });

    assert_eq!(
        account.thread_id_commands()[before..],
        [
            "UID FETCH 1 (BODY.PEEK[] FLAGS X-GM-THRID)".to_string(),
            "UID FETCH 1 (UID BODY.PEEK[] FLAGS X-GM-THRID)".to_string(),
        ]
    );
}

/// One answer decides that a server is Gmail, for the thread id and for the
/// server search's `X-GM-RAW` alike: what the server's own `CAPABILITY` said
/// to the session pool. A server named like Gmail that has not reported yet
/// is searched as Gmail, as it was before, and is asked for no thread id
/// until it offers the extension.
#[test]
fn a_server_is_gmail_when_it_says_so() {
    let offering = Account::gmail();
    offering.hold("INBOX", &[]);
    offering.sync();
    assert!(super::is_gmail(&offering.config("thrid")));

    let plain = Account::plain();
    plain.hold("INBOX", &[]);
    let mut named = plain.config("thrid");
    named.host = "imap.gmail.com".into();
    assert!(super::is_gmail(&named), "by its name, until it reports");
    assert!(!super::is_gmail(&plain.config("thrid")));
    plain.sync();
    assert!(!super::is_gmail(&plain.config("thrid")));
    futures::executor::block_on(async {
        let mut session = super::open_imap_session(&plain.config("thrid"))
            .await
            .unwrap();
        assert!(!session.get_ref().offers_gmail());
        session.logout().await.ok();
        let mut session = super::open_imap_session(&offering.config("thrid"))
            .await
            .unwrap();
        assert!(session.get_ref().offers_gmail());
        session.logout().await.ok();
    });
}

/// A server that does not offer `X-GM-EXT-1` is sent the commands it was
/// sent before a Gmail server was asked for anything, byte for byte: a pass
/// over a mailbox, a fetch by Message-ID and the fetch of a resolved copy.
/// The fake server answers `BAD` to any `X-GM-` item, as such a server does.
#[test]
fn a_server_that_is_not_gmail_is_sent_the_commands_it_always_was() {
    let account = Account::plain();
    account.hold(
        "INBOX",
        &[
            ("one", "", Some(1)),
            ("two", "", Some(1)),
            ("three", "", None),
        ],
    );
    account.sync();
    let config = account.config("thrid");
    futures::executor::block_on(async {
        let mut session = super::open_imap_session(&config).await.unwrap();
        super::fetch_raw_by_message_id(&mut session, "INBOX", &mid("two"))
            .await
            .unwrap()
            .expect("the message");
        super::fetch_uids_on_session(&mut session, "INBOX", &[1, 3])
            .await
            .unwrap();
        session.logout().await.ok();
        super::fetch_resolved_copy(&config, "INBOX", &mid("three"), None)
            .await
            .unwrap();
    });
    account.sync();

    assert_eq!(
        account.server.commands(),
        [
            // The pass: the pool's capability read, the listing, the bodies.
            "CAPABILITY",
            "SELECT \"INBOX\"",
            "UID SEARCH ALL",
            "UID FETCH 1:3 (UID FLAGS)",
            "SELECT \"INBOX\"",
            "UID FETCH 1:3 (UID BODY.PEEK[] FLAGS)",
            // The fetch by Message-ID and the search's second pass.
            "SELECT \"INBOX\"",
            "UID SEARCH HEADER \"Message-ID\" \"<two@example.com>\"",
            "UID FETCH 2 (BODY.PEEK[] FLAGS)",
            "SELECT \"INBOX\"",
            "UID FETCH 1,3 (UID BODY.PEEK[] FLAGS)",
            "LOGOUT",
            // The resolved copy.
            "SELECT \"INBOX\"",
            "UID SEARCH HEADER Message-ID \"<three@example.com>\"",
            "UID FETCH 3 (UID BODY.PEEK[] FLAGS)",
            "LOGOUT",
            // The second pass, which finds nothing new and asks nothing more.
            "SELECT \"INBOX\"",
            "UID SEARCH ALL",
            "UID FETCH 1:3 (UID FLAGS)",
        ]
    );
    for id in ["one", "two", "three"] {
        assert_eq!(account.conversation(id), None, "nobody asked about {id}");
    }
    assert_ne!(account.thread("two"), account.thread("one"));
}
