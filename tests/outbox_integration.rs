//! The durable outbox (#0037 item 5).
//!
//! Every test here is offline and deterministic: the state machine is driven
//! directly and the Sent mailbox is a [`FakeSent`], which is what makes the two
//! kill-process acceptance criteria testable at all. A "crash" is simply the
//! test stopping between two committed transitions and reopening the store,
//! which is exactly what a `kill -9` leaves behind: WAL-committed rows and
//! nothing in memory.
//!
//! The `wire` module at the end runs the same state machine against the fake
//! SMTP and IMAP servers of `tests/support/` (PERSO-210): the submission over
//! STARTTLS through `send::submit`, the APPEND and the dedup search through
//! the real `ImapSentMailbox`, so the ambiguity the dedup exists for is a
//! connection the server closed after it filed the copy.

#[path = "support/fake_imap.rs"]
mod fake_imap;
#[path = "support/fake_smtp.rs"]
mod fake_smtp;
#[path = "support/gate.rs"]
mod gate;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use mailypoppins::config::{
    appends_to_sent, server_saves_to_sent, AccountConfig, AuthMethod, ImapSettings, SaveToSent,
    SmtpSettings,
};
use mailypoppins::outbox::{
    self, Envelope, OutboxState, RecipientVerdicts, SentMailbox, SubmitOutcome,
};
use mailypoppins::send::RecipientRole;
use mailypoppins::store::{BlobStore, Store};
use tempfile::TempDir;

use gate::Gate;

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const ACCOUNT: &str = "alice";
const SENT: &str = "Sent";

fn raw(message_id: &str) -> Vec<u8> {
    format!(
        "From: alice@example.com\r\n\
         To: bob@example.com\r\n\
         Subject: Durable\r\n\
         Date: Mon, 01 Jan 2024 12:00:00 +0000\r\n\
         Message-ID: {message_id}\r\n\
         \r\n\
         Body.\r\n"
    )
    .into_bytes()
}

/// An account directory: the store and the blob root, laid out as the real one.
struct Account {
    _dir: TempDir,
    path: PathBuf,
    blobs_root: PathBuf,
}

impl Account {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        let blobs_root = dir.path().join("blobs");
        Self {
            _dir: dir,
            path,
            blobs_root,
        }
    }

    /// Open the store fresh, the way a restarted process would.
    fn open(&self) -> (Store, BlobStore) {
        (
            Store::open(&self.path).unwrap(),
            BlobStore::new(&self.blobs_root),
        )
    }

    /// The engine lock file, where the real account directory keeps it.
    fn lock_path(&self) -> PathBuf {
        self._dir.path().join("store.lock")
    }
}

/// The account's Sent mailbox as the *server* holds it: one ledger, however
/// many client sessions are appending into it.
///
/// [`FakeSent`] is one drain's view and cannot answer "how many copies does
/// this account have" when two drains are running, which is the whole question
/// #0116 asks.
#[derive(Default)]
struct Ledger {
    /// mailbox -> appended (uid, message_id)
    appended: Mutex<HashMap<String, Vec<(u32, String)>>>,
    next_uid: Mutex<u32>,
    appends: AtomicUsize,
    searches: AtomicUsize,
}

impl Ledger {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            next_uid: Mutex::new(200),
            ..Default::default()
        })
    }

    /// One drain's session onto this mailbox.
    fn session(self: &Arc<Self>) -> SharedSent {
        SharedSent {
            ledger: Arc::clone(self),
            hold: None,
        }
    }

    fn copies(&self, message_id: &str) -> usize {
        self.appended
            .lock()
            .unwrap()
            .values()
            .flatten()
            .filter(|(_, mid)| mid == message_id)
            .count()
    }

    fn appends(&self) -> usize {
        self.appends.load(Ordering::SeqCst)
    }

    fn searches(&self) -> usize {
        self.searches.load(Ordering::SeqCst)
    }

    fn file(&self, mailbox: &str, message_id: &str) -> u32 {
        let mut next = self.next_uid.lock().unwrap();
        let uid = *next;
        *next += 1;
        self.appended
            .lock()
            .unwrap()
            .entry(mailbox.to_string())
            .or_default()
            .push((uid, message_id.to_string()));
        uid
    }

    fn uids_of(&self, mailbox: &str, message_id: &str) -> Vec<u32> {
        self.appended
            .lock()
            .unwrap()
            .get(mailbox)
            .map(|rows| {
                rows.iter()
                    .filter(|(_, mid)| mid == message_id)
                    .map(|(uid, _)| *uid)
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// One drain's session onto a [`Ledger`], as the live path gives every drain
/// its own `ImapSentMailbox` onto one server mailbox.
struct SharedSent {
    ledger: Arc<Ledger>,
    /// Where its first APPEND waits, after the server has filed the copy and
    /// before the acknowledgement comes back: the window a second drain slips
    /// into, and the window a `kill -9` lands in (PERSO-222). A test that
    /// opens the gate is a slow APPEND, the 19.7 MB message that took 5.8 s;
    /// one that never does is a process that died holding the request.
    hold: Option<Arc<Gate>>,
}

impl SharedSent {
    fn held_at(mut self, gate: Arc<Gate>) -> Self {
        self.hold = Some(gate);
        self
    }
}

impl SentMailbox for SharedSent {
    async fn search_message_id(
        &mut self,
        mailbox: &str,
        message_id: &str,
    ) -> anyhow::Result<Vec<u32>> {
        self.ledger.searches.fetch_add(1, Ordering::SeqCst);
        Ok(self.ledger.uids_of(mailbox, message_id))
    }

    async fn append(&mut self, mailbox: &str, raw: &[u8]) -> anyhow::Result<Option<u32>> {
        self.ledger.appends.fetch_add(1, Ordering::SeqCst);
        let message_id = mailypoppins::send::message_id_of(raw);
        let uid = self.ledger.file(mailbox, &message_id);
        // The hold is one-shot: the same session goes on to serve the rest of
        // the drain at full speed, exactly as one IMAP session does.
        if let Some(gate) = self.hold.take() {
            gate.pass().await;
        }
        Ok(Some(uid))
    }
}

/// An in-memory Sent mailbox.
///
/// Records every APPEND so a test can assert "exactly one copy", and can be
/// told to fail the next APPEND (a clean failure) or to accept it while losing
/// the acknowledgement (the ambiguous case that makes a retry dangerous).
#[derive(Default)]
struct FakeSent {
    /// mailbox -> appended (uid, message_id)
    appended: RefCell<HashMap<String, Vec<(u32, String)>>>,
    next_uid: RefCell<u32>,
    /// Fail the next APPEND without storing anything.
    fail_next: RefCell<bool>,
    /// Store the next APPEND but report a failure, as a dropped connection
    /// after the server already filed the message would.
    swallow_ack_next: RefCell<bool>,
    /// Make the dedup search fail rather than answer.
    search_fails: RefCell<bool>,
    /// Have the server answer the next APPEND, or the dedup search, with a
    /// refusal (`NO` or `BAD`) rather than fail to answer at all.
    refuse_next: RefCell<bool>,
    searches: RefCell<usize>,
    appends: RefCell<usize>,
}

impl FakeSent {
    fn new() -> Self {
        Self {
            next_uid: RefCell::new(100),
            ..Default::default()
        }
    }

    fn copies(&self, message_id: &str) -> usize {
        self.appended
            .borrow()
            .values()
            .flatten()
            .filter(|(_, mid)| mid == message_id)
            .count()
    }

    fn store(&self, mailbox: &str, message_id: &str) -> u32 {
        let mut uid = self.next_uid.borrow_mut();
        let assigned = *uid;
        *uid += 1;
        self.appended
            .borrow_mut()
            .entry(mailbox.to_string())
            .or_default()
            .push((assigned, message_id.to_string()));
        assigned
    }
}

impl SentMailbox for FakeSent {
    async fn search_message_id(
        &mut self,
        mailbox: &str,
        message_id: &str,
    ) -> anyhow::Result<Vec<u32>> {
        *self.searches.borrow_mut() += 1;
        if *self.search_fails.borrow() {
            return Err(anyhow::anyhow!("SEARCH unavailable"));
        }
        if self.refuse_next.replace(false) {
            return Err(anyhow::Error::new(outbox::SentRefused(
                "NO search refused".into(),
            )));
        }
        Ok(self
            .appended
            .borrow()
            .get(mailbox)
            .map(|rows| {
                rows.iter()
                    .filter(|(_, mid)| mid == message_id)
                    .map(|(uid, _)| *uid)
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn append(&mut self, mailbox: &str, raw: &[u8]) -> anyhow::Result<Option<u32>> {
        *self.appends.borrow_mut() += 1;
        let message_id = mailypoppins::send::message_id_of(raw);
        if *self.fail_next.borrow() {
            *self.fail_next.borrow_mut() = false;
            return Err(anyhow::anyhow!("connection refused"));
        }
        if self.refuse_next.replace(false) {
            return Err(anyhow::Error::new(outbox::SentRefused(
                "NO APPEND refused".into(),
            )));
        }
        let uid = self.store(mailbox, &message_id);
        if *self.swallow_ack_next.borrow() {
            // The copy is filed but the acknowledgement never comes back.
            *self.swallow_ack_next.borrow_mut() = false;
            return Err(anyhow::anyhow!("connection reset after APPEND"));
        }
        Ok(Some(uid))
    }
}

/// The envelope every fixture is queued with: one visible recipient and one
/// blind one, because the blind one is the part the message bytes cannot carry.
fn envelope() -> Envelope {
    Envelope {
        from: "alice@example.com".into(),
        recipients: vec![
            ("bob@example.com".into(), RecipientRole::To),
            ("blind@example.com".into(), RecipientRole::Bcc),
        ],
        ..Default::default()
    }
}

/// A row that has been queued but never submitted, as the moment before SMTP.
fn enqueue(account: &Account, message_id: &str, target: Option<&str>) -> i64 {
    let (store, blobs) = account.open();
    outbox::enqueue(
        &store,
        &blobs,
        ACCOUNT,
        target,
        message_id,
        &raw(message_id),
        &envelope(),
    )
    .unwrap()
}

fn state_of(account: &Account, id: i64) -> OutboxState {
    let (store, _) = account.open();
    outbox::load(&store, id).unwrap().unwrap().state
}

/// Move a row's `updated` back, as a row committed before the drain that is
/// about to pick it up carries it.
fn backdate(store: &Store, id: i64, updated: i64) {
    store
        .conn()
        .execute(
            "UPDATE outbox SET updated = ?2 WHERE id = ?1",
            rusqlite::params![id, updated],
        )
        .unwrap();
}

fn imap_account(host: &str) -> AccountConfig {
    AccountConfig {
        name: ACCOUNT.to_string(),
        imap: ImapSettings {
            host: host.to_string(),
            ..Default::default()
        },
        smtp: SmtpSettings {
            host: host.to_string(),
            ..Default::default()
        },
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------
// Acceptance criterion 1: kill between the outbox commit and SMTP
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_crash_before_smtp_leaves_the_row_submittable_and_sends_once() {
    let account = Account::new();
    let mid = "<crash-before-smtp@example.com>";
    let id = enqueue(&account, mid, Some(SENT));

    // ---- kill -9 here: nothing else ran. ----

    // On restart the row is still `pending_send`: SMTP provably never saw the
    // message, so re-sending it is the correct move rather than a duplicate.
    assert_eq!(state_of(&account, id), OutboxState::PendingSend);

    // The APPEND driver does not submit (SMTP belongs to the send path that
    // owns the credentials), it reports the row as awaiting submission.
    let (store, blobs) = account.open();
    let mut sent = FakeSent::new();
    let drained = outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    assert_eq!(drained.awaiting_submission, 1);
    assert_eq!(*sent.appends.borrow(), 0, "nothing to append yet");
    assert_eq!(state_of(&account, id), OutboxState::PendingSend);

    // The resume sweep hands the row back for submission: no marker means the
    // transport was provably never entered, so sending it is not a duplicate.
    let sweep = outbox::sweep_pending_sends(&store, ACCOUNT).unwrap();
    assert!(sweep.stranded.is_empty());
    assert_eq!(sweep.resubmittable.len(), 1);
    assert_eq!(sweep.resubmittable[0].id, id);
    assert!(
        sweep.resubmittable[0].submission_started_at.is_none(),
        "a never-attempted row carries no marker"
    );

    // The send path marks, submits, records: exactly once, and the copy follows.
    outbox::mark_submission_started(&store, id).unwrap();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();
    assert_eq!(state_of(&account, id), OutboxState::SentPendingAppend);
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    assert_eq!(state_of(&account, id), OutboxState::Done);
    assert_eq!(sent.copies(mid), 1, "exactly one copy in Sent");

    // A second submission result for the same row is refused, so a caller that
    // retries the whole send cannot produce a second SMTP delivery.
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();
    assert_eq!(state_of(&account, id), OutboxState::Done);
}

/// The crash window the marker exists for: the process died *inside* the SMTP
/// conversation, so nobody knows whether the message was delivered. Automatic
/// recovery cannot be safe in either direction, so the row is parked.
#[tokio::test]
async fn a_crash_after_the_marker_fails_the_row_and_is_never_auto_re_sent() {
    let account = Account::new();
    let mid = "<crash-inside-smtp@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    {
        let (store, _) = account.open();
        outbox::mark_submission_started(&store, id).unwrap();
    }

    // ---- kill -9 here: the marker is committed, no verdict ever came back. ----

    assert_eq!(state_of(&account, id), OutboxState::PendingSend);
    let (store, blobs) = account.open();
    let sweep = outbox::sweep_pending_sends(&store, ACCOUNT).unwrap();

    assert!(
        sweep.resubmittable.is_empty(),
        "an attempted submission must never be handed back for an automatic re-send"
    );
    assert_eq!(sweep.stranded, vec![id]);
    assert_eq!(state_of(&account, id), OutboxState::Failed);
    let row = outbox::load(&store, id).unwrap().unwrap();
    assert!(row.last_error.unwrap().contains("never returned a verdict"));

    // Every later resume leaves it alone, and its bytes stay readable.
    let sweep = outbox::sweep_pending_sends(&store, ACCOUNT).unwrap();
    assert!(sweep.resubmittable.is_empty() && sweep.stranded.is_empty());
    let mut sent = FakeSent::new();
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    assert_eq!(*sent.appends.borrow(), 0);
    assert_eq!(state_of(&account, id), OutboxState::Failed);
    assert_eq!(blobs.read(&row.raw_blob).unwrap(), raw(mid));
}

/// `mp outbox retry`: the only way out of `failed`, and it puts the row back in
/// the never-attempted shape rather than stacking a second attempt on an
/// unknown first one.
#[test]
fn retrying_a_failed_row_re_arms_it_as_never_attempted() {
    let account = Account::new();
    let id = enqueue(&account, "<retry-me@example.com>", Some(SENT));
    let (store, blobs) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Ambiguous("lost".into()))
        .unwrap();
    assert_eq!(state_of(&account, id), OutboxState::Failed);

    outbox::retry(&store, id).unwrap();

    let row = outbox::load(&store, id).unwrap().unwrap();
    assert_eq!(row.state, OutboxState::PendingSend);
    assert_eq!(
        row.submission_started_at, None,
        "the marker must be cleared"
    );
    assert_eq!(row.last_error, None);
    let sweep = outbox::sweep_pending_sends(&store, ACCOUNT).unwrap();
    assert_eq!(
        sweep.resubmittable.len(),
        1,
        "the next resume submits it once"
    );

    // Only from `failed`: a row that is mid-flight cannot be re-armed under the
    // send path's feet.
    outbox::mark_submission_started(&store, id).unwrap();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();
    assert!(outbox::retry(&store, id).is_err());
}

/// The envelope is stored because the message bytes cannot carry it: lettre
/// drops the `Bcc` header when it builds, so a submission resumed from headers
/// alone would silently lose every blind recipient.
#[test]
fn the_stored_envelope_keeps_the_blind_recipients_a_resumed_send_needs() {
    let account = Account::new();
    let mid = "<bcc-survives@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    let (store, _) = account.open();

    // The bytes on the wire hold no trace of the blind recipient.
    let row = outbox::load(&store, id).unwrap().unwrap();
    assert!(!String::from_utf8_lossy(&raw(mid)).contains("blind@example.com"));

    let envelope = row.envelope.expect("the row must carry its envelope");
    assert!(envelope.is_submittable());
    assert_eq!(envelope, self::envelope());
    assert!(envelope
        .recipients
        .iter()
        .any(|(addr, role)| addr == "blind@example.com" && *role == RecipientRole::Bcc));

    // And it round-trips through its stored form unchanged.
    assert_eq!(Envelope::decode(&envelope.encode()), envelope);
}

// ---------------------------------------------------------------------------
// Acceptance criterion 2: kill between SMTP 250 and the APPEND
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_crash_between_smtp_and_append_completes_the_append_on_resume() {
    let account = Account::new();
    let mid = "<crash-before-append@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    {
        let (store, blobs) = account.open();
        outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();
    }

    // ---- kill -9 here: the 250 is committed, the APPEND never ran. ----

    assert_eq!(state_of(&account, id), OutboxState::SentPendingAppend);

    let (store, blobs) = account.open();
    let mut sent = FakeSent::new();
    let drained = outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();

    assert_eq!(drained.completed, 1);
    assert_eq!(state_of(&account, id), OutboxState::Done);
    assert_eq!(
        sent.copies(mid),
        1,
        "the Sent mailbox holds exactly one copy"
    );

    // The sent message is in the local store too, so Sent shows it without
    // waiting for the next sync.
    let local: i64 = store
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE account = ?1 AND mailbox = 'sent' \
             AND message_id = ?2",
            (ACCOUNT, mid),
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(local, 1);
}

#[tokio::test]
async fn an_ambiguous_append_is_deduped_rather_than_duplicated_on_retry() {
    let account = Account::new();
    let mid = "<ambiguous-append@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    let (store, blobs) = account.open();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();

    // First attempt: the server files the copy, then the connection dies
    // before the acknowledgement. This is the case that duplicates Sent items
    // in every best-effort client.
    let mut sent = FakeSent::new();
    *sent.swallow_ack_next.borrow_mut() = true;
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    assert_eq!(state_of(&account, id), OutboxState::SentPendingAppend);
    assert_eq!(sent.copies(mid), 1);

    // Retry, past the backoff: the dedup search sees the copy and the APPEND
    // is skipped.
    let later = outbox::unix_now() + outbox::BACKOFF_MAX_SECS + 1;
    let appends_before = *sent.appends.borrow();
    let drained = outbox::drain(&store, &blobs, ACCOUNT, &mut sent, later)
        .await
        .unwrap();

    assert_eq!(drained.deduped, 1, "the retry must skip the APPEND");
    assert_eq!(*sent.appends.borrow(), appends_before, "no second APPEND");
    assert_eq!(sent.copies(mid), 1, "exactly one copy in Sent");
    assert_eq!(state_of(&account, id), OutboxState::Done);
}

#[tokio::test]
async fn a_retry_whose_dedup_search_fails_does_not_append() {
    let account = Account::new();
    let mid = "<search-broken@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    let (store, blobs) = account.open();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();

    let mut sent = FakeSent::new();
    *sent.fail_next.borrow_mut() = true;
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();

    // Now the search itself is unavailable: "cannot tell" must not become
    // "append anyway".
    *sent.search_fails.borrow_mut() = true;
    let later = outbox::unix_now() + outbox::BACKOFF_MAX_SECS + 1;
    let appends_before = *sent.appends.borrow();
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, later)
        .await
        .unwrap();

    assert_eq!(*sent.appends.borrow(), appends_before);
    assert_eq!(state_of(&account, id), OutboxState::SentPendingAppend);
}

#[tokio::test]
async fn the_appended_uid_is_stored_on_the_row() {
    let account = Account::new();
    let mid = "<uid-stored@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    let (store, blobs) = account.open();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();

    let mut sent = FakeSent::new();
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();

    let row = outbox::load(&store, id).unwrap().unwrap();
    assert_eq!(row.state, OutboxState::Done);
    assert_eq!(
        row.appended_uid,
        Some(100),
        "APPENDUID must land on the row"
    );
}

// ---------------------------------------------------------------------------
// One drain per account (#0116)
// ---------------------------------------------------------------------------

/// The reported bug, in miniature.
///
/// Every send drains the account's outbox to file its own Sent copy, so on the
/// live TUM account six sends inside six seconds ran six overlapping drains,
/// each of which read the open rows the others had not finished and APPENDed
/// them again: 6, 5, 4, 3, 2 and 1 copies of six messages. The guarded drain
/// is the fix, and this is the race it has to lose.
///
/// The clock here is the live one. `send::drain_account` reads `unix_now()`
/// before it takes the lock and then spends seconds inside an APPEND, so the
/// peer's row is stamped *after* the value the holder captured. That is
/// modelled by putting the holder's `now` five seconds behind real time, with
/// the row it drains for stamped no later than that, and letting the peer's
/// row take the live clock. A sweep that reuses the captured value sees the
/// peer's row as backed off and skips it, so this test only passes while the
/// sweep reads the clock again.
#[tokio::test]
async fn two_racing_drains_append_each_row_exactly_once() {
    let account = Account::new();
    let first_mid = "<race-first@example.com>";
    let first_id = enqueue(&account, first_mid, Some(SENT));
    let (store, blobs) = account.open();
    outbox::record_submission(&store, &blobs, first_id, &SubmitOutcome::Accepted).unwrap();

    let ledger = Ledger::new();
    let gate = Arc::new(Gate::new());
    let mut slow = ledger.session().held_at(Arc::clone(&gate));
    let mut quick = ledger.session();
    let lock = account.lock_path();
    // What the live caller captured, before the lock and before the slow
    // APPEND. The row it drains for was committed no later than that.
    let now = outbox::unix_now() - 5;
    backdate(&store, first_id, now);

    let holder = outbox::drain_guarded_at(&lock, &store, &blobs, ACCOUNT, &mut slow, now);
    let second_mid = "<race-second@example.com>";
    let racer = async {
        // The first drain is inside its APPEND now, which is where the 5.8 s
        // one was when the next five started.
        gate.arrived(1).await;

        // A second send lands, commits its own row and drains for it. Nothing
        // backdates this one: `record_submission` stamps `updated` with the
        // live clock, which is ahead of the holder's captured `now`.
        let second_id = enqueue(&account, second_mid, Some(SENT));
        let (store, blobs) = account.open();
        outbox::record_submission(&store, &blobs, second_id, &SubmitOutcome::Accepted).unwrap();
        assert!(
            outbox::load(&store, second_id).unwrap().unwrap().updated > now,
            "the peer's row must be stamped after the holder read the clock"
        );
        let refused = outbox::drain_guarded_at(&lock, &store, &blobs, ACCOUNT, &mut quick, now)
            .await
            .unwrap();

        gate.open(1);
        (second_id, refused)
    };
    let (holder, (second_id, refused)) = tokio::join!(holder, racer);

    assert_eq!(
        ledger.copies(first_mid),
        1,
        "the row the first drain was appending must not be appended twice"
    );
    assert_eq!(ledger.appends(), 2, "two rows, two APPENDs, no more");
    assert!(
        refused.is_none(),
        "a second drain must not run beside the first"
    );

    // And nothing is stranded by the refusal: the lock holder sweeps again,
    // against a clock it re-reads, and files the row its refused peer left
    // behind. A sweep on the captured `now` files one row and stops.
    let holder = holder.unwrap().expect("the first drain holds the lock");
    assert_eq!(
        holder.completed, 2,
        "the holder must file the peer's row in this drain, not at the next tick"
    );
    assert_eq!(ledger.copies(second_mid), 1);
    assert_eq!(state_of(&account, first_id), OutboxState::Done);
    assert_eq!(state_of(&account, second_id), OutboxState::Done);
}

/// A drain killed inside its APPEND must not park the row forever, and must
/// not let the next drain file a second copy of a message the server may
/// already hold.
///
/// The lock needs no reaping: `flock` dies with the fd. What the dead drain
/// leaves behind is an attempt counter it committed *before* the request went
/// out, which is what arms the dedup search on the reclaim.
#[tokio::test]
async fn a_drain_killed_mid_append_leaves_the_row_reclaimable_and_deduped() {
    let account = Account::new();
    let mid = "<killed-mid-append@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    let (store, blobs) = account.open();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();

    let ledger = Ledger::new();
    // Never opened: the APPEND never comes back.
    let gate = Arc::new(Gate::new());
    let mut dying = ledger.session().held_at(Arc::clone(&gate));
    let lock = account.lock_path();
    let now = outbox::unix_now() + 5;

    {
        let mut drain = Box::pin(outbox::drain_guarded_at(
            &lock, &store, &blobs, ACCOUNT, &mut dying, now,
        ));
        tokio::select! {
            _ = &mut drain => panic!("the drain should still be inside its APPEND"),
            _ = gate.arrived(1) => {}
        }
        // ---- kill -9 here: the APPEND never returns and nothing is recorded. ----
    }

    // The server filed the copy. The store knows only that an attempt was
    // opened, which is exactly the ambiguity the counter exists to carry.
    assert_eq!(ledger.copies(mid), 1);
    let row = outbox::load(&store, id).unwrap().unwrap();
    assert_eq!(row.state, OutboxState::SentPendingAppend);
    assert_eq!(
        row.attempts, 1,
        "the attempt is committed before the request goes out"
    );

    // The lock is free the moment the holder is gone, so the next drain runs;
    // the row itself waits out the dead attempt, which may still be in flight.
    let mut next = ledger.session();
    let immediate = outbox::drain_guarded_at(&lock, &store, &blobs, ACCOUNT, &mut next, now)
        .await
        .unwrap()
        .expect("a killed drain cannot still hold the lock");
    assert_eq!(immediate.still_open, 1);
    assert_eq!(ledger.appends(), 1, "no APPEND while the claim can be live");

    // Past that, the row is reclaimed rather than stuck, and the search the
    // counter armed is what keeps the copy count at one.
    let later = now + outbox::backoff_secs(1) + 1;
    let reclaimed = outbox::drain_guarded_at(&lock, &store, &blobs, ACCOUNT, &mut next, later)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        reclaimed.deduped, 1,
        "the reclaim must look before it appends"
    );
    assert_eq!(ledger.searches(), 1);
    assert_eq!(ledger.appends(), 1);
    assert_eq!(ledger.copies(mid), 1, "exactly one copy in Sent");
    assert_eq!(state_of(&account, id), OutboxState::Done);
}

/// The first APPEND of a row pays for no dedup search: the Message-ID is minted
/// per build and the outbox admits one row per draft, so nothing can be there
/// yet. Keeping the round trip off the common path is why the search is armed
/// by the attempt counter rather than run unconditionally.
#[tokio::test]
async fn a_first_attempt_costs_no_dedup_search() {
    let account = Account::new();
    let mid = "<first-attempt@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    let (store, blobs) = account.open();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();

    let ledger = Ledger::new();
    let mut sent = ledger.session();
    outbox::drain_guarded_at(
        &account.lock_path(),
        &store,
        &blobs,
        ACCOUNT,
        &mut sent,
        outbox::unix_now() + 5,
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(ledger.searches(), 0, "no search before the first APPEND");
    assert_eq!(ledger.appends(), 1);
    assert_eq!(state_of(&account, id), OutboxState::Done);
}

// ---------------------------------------------------------------------------
// SMTP exactly once
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_ambiguous_smtp_failure_fails_the_row_and_is_never_re_sent() {
    let account = Account::new();
    let mid = "<ambiguous-smtp@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    let (store, blobs) = account.open();

    outbox::record_submission(
        &store,
        &blobs,
        id,
        &SubmitOutcome::Ambiguous("connection reset after DATA".into()),
    )
    .unwrap();

    let row = outbox::load(&store, id).unwrap().unwrap();
    assert_eq!(row.state, OutboxState::Failed);
    assert!(row.last_error.unwrap().contains("connection reset"));

    // The driver leaves it alone: no APPEND, no re-send, no state change.
    let mut sent = FakeSent::new();
    let drained = outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    assert_eq!(drained, Default::default());
    assert_eq!(*sent.appends.borrow(), 0);
    assert_eq!(state_of(&account, id), OutboxState::Failed);

    // And the raw bytes are still readable, which is the point of `failed`.
    let row = outbox::load(&store, id).unwrap().unwrap();
    assert_eq!(blobs.read(&row.raw_blob).unwrap(), raw(mid));
}

#[test]
fn a_clean_pre_submission_failure_stays_submittable_and_backs_off() {
    let account = Account::new();
    let id = enqueue(&account, "<clean-failure@example.com>", Some(SENT));
    let (store, blobs) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();

    let state = outbox::record_submission(
        &store,
        &blobs,
        id,
        &SubmitOutcome::CleanPreSubmission("could not resolve smtp.example.com".into()),
    )
    .unwrap();

    assert_eq!(state, OutboxState::PendingSend);
    let row = outbox::load(&store, id).unwrap().unwrap();
    assert!(row.last_error.unwrap().contains("could not resolve"));
    // The failure proves nothing was delivered, so the marker goes back to
    // NULL: the row is a never-attempted row again, not an ambiguous one.
    assert_eq!(row.submission_started_at, None);
    // And the attempt is counted, so the automatic resubmission on the next
    // resume waits instead of hammering a server that is refusing the message.
    assert_eq!(row.attempts, 1);
    assert!(outbox::backoff_secs(row.attempts) > 0);
    assert_eq!(
        outbox::sweep_pending_sends(&store, ACCOUNT)
            .unwrap()
            .resubmittable
            .len(),
        1
    );
}

/// `record_append` refuses a result for a row that is not waiting for an
/// APPEND. Without the guard a second call would run the completion path twice
/// and release the raw blob twice, unlinking bytes the ingested message still
/// references.
#[tokio::test]
async fn a_second_append_result_cannot_release_the_blob_twice() {
    let account = Account::new();
    let mid = "<double-append@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    let (store, blobs) = account.open();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();

    let mut sent = FakeSent::new();
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    let hash = outbox::load(&store, id).unwrap().unwrap().raw_blob;
    assert_eq!(state_of(&account, id), OutboxState::Done);
    assert_eq!(
        mailypoppins::store::blobs::refcount(store.conn(), &hash).unwrap(),
        1,
        "the ingested message owns the reference now"
    );

    let state = outbox::record_append(
        &store,
        &blobs,
        id,
        &mailypoppins::outbox::AppendOutcome::Appended { uid: Some(999) },
    )
    .unwrap();

    assert_eq!(state, OutboxState::Done);
    assert_eq!(
        mailypoppins::store::blobs::refcount(store.conn(), &hash).unwrap(),
        1,
        "a repeated result must not decrement the reference again"
    );
    assert!(blobs.contains(&hash), "and the bytes must still be there");
    assert_eq!(
        outbox::load(&store, id).unwrap().unwrap().appended_uid,
        Some(100),
        "the original acknowledgement stands"
    );
}

// ---------------------------------------------------------------------------
// Blob refcounting
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_raw_blob_reference_moves_to_the_message_and_survives_completion() {
    let account = Account::new();
    let mid = "<refcount@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    let (store, blobs) = account.open();

    let row = outbox::load(&store, id).unwrap().unwrap();
    let hash = row.raw_blob.clone();
    assert_eq!(
        mailypoppins::store::blobs::refcount(store.conn(), &hash).unwrap(),
        1,
        "the outbox row holds a plain blobs-table reference"
    );
    // No `message_blobs` row: that table's FK targets `messages`, and an
    // outbox row is a submission, not a message.
    let refs: i64 = store
        .conn()
        .query_row("SELECT COUNT(*) FROM message_blobs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(refs, 0);

    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();
    let mut sent = FakeSent::new();
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();

    // The outbox reference is released, the ingested message now owns one, and
    // the file never passed through refcount zero (it is still readable).
    assert_eq!(
        mailypoppins::store::blobs::refcount(store.conn(), &hash).unwrap(),
        1
    );
    assert!(blobs.contains(&hash));
    assert_eq!(blobs.read(&hash).unwrap(), raw(mid));
}

#[test]
fn discarding_a_failed_row_releases_its_bytes() {
    let account = Account::new();
    let mid = "<discard@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    let (store, blobs) = account.open();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Ambiguous("lost".into()))
        .unwrap();

    let hash = outbox::load(&store, id).unwrap().unwrap().raw_blob;
    assert!(blobs.contains(&hash), "a failed row keeps its bytes");

    outbox::discard(&store, &blobs, id).unwrap();
    assert!(outbox::load(&store, id).unwrap().is_none());
    assert!(!blobs.contains(&hash), "discard is what releases them");
}

// ---------------------------------------------------------------------------
// Counts, backoff and the no-append path
// ---------------------------------------------------------------------------

#[test]
fn counts_split_open_rows_from_failed_ones() {
    let account = Account::new();
    let (store, blobs) = account.open();
    let a = enqueue(&account, "<a@example.com>", Some(SENT));
    let b = enqueue(&account, "<b@example.com>", Some(SENT));
    let c = enqueue(&account, "<c@example.com>", Some(SENT));

    outbox::record_submission(&store, &blobs, b, &SubmitOutcome::Accepted).unwrap();
    outbox::record_submission(&store, &blobs, c, &SubmitOutcome::Ambiguous("lost".into())).unwrap();

    let counts = outbox::counts(&store, ACCOUNT).unwrap();
    assert_eq!(counts.open, 2, "{a} is pending_send and {b} pending append");
    assert_eq!(counts.failed, 1);
    assert_eq!(counts.total(), 3);
}

#[tokio::test]
async fn a_row_within_its_backoff_window_is_not_retried() {
    let account = Account::new();
    let id = enqueue(&account, "<backoff@example.com>", Some(SENT));
    let (store, blobs) = account.open();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();

    let mut sent = FakeSent::new();
    *sent.fail_next.borrow_mut() = true;
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    let attempts = outbox::load(&store, id).unwrap().unwrap().attempts;
    assert_eq!(attempts, 1);

    // Immediately after the failure the row is still inside its backoff.
    let appends_before = *sent.appends.borrow();
    let drained = outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    assert_eq!(drained.still_open, 1);
    assert_eq!(*sent.appends.borrow(), appends_before);

    // Past it, the retry runs.
    let later = outbox::unix_now() + outbox::backoff_secs(1) + 1;
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, later)
        .await
        .unwrap();
    assert_eq!(state_of(&account, id), OutboxState::Done);
}

#[test]
fn a_row_with_no_target_mailbox_completes_on_the_250() {
    let account = Account::new();
    let mid = "<server-saves@example.com>";
    let id = enqueue(&account, mid, None);
    let (store, blobs) = account.open();

    let state = outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();
    assert_eq!(state, OutboxState::Done, "no APPEND is ever attempted");

    // The local copy is still ingested, so Sent shows it immediately.
    let local: i64 = store
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE mailbox = 'sent' AND message_id = ?1",
            [mid],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(local, 1);
}

// ---------------------------------------------------------------------------
// save_to_sent
// ---------------------------------------------------------------------------

#[test]
fn save_to_sent_auto_skips_the_accounts_whose_server_saves() {
    // Gmail, Graph and Proton file their own copy.
    for host in [
        "imap.gmail.com",
        "smtp.googlemail.com",
        "127.0.0.1.protonmail",
    ] {
        let account = imap_account(host);
        assert!(server_saves_to_sent(&account), "{host} should be detected");
        assert!(!appends_to_sent(&account), "{host} must not be appended to");
    }
    let mut graph = imap_account("outlook.office365.com");
    graph.auth_method = AuthMethod::Graph;
    assert!(server_saves_to_sent(&graph));
    assert!(!appends_to_sent(&graph));

    // Generic IMAP does not, so the client saves the copy.
    let generic = imap_account("mail.example.com");
    assert!(!server_saves_to_sent(&generic));
    assert!(appends_to_sent(&generic));
}

#[test]
fn save_to_sent_overrides_win_over_the_detection() {
    let mut gmail = imap_account("imap.gmail.com");
    gmail.save_to_sent = SaveToSent::Always;
    assert!(
        appends_to_sent(&gmail),
        "always must override the detection"
    );

    let mut generic = imap_account("mail.example.com");
    generic.save_to_sent = SaveToSent::Never;
    assert!(!appends_to_sent(&generic), "never must override it too");
}

#[test]
fn save_to_sent_round_trips_through_the_config_file() {
    let toml = r#"
[[accounts]]
name = "work"
save_to_sent = "always"

[[accounts]]
name = "gmail"
save_to_sent = "never"

[[accounts]]
name = "default"
"#;
    let config: mailypoppins::config::GlobalConfig = toml::from_str(toml).unwrap();
    assert_eq!(config.accounts[0].save_to_sent, SaveToSent::Always);
    assert_eq!(config.accounts[1].save_to_sent, SaveToSent::Never);
    assert_eq!(
        config.accounts[2].save_to_sent,
        SaveToSent::Auto,
        "an unset flag defaults to auto"
    );
}

// ---------------------------------------------------------------------------
// Partial recipient verdicts (#0063)
// ---------------------------------------------------------------------------

/// The two recipients of [`envelope`], as a submission that reached one of
/// them and was refused for good by the other.
fn one_of_two(delivered: &str, rejected: &str, reason: &str) -> SubmitOutcome {
    SubmitOutcome::PerRecipient(RecipientVerdicts {
        delivered: vec![delivered.to_string()],
        rejected: vec![(rejected.to_string(), reason.to_string())],
        ..Default::default()
    })
}

fn envelope_of(account: &Account, id: i64) -> Envelope {
    let (store, _) = account.open();
    outbox::load(&store, id)
        .unwrap()
        .unwrap()
        .envelope
        .expect("every queued row carries its envelope")
}

/// The acceptance criterion: one of two recipients is rejected, and the row
/// reaches a terminal state that still names the one who never got it.
#[tokio::test]
async fn a_rejected_recipient_is_named_on_the_row_and_survives_a_restart() {
    let account = Account::new();
    let mid = "<one-of-two@example.com>";
    let id = enqueue(&account, mid, Some(SENT));
    let (store, blobs) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();

    let state = outbox::record_submission(
        &store,
        &blobs,
        id,
        &one_of_two(
            "bob@example.com",
            "blind@example.com",
            "550 no such mailbox",
        ),
    )
    .unwrap();

    // One recipient holds the message, so the Sent copy is owed exactly as
    // after a clean 250; nothing is outstanding, so nothing is retried.
    assert_eq!(state, OutboxState::SentPendingAppend);
    let mut sent = FakeSent::new();
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    assert_eq!(state_of(&account, id), OutboxState::Done);
    assert_eq!(sent.copies(mid), 1);

    // ---- restart: everything below is read out of the file. ----
    let (store, _) = account.open();
    let row = outbox::load(&store, id).unwrap().unwrap();
    let envelope = row.envelope.clone().unwrap();
    assert_eq!(envelope.delivered, vec!["bob@example.com".to_string()]);
    assert_eq!(
        envelope.rejected,
        vec![(
            "blind@example.com".to_string(),
            "550 no such mailbox".to_string()
        )]
    );
    assert!(
        envelope.outstanding().is_empty(),
        "a settled row has nothing left to attempt"
    );

    // A `done` row is normally silent; this one keeps its note, so it is still
    // listed and still counted as something a human has to close.
    let note = row.last_error.expect("a partial delivery keeps its note");
    assert!(note.contains("blind@example.com"), "{note}");
    let listed = outbox::unfinished_rows(&store, ACCOUNT).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
    let counts = outbox::counts(&store, ACCOUNT).unwrap();
    assert_eq!(counts.partial, 1);
    assert_eq!(counts.open, 0);
    assert_eq!(counts.failed, 0);
    assert_eq!(counts.total(), 1);
}

/// A recipient that can still be delivered to keeps the row submittable, and
/// the one that already answered 250 is not attempted again.
#[test]
fn only_the_undelivered_recipients_are_retried() {
    let account = Account::new();
    let id = enqueue(&account, "<retry-the-rest@example.com>", Some(SENT));
    let (store, blobs) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();

    let state = outbox::record_submission(
        &store,
        &blobs,
        id,
        &SubmitOutcome::PerRecipient(RecipientVerdicts {
            delivered: vec!["bob@example.com".to_string()],
            retryable: vec![(
                "blind@example.com".to_string(),
                "451 try again later".to_string(),
            )],
            ..Default::default()
        }),
    )
    .unwrap();

    assert_eq!(state, OutboxState::PendingSend);
    let row = outbox::load(&store, id).unwrap().unwrap();
    assert_eq!(row.attempts, 1, "the backoff counter moved");
    assert_eq!(
        row.submission_started_at, None,
        "nothing was accepted for the outstanding recipient, so the row stays decidable"
    );
    let envelope = row.envelope.unwrap();
    assert_eq!(
        envelope.outstanding(),
        vec![("blind@example.com".to_string(), RecipientRole::Bcc)],
        "the delivered recipient is never submitted again"
    );

    // The resume hands it back, and the second pass settles it.
    let sweep = outbox::sweep_pending_sends(&store, ACCOUNT).unwrap();
    assert_eq!(sweep.resubmittable.len(), 1);
    outbox::mark_submission_started(&store, id).unwrap();
    let state = outbox::record_submission(
        &store,
        &blobs,
        id,
        &SubmitOutcome::PerRecipient(RecipientVerdicts {
            delivered: vec!["blind@example.com".to_string()],
            ..Default::default()
        }),
    )
    .unwrap();
    assert_eq!(state, OutboxState::SentPendingAppend);
    let envelope = envelope_of(&account, id);
    assert_eq!(
        envelope.delivered,
        vec![
            "bob@example.com".to_string(),
            "blind@example.com".to_string()
        ],
        "each recipient took the message exactly once"
    );
    assert_eq!(
        envelope.partial_note(),
        None,
        "everybody got it in the end, so there is nothing to report"
    );
}

/// Nothing was delivered and nothing will be: the row stops, visibly, without
/// a human having to notice it looping.
#[test]
fn a_message_every_recipient_refused_reaches_a_terminal_state() {
    let account = Account::new();
    let id = enqueue(&account, "<all-refused@example.com>", Some(SENT));
    let (store, blobs) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();

    let state = outbox::record_submission(
        &store,
        &blobs,
        id,
        &SubmitOutcome::PerRecipient(RecipientVerdicts {
            rejected: vec![
                ("bob@example.com".to_string(), "550 unknown".to_string()),
                ("blind@example.com".to_string(), "550 unknown".to_string()),
            ],
            ..Default::default()
        }),
    )
    .unwrap();

    assert_eq!(state, OutboxState::Failed);
    let sweep = outbox::sweep_pending_sends(&store, ACCOUNT).unwrap();
    assert!(
        sweep.resubmittable.is_empty() && sweep.stranded.is_empty(),
        "a terminal row is not swept again"
    );
    let row = outbox::load(&store, id).unwrap().unwrap();
    assert!(row.last_error.unwrap().contains("bob@example.com"));
}

/// One recipient took the message, another never answered: the unknown one is
/// what decides, so the row parks for a human. What it took is recorded, so
/// the retry a human orders does not deliver twice.
#[test]
fn a_recipient_with_no_verdict_parks_the_row_and_a_retry_skips_the_delivered() {
    let account = Account::new();
    let id = enqueue(&account, "<no-verdict@example.com>", Some(SENT));
    let (store, blobs) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();

    let state = outbox::record_submission(
        &store,
        &blobs,
        id,
        &SubmitOutcome::PerRecipient(RecipientVerdicts {
            delivered: vec!["bob@example.com".to_string()],
            ambiguous: vec![(
                "blind@example.com".to_string(),
                "connection reset after DATA".to_string(),
            )],
            ..Default::default()
        }),
    )
    .unwrap();

    assert_eq!(state, OutboxState::Failed);
    assert!(outbox::sweep_pending_sends(&store, ACCOUNT)
        .unwrap()
        .resubmittable
        .is_empty());

    // The human decides the blind recipient never got it and retries.
    outbox::retry(&store, id).unwrap();
    let envelope = envelope_of(&account, id);
    assert_eq!(
        envelope.outstanding(),
        vec![("blind@example.com".to_string(), RecipientRole::Bcc)],
        "the recipient that answered 250 is never in a retry"
    );
}

/// The crash window per-recipient recording opens: the verdicts are committed
/// and the state transition is not. The marker is still set, so the row is
/// parked rather than re-sent, and what was delivered is still known.
///
/// What this pins is the recovery, not `record_per_recipient`'s commit
/// ordering: the interleaving is written out by hand here rather than driven
/// through the recorder. Merging the verdict write and the state transition
/// into one transaction would leave this test green, and in the safer
/// direction, because it closes the window this test stands in.
#[test]
fn a_crash_between_the_verdicts_and_the_transition_parks_the_row() {
    let account = Account::new();
    let id = enqueue(&account, "<crash-mid-record@example.com>", Some(SENT));
    {
        let (store, _) = account.open();
        outbox::mark_submission_started(&store, id).unwrap();
        // What `record_submission` commits first, on its own.
        let mut envelope = envelope_of(&account, id);
        envelope.record_delivered("bob@example.com");
        store
            .conn()
            .execute(
                "UPDATE outbox SET envelope = ?2 WHERE id = ?1",
                rusqlite::params![id, envelope.encode()],
            )
            .unwrap();
    }

    // ---- kill -9 here. ----
    let (store, _) = account.open();
    let sweep = outbox::sweep_pending_sends(&store, ACCOUNT).unwrap();
    assert_eq!(sweep.stranded, vec![id]);
    assert_eq!(state_of(&account, id), OutboxState::Failed);
    let envelope = envelope_of(&account, id);
    assert!(envelope.is_delivered("bob@example.com"));
    outbox::retry(&store, id).unwrap();
    assert_eq!(
        envelope_of(&account, id).outstanding(),
        vec![("blind@example.com".to_string(), RecipientRole::Bcc)],
        "even the re-armed row knows who already has it"
    );
}

/// The envelope encoding is what all of this survives a restart in, so it has
/// to round-trip, and a file written before #0063 has to read as "nothing
/// recorded yet" rather than fail.
#[test]
fn the_envelope_encoding_carries_the_verdicts_and_stays_backwards_readable() {
    let mut envelope = Envelope {
        from: "alice@example.com".into(),
        recipients: vec![
            ("\"Doe, Jane\" <jane@example.com>".into(), RecipientRole::To),
            ("blind@example.com".into(), RecipientRole::Bcc),
        ],
        draft_key: Some("id:2026-08-06-note".into()),
        graph_draft: Some("AAMkAD-x_y=".into()),
        ..Default::default()
    };
    envelope.record_delivered("\"Doe, Jane\" <jane@example.com>");
    envelope.record_rejected("blind@example.com", "550 no\nsuch\tmailbox");

    let decoded = Envelope::decode(&envelope.encode());
    assert_eq!(decoded.from, envelope.from);
    assert_eq!(decoded.recipients, envelope.recipients);
    assert_eq!(decoded.draft_key, envelope.draft_key);
    assert_eq!(decoded.graph_draft, envelope.graph_draft);
    assert_eq!(
        decoded.delivered,
        vec!["\"Doe, Jane\" <jane@example.com>".to_string()]
    );
    assert_eq!(
        decoded.rejected,
        vec![(
            "blind@example.com".to_string(),
            "550 no such mailbox".to_string()
        )],
        "a reason cannot smuggle a line break into the encoding"
    );

    let old = Envelope::decode("from:alice@example.com\nto:bob@example.com");
    assert!(
        old.delivered.is_empty()
            && old.rejected.is_empty()
            && old.draft_key.is_none()
            && old.graph_draft.is_none()
    );
    assert_eq!(
        old.outstanding(),
        vec![("bob@example.com".to_string(), RecipientRole::To)],
        "a row queued before the verdicts existed is entirely outstanding"
    );
}

// ---------------------------------------------------------------------------
// Whether a retry may deliver twice (PERSO-330)
// ---------------------------------------------------------------------------

/// A row of [`envelope`] submitted once with `verdicts`, as the pass left it.
///
/// Queued a day and a minute before the pass, so a pass that reached no
/// server parks the row, as every such pass did before the drains retried
/// one for a day ([`queued_a_day_ago`]): these tests are about that parked
/// row.
fn submitted(verdicts: RecipientVerdicts) -> (Account, i64) {
    let account = Account::new();
    let id = enqueue(&account, "<retry-twice@example.com>", Some(SENT));
    let (store, blobs) = account.open();
    queued_a_day_ago(&store, id);
    outbox::mark_submission_started(&store, id).unwrap();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::PerRecipient(verdicts)).unwrap();
    (account, id)
}

fn row_of(account: &Account, id: i64) -> outbox::OutboxRow {
    let (store, _) = account.open();
    outbox::load(&store, id).unwrap().unwrap()
}

fn pair(address: &str, reason: &str) -> (String, String) {
    (address.to_string(), reason.to_string())
}

const REFUSED: &str =
    "could not connect to smtp.example.com:587: connection refused; nothing was sent";

/// Every recipient refused with a 5xx: a retry re-sends to nobody.
#[test]
fn a_row_every_recipient_refused_cannot_be_delivered_twice() {
    let (account, id) = submitted(RecipientVerdicts {
        rejected: vec![
            pair("bob@example.com", "550 unknown"),
            pair("blind@example.com", "550 unknown"),
        ],
        ..Default::default()
    });
    let row = row_of(&account, id);
    assert_eq!(row.state, OutboxState::Failed);
    assert!(!row.may_be_delivered());
}

/// The deadline fired with no verdict for one recipient, and the one after it
/// was never tried: a retry re-sends to the first, who may hold it.
#[test]
fn a_row_a_deadline_parked_may_be_delivered_twice() {
    let (account, id) = submitted(RecipientVerdicts {
        ambiguous: vec![pair(
            "bob@example.com",
            "no answer from the SMTP server within 150s; it may have taken the message",
        )],
        retryable: vec![pair(
            "blind@example.com",
            "not sent: the SMTP server stopped answering",
        )],
        ..Default::default()
    });
    let row = row_of(&account, id);
    assert_eq!(row.state, OutboxState::Failed);
    assert!(row.may_be_delivered());
}

/// No recipient was reached: the row is parked as before, and a retry cannot
/// deliver twice.
#[test]
fn a_row_that_never_reached_the_server_cannot_be_delivered_twice() {
    let (account, id) = submitted(RecipientVerdicts {
        unsent: vec![
            pair("bob@example.com", REFUSED),
            pair("blind@example.com", REFUSED),
        ],
        ..Default::default()
    });
    let row = row_of(&account, id);
    assert_eq!(row.state, OutboxState::Failed);
    assert!(row.submission_started_at.is_some(), "parked as before");
    assert!(!row.may_be_delivered());
    assert_eq!(
        row.envelope.unwrap().unsent,
        vec![
            "bob@example.com".to_string(),
            "blind@example.com".to_string()
        ]
    );
}

#[test]
fn a_row_with_no_verdict_beside_an_unreached_recipient_may_be_delivered_twice() {
    let (account, id) = submitted(RecipientVerdicts {
        ambiguous: vec![pair("bob@example.com", "connection reset after DATA")],
        unsent: vec![pair("blind@example.com", REFUSED)],
        ..Default::default()
    });
    assert!(row_of(&account, id).may_be_delivered());
}

/// One recipient took it and the other was never reached: a retry re-sends
/// only to the one who has nothing.
#[test]
fn a_row_delivered_to_one_and_unreached_for_the_other_cannot_be_delivered_twice() {
    let (account, id) = submitted(RecipientVerdicts {
        delivered: vec!["bob@example.com".to_string()],
        unsent: vec![pair("blind@example.com", REFUSED)],
        ..Default::default()
    });
    let row = row_of(&account, id);
    assert_eq!(row.state, OutboxState::Failed);
    assert!(!row.may_be_delivered());
}

/// The accepted imprecision: a 4xx beside an unreached recipient warns,
/// though nothing was sent, since the envelope does not record the 4xx.
#[test]
fn a_row_with_a_4xx_beside_an_unreached_recipient_still_warns() {
    let (account, id) = submitted(RecipientVerdicts {
        retryable: vec![pair("bob@example.com", "451 try again later")],
        unsent: vec![pair("blind@example.com", REFUSED)],
        ..Default::default()
    });
    assert!(row_of(&account, id).may_be_delivered());
}

/// A send the daemon died inside: nobody knows what the server took.
#[test]
fn a_row_a_crashed_send_parked_may_be_delivered_twice() {
    let account = Account::new();
    let id = enqueue(&account, "<crashed@example.com>", Some(SENT));
    let (store, _) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();
    assert_eq!(
        outbox::sweep_pending_sends(&store, ACCOUNT)
            .unwrap()
            .stranded,
        vec![id]
    );
    assert!(row_of(&account, id).may_be_delivered());
}

/// A row whose envelope has no `unsent` line, one an older build parked or
/// wrote back, warns as it always did, whatever its reason says.
#[test]
fn a_row_without_the_unsent_line_may_be_delivered_twice() {
    let (account, id) = submitted(RecipientVerdicts {
        unsent: vec![
            pair("bob@example.com", REFUSED),
            pair("blind@example.com", REFUSED),
        ],
        ..Default::default()
    });
    let (store, _) = account.open();
    let old_text: String = envelope_of(&account, id)
        .encode()
        .lines()
        .filter(|line| !line.starts_with("unsent:"))
        .collect::<Vec<_>>()
        .join("\n");
    store
        .conn()
        .execute(
            "UPDATE outbox SET envelope = ?2 WHERE id = ?1",
            rusqlite::params![id, old_text],
        )
        .unwrap();
    assert!(row_of(&account, id).may_be_delivered());
}

/// Each pass replaces the unsent list: a recipient unreached on the first
/// pass and without a verdict on the retry is no longer counted unsent.
#[test]
fn each_pass_replaces_the_unsent_list() {
    let (account, id) = submitted(RecipientVerdicts {
        unsent: vec![
            pair("bob@example.com", REFUSED),
            pair("blind@example.com", REFUSED),
        ],
        ..Default::default()
    });
    let (store, blobs) = account.open();
    outbox::retry(&store, id).unwrap();
    outbox::mark_submission_started(&store, id).unwrap();
    outbox::record_submission(
        &store,
        &blobs,
        id,
        &SubmitOutcome::PerRecipient(RecipientVerdicts {
            ambiguous: vec![pair("bob@example.com", "connection reset after DATA")],
            unsent: vec![pair("blind@example.com", REFUSED)],
            ..Default::default()
        }),
    )
    .unwrap();
    let row = row_of(&account, id);
    assert_eq!(
        row.envelope.as_ref().unwrap().unsent,
        vec!["blind@example.com".to_string()]
    );
    assert!(row.may_be_delivered());
}

/// An older build's retry clears the state and the marker and leaves the
/// envelope, so its `unsent` lines outlive their pass; if that resend then
/// dies mid-DATA, the row is parked again with the old lines beside a new
/// marker, and they no longer say anything about it: the row warns.
#[test]
fn unsent_lines_of_an_earlier_pass_do_not_hide_a_resend_that_died() {
    let (account, id) = submitted(RecipientVerdicts {
        unsent: vec![
            pair("bob@example.com", REFUSED),
            pair("blind@example.com", REFUSED),
        ],
        ..Default::default()
    });
    let first_marker = row_of(&account, id).submission_started_at.unwrap();
    let (store, _) = account.open();
    // What an older build's `retry` writes: no envelope change.
    store
        .conn()
        .execute(
            "UPDATE outbox SET state = 'pending_send', last_error = NULL,
             submission_started_at = NULL WHERE id = ?1",
            [id],
        )
        .unwrap();
    // Its resend marks the row and dies inside DATA, which a later sweep
    // parks; the marker is another second than the first one's.
    store
        .conn()
        .execute(
            "UPDATE outbox SET submission_started_at = ?2 WHERE id = ?1",
            rusqlite::params![id, first_marker + 7],
        )
        .unwrap();
    assert_eq!(
        outbox::sweep_pending_sends(&store, ACCOUNT)
            .unwrap()
            .stranded,
        vec![id]
    );
    let row = row_of(&account, id);
    assert_eq!(row.state, OutboxState::Failed);
    assert!(
        !row.envelope.as_ref().unwrap().unsent.is_empty(),
        "the older build left the lines"
    );
    assert!(row.may_be_delivered());
}

/// The `unsent` line round-trips, and a decoder skips a line kind it does not
/// know, which is the rule an older build's decoder applies to `unsent:`.
#[test]
fn the_unsent_line_round_trips_and_an_unknown_line_is_skipped() {
    let mut envelope = self::envelope();
    envelope.unsent = vec!["blind@example.com".to_string()];
    envelope.unsent_at = Some(1_790_000_000);
    let encoded = envelope.encode();
    assert!(encoded.contains("\nunsent:blind@example.com"), "{encoded}");
    assert!(encoded.contains("\nunsent-at:1790000000"), "{encoded}");
    assert_eq!(Envelope::decode(&encoded), envelope);

    let later = format!("{}\nkind-of-a-later-build:x", self::envelope().encode());
    assert_eq!(Envelope::decode(&later), self::envelope());
}

// ---------------------------------------------------------------------------
// A send that never reached the server is retried for a day (PERSO-330)
// ---------------------------------------------------------------------------

/// Move the row's `created`, when it was queued, back a day and a minute:
/// its day of retries is over.
fn queued_a_day_ago(store: &Store, id: i64) {
    store
        .conn()
        .execute(
            "UPDATE outbox SET created = created - ?2 WHERE id = ?1",
            rusqlite::params![id, 24 * 3600 + 60],
        )
        .unwrap();
}

/// A pass whose every recipient the transport never reached.
fn unreached_by_both() -> SubmitOutcome {
    SubmitOutcome::PerRecipient(RecipientVerdicts {
        unsent: vec![
            pair("bob@example.com", REFUSED),
            pair("blind@example.com", REFUSED),
        ],
        ..Default::default()
    })
}

/// Nothing reached the server, so a later drain sends the row on its own:
/// it stays queued one attempt older, its marker cleared so the sweep hands
/// it back, its reason saying nothing was sent, and a restart keeps when it
/// was queued, its attempts and its backoff.
#[test]
fn a_pass_that_reached_no_server_keeps_the_row_queued_for_the_drains() {
    let account = Account::new();
    let id = enqueue(&account, "<offline@example.com>", Some(SENT));
    let (store, blobs) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();

    let state = outbox::record_submission(&store, &blobs, id, &unreached_by_both()).unwrap();

    assert_eq!(state, OutboxState::PendingSend);
    let row = row_of(&account, id);
    assert_eq!(row.attempts, 1, "under the backoff");
    assert_eq!(row.submission_started_at, None);
    assert!(
        row.last_error
            .as_deref()
            .is_some_and(|e| e.contains("not sent to") && e.contains("nothing was sent")),
        "{:?}",
        row.last_error
    );
    assert!(!row.may_be_delivered());

    // ---- restart: the sweep reads all of it out of the file. ----
    let (store, _) = account.open();
    let reopened = outbox::load(&store, id).unwrap().unwrap();
    assert_eq!(
        (reopened.created, reopened.updated, reopened.attempts),
        (row.created, row.updated, row.attempts)
    );
    let sweep = outbox::sweep_pending_sends(&store, ACCOUNT).unwrap();
    assert!(sweep.stranded.is_empty());
    assert_eq!(
        sweep.resubmittable.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![id]
    );
}

/// One recipient took the message and the other was never reached: the row
/// stays queued for the other alone, so its retry cannot reach the first a
/// second time.
#[test]
fn a_partly_delivered_row_whose_rest_was_never_reached_is_retried_for_the_rest() {
    let account = Account::new();
    let id = enqueue(&account, "<half-offline@example.com>", Some(SENT));
    let (store, blobs) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();

    let state = outbox::record_submission(
        &store,
        &blobs,
        id,
        &SubmitOutcome::PerRecipient(RecipientVerdicts {
            delivered: vec!["bob@example.com".to_string()],
            unsent: vec![pair("blind@example.com", REFUSED)],
            ..Default::default()
        }),
    )
    .unwrap();

    assert_eq!(state, OutboxState::PendingSend);
    assert_eq!(
        envelope_of(&account, id).outstanding(),
        vec![("blind@example.com".to_string(), RecipientRole::Bcc)]
    );
}

/// A recipient with no verdict may hold the message, so the row is parked
/// for the user and never sent again on its own, though the other recipient
/// was never reached and the day is not over: the drains retry only a send
/// whose every recipient still owed was never reached.
#[test]
fn a_pass_with_no_verdict_beside_an_unreached_recipient_is_parked_and_not_retried() {
    let account = Account::new();
    let id = enqueue(&account, "<silent-and-offline@example.com>", Some(SENT));
    let (store, blobs) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();

    let state = outbox::record_submission(
        &store,
        &blobs,
        id,
        &SubmitOutcome::PerRecipient(RecipientVerdicts {
            ambiguous: vec![pair("bob@example.com", "connection reset after DATA")],
            unsent: vec![pair("blind@example.com", REFUSED)],
            ..Default::default()
        }),
    )
    .unwrap();

    assert_eq!(state, OutboxState::Failed);
    let row = row_of(&account, id);
    assert!(
        row.submission_started_at.is_some(),
        "may have been delivered"
    );
    assert!(row.may_be_delivered());
    let sweep = outbox::sweep_pending_sends(&store, ACCOUNT).unwrap();
    assert!(sweep.resubmittable.is_empty() && sweep.stranded.is_empty());
    assert_eq!(state_of(&account, id), OutboxState::Failed);
}

/// A pass that reaches no server a day after the send was queued parks the
/// row as failed, as such a pass always did: nothing leaves more than a day
/// after it was written. The row says its retries stopped, which is what
/// every client tells the user, and `mp outbox retry` takes that back, so the
/// pass the retry starts records its own end.
#[test]
fn a_pass_that_reached_no_server_a_day_after_queueing_parks_the_row() {
    let account = Account::new();
    let id = enqueue(&account, "<offline-for-a-day@example.com>", Some(SENT));
    let (store, blobs) = account.open();
    queued_a_day_ago(&store, id);
    outbox::mark_submission_started(&store, id).unwrap();

    let state = outbox::record_submission(&store, &blobs, id, &unreached_by_both()).unwrap();

    assert_eq!(state, OutboxState::Failed);
    let row = row_of(&account, id);
    assert!(!row.may_be_delivered(), "nothing was sent");
    assert!(
        row.last_error
            .as_deref()
            .is_some_and(|e| e.contains("nothing was sent")),
        "{:?}",
        row.last_error
    );
    assert!(row.retry_stopped(), "the clients say the retries stopped");
    assert!(envelope_of(&account, id).retry_stopped.is_some());

    outbox::retry(&store, id).unwrap();

    assert_eq!(state_of(&account, id), OutboxState::PendingSend);
    assert_eq!(
        envelope_of(&account, id).retry_stopped,
        None,
        "the retried row's retries have not stopped"
    );
}

/// A row still queued for its retries when its day ends, the machine shut or
/// offline since, is parked by the next sweep and never handed to the
/// transport: it would leave more than a day after it was written. It is
/// parked as the pass that never reached the server would have parked it,
/// that pass's marker back on it, so a send of its draft is refused as it
/// is for that row, and a retry cannot deliver it twice.
#[test]
fn a_queued_row_whose_day_is_over_is_parked_by_the_sweep_and_not_sent() {
    let account = Account::new();
    let id = enqueue_draft(&account, "<offline-overnight@example.com>", "id:overnight").unwrap();
    let (store, blobs) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();
    let marker = row_of(&account, id).submission_started_at;
    assert_eq!(
        outbox::record_submission(&store, &blobs, id, &unreached_by_both()).unwrap(),
        OutboxState::PendingSend
    );

    queued_a_day_ago(&store, id);
    let sweep = outbox::sweep_pending_sends(&store, ACCOUNT).unwrap();

    assert!(
        sweep.resubmittable.is_empty(),
        "never handed to the transport"
    );
    let row = row_of(&account, id);
    assert_eq!(row.state, OutboxState::Failed);
    assert_eq!(row.submission_started_at, marker);
    assert!(!row.may_be_delivered());
    let refused = outbox::refuse_a_finished_draft(&store, ACCOUNT, "id:overnight", None)
        .expect_err("its draft is held as the parked row's is");
    let text = refused.to_string();
    assert!(
        text.contains(&format!(
            "this draft's last send (<offline-overnight@example.com>, outbox row {id}) never \
             reached the server, so nothing was sent; send it as the same message with \
             `mp outbox retry {id}`"
        )),
        "{text}"
    );
    assert!(!text.contains("may have reached"), "{text}");
}

// ---------------------------------------------------------------------------
// The admission gate (#0063)
// ---------------------------------------------------------------------------

/// Queue a submission the way a draft send does: keyed on the draft.
fn enqueue_draft(account: &Account, message_id: &str, draft: &str) -> anyhow::Result<i64> {
    let (store, blobs) = account.open();
    outbox::enqueue(
        &store,
        &blobs,
        ACCOUNT,
        Some(SENT),
        message_id,
        &raw(message_id),
        &Envelope {
            draft_key: Some(draft.to_string()),
            ..envelope()
        },
    )
}

/// One draft is one message however many times send is pressed: every build
/// mints a fresh Message-ID, so the draft key is the only thing the second
/// submission shares with the first.
#[test]
fn a_second_submission_of_the_same_draft_is_refused_while_the_first_is_open() {
    let account = Account::new();
    let first = enqueue_draft(&account, "<first-build@example.com>", "id:note-1").unwrap();

    let refused = enqueue_draft(&account, "<second-build@example.com>", "id:note-1")
        .expect_err("the same draft must not be queued twice");
    assert!(outbox::is_already_in_flight(&refused), "{refused:#}");
    assert!(refused.to_string().contains(&first.to_string()));

    // A different draft is not affected.
    enqueue_draft(&account, "<other-draft@example.com>", "id:note-2").unwrap();

    // Nor is a submission that names no draft at all (an RSVP reply).
    enqueue(&account, "<rsvp@example.com>", Some(SENT));

    // Once the first row is out of the outbox's hands, a deliberate re-send is
    // the user's business again.
    let (store, blobs) = account.open();
    outbox::record_submission(
        &store,
        &blobs,
        first,
        &SubmitOutcome::Ambiguous("lost".into()),
    )
    .unwrap();
    enqueue_draft(&account, "<third-build@example.com>", "id:note-1")
        .expect("a failed row is a human's problem, not a lock");
}

/// The second guard behind retiring a resumed send's draft file (#0063
/// review): a draft whose newest row is `done` is refused, unless the file
/// carries that row's `Message-ID`, which is what a deliberate re-send after a
/// partial delivery looks like. A `failed` newest row does not block.
#[test]
fn a_draft_whose_newest_row_is_done_is_refused_unless_it_names_that_send() {
    let account = Account::new();
    let mid = "<sent-once@example.com>";
    let id = enqueue_draft(&account, mid, "id:note-1").unwrap();
    let (store, blobs) = account.open();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();
    store
        .conn()
        .execute("UPDATE outbox SET state = 'done' WHERE id = ?1", [id])
        .unwrap();

    let refused = outbox::refuse_a_finished_draft(&store, ACCOUNT, "id:note-1", None)
        .expect_err("a file a resume could not retire is not sent twice");
    assert!(outbox::is_already_in_flight(&refused), "{refused:#}");
    assert!(refused.to_string().contains(mid), "{refused:#}");
    outbox::refuse_a_finished_draft(&store, ACCOUNT, "id:note-1", Some("<older@example.com>"))
        .expect_err("a file naming another send is not this one");

    outbox::refuse_a_finished_draft(&store, ACCOUNT, "id:note-1", Some(mid))
        .expect("the file the send marked, re-approved by hand");
    outbox::refuse_a_finished_draft(&store, ACCOUNT, "id:note-2", None)
        .expect("another draft is not affected");

    let retry = enqueue_draft(&account, "<second@example.com>", "id:note-1").unwrap();
    let (store, blobs) = account.open();
    outbox::record_submission(
        &store,
        &blobs,
        retry,
        &SubmitOutcome::Ambiguous("lost".into()),
    )
    .unwrap();
    outbox::refuse_a_finished_draft(&store, ACCOUNT, "id:note-1", None)
        .expect("the newest row failed: a human's call");
}

/// A draft whose newest row failed after its send started is refused (#0063
/// review of b1952fc4): that send may have reached its recipients, and only
/// the row can resend it under the same `Message-ID` or release the draft.
/// Discarding the row is how the user frees it.
#[test]
fn a_draft_whose_last_send_may_have_arrived_is_refused_until_its_row_is_settled() {
    let account = Account::new();
    let mid = "<maybe-sent@example.com>";
    let id = enqueue_draft(&account, mid, "id:note-3").unwrap();
    let (store, blobs) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();
    outbox::record_submission(
        &store,
        &blobs,
        id,
        &SubmitOutcome::Ambiguous("no verdict".into()),
    )
    .unwrap();
    let row = outbox::load(&store, id).unwrap().unwrap();
    assert_eq!(row.state, outbox::OutboxState::Failed);
    assert!(row.submission_started_at.is_some());

    let refused = outbox::refuse_a_finished_draft(&store, ACCOUNT, "id:note-3", None)
        .expect_err("a send that may have arrived is not sent again under a new id");
    assert!(outbox::is_already_in_flight(&refused), "{refused:#}");
    let text = refused.to_string();
    assert!(text.contains("may have reached its recipients"), "{text}");
    assert!(text.contains(&format!("mp outbox retry {id}")), "{text}");
    assert!(text.contains(&format!("mp outbox discard {id}")), "{text}");

    outbox::discard(&store, &blobs, id).unwrap();
    outbox::refuse_a_finished_draft(&store, ACCOUNT, "id:note-3", None)
        .expect("a discarded row releases the draft");
}

/// The gate compares a key that has been through the envelope encoding with
/// one that has not, so both sides have to be flattened the same way. A draft
/// with no frontmatter `id:` is keyed by its path, and a path may hold a tab,
/// a newline or a trailing space (#0063 review).
#[test]
fn a_draft_key_holding_a_control_character_still_matches_its_stored_form() {
    let account = Account::new();
    let key = "path:/drafts/odd\tname \n.md";
    enqueue_draft(&account, "<first-build@example.com>", key).unwrap();

    let refused = enqueue_draft(&account, "<second-build@example.com>", key)
        .expect_err("the flattening must not lose the gate");
    assert!(outbox::is_already_in_flight(&refused), "{refused:#}");
}

/// The read side of the admission gate: a delete asks whether an active
/// submission still holds a draft before pulling its file (#0073). A
/// `pending_send` row answers yes for its own key and no for another, and a
/// finished row does not pin the draft at all.
#[test]
fn active_submission_for_draft_finds_the_pending_row_and_only_it() {
    let account = Account::new();
    let id = enqueue_draft(&account, "<queued@example.com>", "id:note-1").unwrap();
    let (store, _) = account.open();

    let held =
        outbox::active_submission_for_draft(&store, ACCOUNT, &["id:note-1".to_string()]).unwrap();
    assert_eq!(held, Some((id, OutboxState::PendingSend)));

    // A different draft is not held by this row.
    assert_eq!(
        outbox::active_submission_for_draft(&store, ACCOUNT, &["id:other".to_string()]).unwrap(),
        None
    );

    // The path fallback form is matched too, when that is what a send enqueued.
    let path_id = enqueue_draft(&account, "<queued2@example.com>", "path:/drafts/x.md").unwrap();
    let (store, _) = account.open();
    assert_eq!(
        outbox::active_submission_for_draft(
            &store,
            ACCOUNT,
            &["id:x".to_string(), "path:/drafts/x.md".to_string()]
        )
        .unwrap(),
        Some((path_id, OutboxState::PendingSend))
    );
}

// ---------------------------------------------------------------------------
// The sent draft's server copy (#0143)
// ---------------------------------------------------------------------------

/// A row queued for a mirrored draft, which names the draft's copy in the
/// server's Drafts folder on its envelope.
fn enqueue_mirrored(account: &Account, message_id: &str, target: Option<&str>) -> i64 {
    let (store, blobs) = account.open();
    let mut envelope = envelope();
    envelope.draft_copy = Some(("Drafts".to_string(), "<mp-draft.1@example.com>".to_string()));
    outbox::enqueue(
        &store,
        &blobs,
        ACCOUNT,
        target,
        message_id,
        &raw(message_id),
        &envelope,
    )
    .unwrap()
}

fn queued_draft_deletes(account: &Account) -> Vec<mailypoppins::ops::ServerOp> {
    let (store, _) = account.open();
    mailypoppins::pending_ops::queued_ops(&store, ACCOUNT)
        .unwrap()
        .into_iter()
        .map(|row| row.op)
        .filter(|op| matches!(op, mailypoppins::ops::ServerOp::DeleteDraft { .. }))
        .collect()
}

/// The draft copy rides the envelope through an encode and a decode, which is
/// what carries it across a store rebuild with the row.
#[test]
fn the_draft_copy_round_trips_through_the_envelope() {
    let mut envelope = envelope();
    envelope.draft_copy = Some(("Entwürfe".to_string(), "<mp-draft.9@x>".to_string()));
    assert_eq!(Envelope::decode(&envelope.encode()), envelope);
}

/// A send that reached every recipient queues the delete of the draft's
/// server copy as it leaves `pending_send`, on both transitions out of it.
#[test]
fn a_send_to_every_recipient_queues_the_delete_of_the_draft_copy() {
    for target in [Some(SENT), None] {
        let account = Account::new();
        let id = enqueue_mirrored(&account, "<all@example.com>", target);
        let (store, blobs) = account.open();
        outbox::mark_submission_started(&store, id).unwrap();
        outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();
        assert_eq!(
            queued_draft_deletes(&account),
            vec![mailypoppins::ops::ServerOp::DeleteDraft {
                mailbox: "Drafts".to_string(),
                message_id: "<mp-draft.1@example.com>".to_string(),
                uid: None,
                uidvalidity: None,
            }],
            "target {target:?}"
        );
    }
}

/// A send one recipient refused keeps the draft copy, as it keeps the file,
/// and a row with no draft copy queues nothing.
#[test]
fn a_partial_send_or_a_draft_never_mirrored_queues_no_delete() {
    let account = Account::new();
    let id = enqueue_mirrored(&account, "<partial@example.com>", Some(SENT));
    let (store, blobs) = account.open();
    outbox::mark_submission_started(&store, id).unwrap();
    outbox::record_submission(
        &store,
        &blobs,
        id,
        &one_of_two("bob@example.com", "blind@example.com", "550 no"),
    )
    .unwrap();
    assert!(queued_draft_deletes(&account).is_empty());

    let plain = Account::new();
    let id = enqueue(&plain, "<plain@example.com>", Some(SENT));
    let (store, blobs) = plain.open();
    outbox::mark_submission_started(&store, id).unwrap();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();
    assert!(queued_draft_deletes(&plain).is_empty());
}

// ---------------------------------------------------------------------------
// A discarded invitation version some recipient may hold (PERSO-304)
// ---------------------------------------------------------------------------

/// An update of an invitation `alice` organised, as the outbox queues it.
fn invitation(message_id: &str) -> Vec<u8> {
    format!(
        "From: alice@example.com\r\n\
         To: bob@example.com\r\n\
         Subject: Budget review\r\n\
         Date: Mon, 01 Jan 2024 12:00:00 +0000\r\n\
         Message-ID: {message_id}\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/alternative; boundary=\"b\"\r\n\
         \r\n\
         --b\r\n\
         Content-Type: text/plain; charset=UTF-8\r\n\
         \r\n\
         The invitation was updated.\r\n\
         --b\r\n\
         Content-Type: text/calendar; method=REQUEST; charset=UTF-8\r\n\
         \r\n\
         BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//test//EN\r\n\
         METHOD:REQUEST\r\n\
         BEGIN:VEVENT\r\n\
         UID:review-1@example.com\r\n\
         SEQUENCE:1\r\n\
         DTSTAMP:20240101T120000Z\r\n\
         DTSTART:20240110T090000Z\r\n\
         DTEND:20240110T100000Z\r\n\
         SUMMARY:Budget review\r\n\
         ORGANIZER:mailto:alice@example.com\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:bob@example.com\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n\
         --b--\r\n"
    )
    .into_bytes()
}

/// An invitation update queued for `target` (with `draft` as its draft key)
/// whose submission came back with no verdict, so Bob may hold it: the row,
/// parked in `failed`.
fn parked_invitation(
    account: &Account,
    message_id: &str,
    target: Option<&str>,
    draft: Option<&str>,
) -> i64 {
    let (store, blobs) = account.open();
    let id = outbox::enqueue(
        &store,
        &blobs,
        ACCOUNT,
        target,
        message_id,
        &invitation(message_id),
        &Envelope {
            draft_key: draft.map(str::to_string),
            ..envelope()
        },
    )
    .unwrap();
    outbox::mark_submission_started(&store, id).unwrap();
    outbox::record_submission(
        &store,
        &blobs,
        id,
        &SubmitOutcome::Ambiguous("connection reset".into()),
    )
    .unwrap();
    assert_eq!(state_of(account, id), OutboxState::Failed);
    id
}

/// The UIDs of the account's local Sent copies of `message_id`.
fn local_sent_copies(store: &Store, message_id: &str) -> Vec<i64> {
    let mut stmt = store
        .conn()
        .prepare(
            "SELECT uid FROM messages WHERE account = ?1 AND mailbox = 'sent'
             AND message_id = ?2 ORDER BY uid",
        )
        .unwrap();
    stmt.query_map(rusqlite::params![ACCOUNT, message_id], |row| row.get(0))
        .unwrap()
        .collect::<Result<Vec<i64>, _>>()
        .unwrap()
}

/// How many agenda rows the account's invitation makes.
fn agenda_rows(store: &Store, blobs: &BlobStore) -> usize {
    mailypoppins::agenda::load_events_for_account(store, blobs, ACCOUNT, "alice@example.com", &[])
        .len()
}

/// Whether `mp outbox list` and the outbox badge show nothing.
fn outbox_looks_empty(store: &Store) -> bool {
    outbox::unfinished_rows(store, ACCOUNT).unwrap().is_empty()
        && outbox::counts(store, ACCOUNT).unwrap().total() == 0
}

/// A discarded invitation version Bob may hold stays on the agenda at once,
/// leaves the outbox views, and the next pass files it in the server's Sent
/// folder, where a store rebuilt from the server finds it; the server copy
/// and the local one are one row, before and after the sync that lists it.
#[tokio::test]
async fn a_discarded_version_someone_may_hold_is_filed_in_sent_by_the_next_pass() {
    let account = Account::new();
    let mid = "<update-1@example.com>";
    let id = parked_invitation(&account, mid, Some(SENT), None);
    let (store, blobs) = account.open();

    assert!(
        outbox::discard(&store, &blobs, id).unwrap(),
        "the version is kept"
    );
    let row = outbox::load(&store, id)
        .unwrap()
        .expect("the row stays to file its copy");
    assert_eq!(row.state, OutboxState::SentPendingAppend);
    assert!(row.is_discarded());
    assert!(outbox_looks_empty(&store), "a discarded row is not listed");
    assert_eq!(
        local_sent_copies(&store, mid),
        [mailypoppins::ingest::graph_uid(mid)]
    );
    assert_eq!(agenda_rows(&store, &blobs), 1);

    let mut sent = FakeSent::new();
    let drained = outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    assert_eq!(drained.completed, 1);
    assert_eq!(sent.copies(mid), 1, "the server's Sent folder holds it");
    let row = outbox::load(&store, id).unwrap().unwrap();
    assert_eq!(row.state, OutboxState::Done);
    assert_eq!(row.last_error, None);
    assert!(outbox_looks_empty(&store));
    assert_eq!(
        local_sent_copies(&store, mid),
        [100],
        "one row, on the server's UID"
    );
    assert!(
        blobs.contains(&row.raw_blob),
        "the local copy keeps its bytes"
    );

    // The next sync lists the server copy: it lands on the same row.
    let raw = invitation(mid);
    let email = mailypoppins::parse::parse_rfc822_to_fetched_email(&raw).unwrap();
    let listed = std::collections::HashSet::from([100i64]);
    let outcome = mailypoppins::ingest::ingest_message_with_policy(
        &store,
        &blobs,
        &mailypoppins::ingest::IngestInput {
            account: ACCOUNT,
            mailbox: "sent",
            uid: 100,
            email: &email,
            raw: Some(&raw),
        },
        &mailypoppins::ingest::RebindPolicy::UnlessListed(&listed),
    )
    .unwrap();
    assert!(!outcome.inserted);
    assert_eq!(local_sent_copies(&store, mid), [100]);
    assert_eq!(agenda_rows(&store, &blobs), 1);

    // A store rebuilt from the server finds the copy there.
    let (fresh, fresh_blobs) = Account::new().open();
    mailypoppins::ingest::ingest_message(
        &fresh,
        &fresh_blobs,
        &mailypoppins::ingest::IngestInput {
            account: ACCOUNT,
            mailbox: "sent",
            uid: i64::from(sent.appended.borrow()[SENT][0].0),
            email: &email,
            raw: Some(&raw),
        },
    )
    .unwrap();
    assert_eq!(agenda_rows(&fresh, &fresh_blobs), 1);
}

/// An APPEND attempted before the discard may have landed: the next pass
/// searches first and files no second copy.
#[tokio::test]
async fn a_discarded_row_whose_append_may_have_landed_is_not_filed_twice() {
    let account = Account::new();
    let mid = "<update-2@example.com>";
    let (store, blobs) = account.open();
    let id = outbox::enqueue(
        &store,
        &blobs,
        ACCOUNT,
        Some(SENT),
        mid,
        &invitation(mid),
        &envelope(),
    )
    .unwrap();
    outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();
    let mut sent = FakeSent::new();
    *sent.swallow_ack_next.borrow_mut() = true;
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    assert_eq!(sent.copies(mid), 1);

    assert!(outbox::discard(&store, &blobs, id).unwrap());
    let later = outbox::unix_now() + outbox::BACKOFF_MAX_SECS;
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, later)
        .await
        .unwrap();
    assert_eq!(sent.copies(mid), 1);
    assert_eq!(state_of(&account, id), OutboxState::Done);
    assert_eq!(local_sent_copies(&store, mid), [100]);
}

/// A version nobody can hold, never submitted, is dropped whole as before:
/// no local copy, nothing appended.
#[tokio::test]
async fn a_discarded_version_nobody_holds_is_dropped_and_never_filed() {
    let account = Account::new();
    let mid = "<update-3@example.com>";
    let (store, blobs) = account.open();
    let id = outbox::enqueue(
        &store,
        &blobs,
        ACCOUNT,
        Some(SENT),
        mid,
        &invitation(mid),
        &envelope(),
    )
    .unwrap();
    assert!(!outbox::discard(&store, &blobs, id).unwrap());
    assert!(outbox::load(&store, id).unwrap().is_none());
    assert!(local_sent_copies(&store, mid).is_empty());
    let mut sent = FakeSent::new();
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    assert_eq!(*sent.appends.borrow(), 0);
}

/// On an account whose server files its own copy, or that keeps none, there
/// is nothing to APPEND: the discard files the version locally and drops
/// the row, as before.
#[test]
fn a_discarded_version_on_an_account_that_appends_nothing_is_kept_locally() {
    let account = Account::new();
    let mid = "<update-4@example.com>";
    let id = parked_invitation(&account, mid, None, None);
    let (store, blobs) = account.open();
    assert!(outbox::discard(&store, &blobs, id).unwrap());
    assert!(outbox::load(&store, id).unwrap().is_none());
    assert_eq!(local_sent_copies(&store, mid).len(), 1);
}

/// Move the discard of row `id` back by `secs`, and the server's first
/// refusal of its copy with it when there was one, as a machine that was
/// shut for that long finds them.
fn backdate_discard(store: &Store, id: i64, secs: i64) {
    let row = outbox::load(store, id).unwrap().unwrap();
    let mut envelope = row.envelope.unwrap();
    envelope.discarded = envelope.discarded.map(|at| at - secs);
    envelope.first_refused = envelope.first_refused.map(|at| at - secs);
    store
        .conn()
        .execute(
            "UPDATE outbox SET envelope = ?2 WHERE id = ?1",
            rusqlite::params![id, envelope.encode()],
        )
        .unwrap();
}

/// A discarded row whose server was never reached, a week and more on,
/// stays to file its copy however long that takes: a failure before the
/// server answered never ends it.
#[tokio::test]
async fn a_discarded_version_whose_server_was_never_reached_waits_for_it() {
    let account = Account::new();
    let mid = "<update-5@example.com>";
    let id = parked_invitation(&account, mid, Some(SENT), None);
    let (store, blobs) = account.open();
    assert!(outbox::discard(&store, &blobs, id).unwrap());
    backdate_discard(&store, id, 8 * 24 * 3600);

    let mut sent = FakeSent::new();
    for pass in 0..3 {
        *sent.fail_next.borrow_mut() = true;
        let later = outbox::unix_now() + (pass + 1) * outbox::BACKOFF_MAX_SECS;
        outbox::drain(&store, &blobs, ACCOUNT, &mut sent, later)
            .await
            .unwrap();
        assert_eq!(state_of(&account, id), OutboxState::SentPendingAppend);
    }
    assert!(outbox_looks_empty(&store));

    // The server, reached at last, takes it.
    let later = outbox::unix_now() + 10 * outbox::BACKOFF_MAX_SECS;
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, later)
        .await
        .unwrap();
    assert_eq!(state_of(&account, id), OutboxState::Done);
    assert_eq!(sent.copies(mid), 1);
}

/// A machine shut for eight days after a discard does not give the row up
/// on its first contact with a server that refuses the copy: the week runs
/// from that first refusal.
#[tokio::test]
async fn a_discarded_version_refused_after_eight_days_shut_is_not_given_up_at_once() {
    let account = Account::new();
    let mid = "<update-11@example.com>";
    let id = parked_invitation(&account, mid, Some(SENT), None);
    let (store, blobs) = account.open();
    assert!(outbox::discard(&store, &blobs, id).unwrap());
    backdate_discard(&store, id, 8 * 24 * 3600);

    let mut sent = FakeSent::new();
    *sent.refuse_next.borrow_mut() = true;
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    let row = outbox::load(&store, id).unwrap().unwrap();
    assert_eq!(row.state, OutboxState::SentPendingAppend, "not given up");
    assert!(row.envelope.unwrap().first_refused.is_some());

    // Refused again a week after that first refusal: given up.
    backdate_discard(&store, id, outbox::DISCARDED_FILING_SECS + 1);
    *sent.refuse_next.borrow_mut() = true;
    let later = outbox::unix_now() + outbox::BACKOFF_MAX_SECS;
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, later)
        .await
        .unwrap();
    assert_eq!(state_of(&account, id), OutboxState::Done);
}

/// A discarded row whose copy the server itself refuses is given up only
/// once a week has passed since its first refusal: the row ends with a note that
/// the version exists only on this machine, which `mp outbox list` shows
/// until the user discards it for good; nothing is tried again.
#[tokio::test]
async fn a_discarded_version_the_server_refuses_for_a_week_is_given_up_with_a_note() {
    let account = Account::new();
    let mid = "<update-8@example.com>";
    let id = parked_invitation(&account, mid, Some(SENT), None);
    let (store, blobs) = account.open();
    assert!(outbox::discard(&store, &blobs, id).unwrap());

    // Refused: the week starts, and the row waits.
    let mut sent = FakeSent::new();
    *sent.refuse_next.borrow_mut() = true;
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    assert_eq!(state_of(&account, id), OutboxState::SentPendingAppend);

    // Refused a week after that, by the dedup search the earlier attempt
    // arms.
    backdate_discard(&store, id, outbox::DISCARDED_FILING_SECS + 1);
    *sent.refuse_next.borrow_mut() = true;
    let later = outbox::unix_now() + outbox::BACKOFF_MAX_SECS;
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, later)
        .await
        .unwrap();
    let row = outbox::load(&store, id).unwrap().unwrap();
    assert_eq!(row.state, OutboxState::Done, "given up");
    let note = row.last_error.clone().unwrap_or_default();
    assert!(
        note.contains("could not be filed in Sent on the server"),
        "{note}"
    );
    assert!(note.contains("exists only on this machine"), "{note}");
    assert_eq!(sent.copies(mid), 0);
    assert_eq!(
        local_sent_copies(&store, mid).len(),
        1,
        "the local copy stays"
    );
    assert!(blobs.contains(&row.raw_blob));

    let listed = outbox::unfinished_rows(&store, ACCOUNT).unwrap();
    assert_eq!(listed.iter().map(|r| r.id).collect::<Vec<_>>(), [id]);
    assert_eq!(outbox::counts(&store, ACCOUNT).unwrap().failed, 1);
    let appends = *sent.appends.borrow();
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, later + 3600)
        .await
        .unwrap();
    assert_eq!(*sent.appends.borrow(), appends, "nothing is tried again");

    // A discard of the noted row removes it for good, and the copy stays.
    assert!(outbox::discarded_refusal(&row).is_none());
    outbox::discard(&store, &blobs, id).unwrap();
    assert!(outbox::load(&store, id).unwrap().is_none());
    assert!(outbox_looks_empty(&store));
    assert_eq!(local_sent_copies(&store, mid).len(), 1);
}

/// A discarded row is discarded once: a second discard is refused, and its
/// draft is free to be sent anew, as a discard always made it.
#[test]
fn a_discarded_row_is_not_discarded_twice_and_releases_its_draft() {
    let account = Account::new();
    let mid = "<update-6@example.com>";
    let id = parked_invitation(&account, mid, Some(SENT), Some("id:draft-6"));
    let (store, blobs) = account.open();
    assert!(outbox::discard(&store, &blobs, id).unwrap());
    let err = outbox::discard(&store, &blobs, id).unwrap_err();
    assert!(format!("{err:#}").contains("discarded already"), "{err:#}");

    outbox::refuse_a_finished_draft(&store, ACCOUNT, "id:draft-6", None).unwrap();
    let again = outbox::enqueue(
        &store,
        &blobs,
        ACCOUNT,
        Some(SENT),
        "<update-6b@example.com>",
        &invitation("<update-6b@example.com>"),
        &Envelope {
            draft_key: Some("id:draft-6".to_string()),
            ..envelope()
        },
    );
    assert!(again.is_ok(), "{again:?}");
}

/// The engine's drain trigger counts a discarded row still filing its copy,
/// which the badge does not.
#[test]
fn the_counts_name_the_discarded_rows_still_filing_apart() {
    let account = Account::new();
    let id = parked_invitation(&account, "<update-7@example.com>", Some(SENT), None);
    let (store, blobs) = account.open();
    outbox::discard(&store, &blobs, id).unwrap();
    let counts = outbox::counts(&store, ACCOUNT).unwrap();
    assert_eq!(counts.total(), 0);
    assert_eq!(counts.filing, 1);
}

/// Stamp the store file with a schema version no build writes, so the next
/// open drops it and rebuilds it, carrying the outbox (#0066).
fn force_a_rebuild(account: &Account) {
    let (store, _) = account.open();
    mailypoppins::store::schema::set_meta(
        store.conn(),
        mailypoppins::store::schema::META_SCHEMA_VERSION,
        "99",
    )
    .unwrap();
}

/// A store rebuilt between the discard and the APPEND that files the copy
/// in Sent files the local copy again from the carried row: the agenda
/// keeps the version, the next change of the invitation is built on it,
/// and the APPEND that lands later makes it one row.
#[tokio::test]
async fn a_rebuild_before_the_append_files_the_discarded_version_again() {
    let account = Account::new();
    let mid = "<update-9@example.com>";
    let id = parked_invitation(&account, mid, Some(SENT), None);
    {
        let (store, blobs) = account.open();
        assert!(outbox::discard(&store, &blobs, id).unwrap());
    }
    force_a_rebuild(&account);

    let (store, blobs) = account.open();
    let row = outbox::load(&store, id)
        .unwrap()
        .expect("the rebuild carries the row");
    assert!(row.is_filing());
    assert_eq!(
        local_sent_copies(&store, mid),
        [mailypoppins::ingest::graph_uid(mid)],
        "the local copy is filed again"
    );
    assert_eq!(agenda_rows(&store, &blobs), 1);
    assert_eq!(
        mailypoppins::reconcile::next_sequence(
            &mailypoppins::reconcile::load_invites(&store, &blobs, ACCOUNT),
            "review-1@example.com",
            0
        ),
        2,
        "the next change is built above the discarded version"
    );

    let mut sent = FakeSent::new();
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
        .await
        .unwrap();
    assert_eq!(state_of(&account, id), OutboxState::Done);
    assert_eq!(local_sent_copies(&store, mid), [100]);
}

/// An invitation version sent to nobody on an account that keeps no copy
/// in the server's Sent folder (`save_to_sent = "never"`) keeps a row that
/// only records it (PERSO-389): no outbox view lists or counts it, no drain
/// ends it or files it anywhere, it cannot be discarded, and a store
/// rebuild files its local copy again, so the agenda keeps it.
#[tokio::test]
async fn a_version_sent_to_nobody_with_no_server_copy_outlives_drains_and_a_rebuild() {
    let account = Account::new();
    let mid = "<update-11@example.com>";
    let (store, blobs) = account.open();
    let id = outbox::file_unsent(
        &store,
        &blobs,
        ACCOUNT,
        None,
        mid,
        &invitation(mid),
        "alice@example.com",
    )
    .unwrap();
    assert!(outbox_looks_empty(&store));
    let counts = outbox::counts(&store, ACCOUNT).unwrap();
    assert_eq!((counts.open, counts.filing), (0, 0), "nothing for a drain");

    let mut sent = FakeSent::new();
    let later = outbox::unix_now() + 30 * 24 * 3600;
    outbox::drain(&store, &blobs, ACCOUNT, &mut sent, later)
        .await
        .unwrap();
    assert_eq!(*sent.appends.borrow(), 0, "nothing is filed on the server");
    let row = outbox::load(&store, id)
        .unwrap()
        .expect("the drain keeps the row");
    assert_eq!(row.state, OutboxState::SentPendingAppend);
    let refusal = outbox::discarded_refusal(&row).expect("a record is not discarded");
    assert!(!refusal.contains("filed in"), "{refusal}");
    drop((store, blobs));

    force_a_rebuild(&account);
    let (store, blobs) = account.open();
    assert!(
        outbox::load(&store, id).unwrap().is_some(),
        "the rebuild carries the row"
    );
    assert_eq!(
        local_sent_copies(&store, mid),
        [mailypoppins::ingest::graph_uid(mid)],
        "the local copy is filed again"
    );
    assert_eq!(agenda_rows(&store, &blobs), 1);
    assert!(outbox_looks_empty(&store));
}

/// A discarded row whose state a store rebuild could not read is parked in
/// `failed`, where the user sees it and can drop it: listed and counted,
/// never sent again by a retry, and removed for good by a discard, the
/// local copy staying.
#[test]
fn a_discarded_row_a_rebuild_parked_is_listed_and_can_be_discarded() {
    let account = Account::new();
    let mid = "<update-10@example.com>";
    let id = parked_invitation(&account, mid, Some(SENT), None);
    {
        let (store, blobs) = account.open();
        assert!(outbox::discard(&store, &blobs, id).unwrap());
        store
            .conn()
            .execute_batch("PRAGMA ignore_check_constraints = ON;")
            .unwrap();
        store
            .conn()
            .execute(
                "UPDATE outbox SET state = 'almost_sent' WHERE id = ?1",
                [id],
            )
            .unwrap();
    }
    force_a_rebuild(&account);

    let (store, blobs) = account.open();
    let row = outbox::load(&store, id).unwrap().unwrap();
    assert_eq!(row.state, OutboxState::Failed);
    assert!(row.is_discarded());
    let listed = outbox::unfinished_rows(&store, ACCOUNT).unwrap();
    assert_eq!(listed.iter().map(|r| r.id).collect::<Vec<_>>(), [id]);
    assert_eq!(outbox::counts(&store, ACCOUNT).unwrap().failed, 1);
    assert_eq!(local_sent_copies(&store, mid).len(), 1);

    let err = outbox::retry(&store, id).unwrap_err();
    assert!(format!("{err:#}").contains("was discarded"), "{err:#}");
    assert_eq!(state_of(&account, id), OutboxState::Failed);

    assert!(outbox::discarded_refusal(&row).is_none());
    outbox::discard(&store, &blobs, id).unwrap();
    assert!(outbox::load(&store, id).unwrap().is_none(), "gone for good");
    assert!(outbox_looks_empty(&store));
    assert_eq!(
        local_sent_copies(&store, mid).len(),
        1,
        "the local copy stays"
    );
}

// ---------------------------------------------------------------------------
// Over the wire (PERSO-210)
// ---------------------------------------------------------------------------

mod wire {
    use super::fake_imap::{LoginPolicy, RejectingImapServer};
    use super::fake_smtp::RecordingSmtpServer;
    use super::{enqueue, raw, state_of, Account, ACCOUNT, SENT};
    use mailypoppins::config::{ImapConfig, SmtpConfig};
    use mailypoppins::imap_client::ImapSentMailbox;
    use mailypoppins::outbox::{self, OutboxState, SubmitOutcome};
    use mailypoppins::send::{self, BuiltMessage, RecipientRole};

    /// An IMAP server that takes the login and holds an empty Sent folder.
    fn imap() -> RejectingImapServer {
        let server = RejectingImapServer::start_with(LoginPolicy::Accept);
        server.set_folders(Vec::new());
        server.set_mail(SENT, 5, Vec::new());
        server
    }

    /// The account's IMAP login on `server`, a user of its own per server so
    /// the process-wide session pool and login list keep tests apart.
    fn imap_config(server: &RejectingImapServer) -> ImapConfig {
        ImapConfig {
            account: format!("{ACCOUNT}-{}", server.port()),
            host: "127.0.0.1".into(),
            port: server.port(),
            username: format!("alice-{}@example.com", server.port()),
            password: "imap".into(),
            accept_invalid_certs: true,
            fetch_concurrency: 4,
            body_fetch_deadline_secs: 30,
        }
    }

    fn smtp_config(server: &RecordingSmtpServer) -> SmtpConfig {
        SmtpConfig {
            account: format!("{ACCOUNT}-{}", server.port()),
            host: "127.0.0.1".into(),
            port: server.port(),
            username: format!("alice-{}@example.com", server.port()),
            password: "smtp".into(),
            default_from: "alice@example.com".into(),
            accept_invalid_certs: true,
        }
    }

    /// The fixture's message to bob and, blind, to blind.
    fn built(message_id: &str) -> BuiltMessage {
        BuiltMessage {
            raw: raw(message_id),
            message_id: message_id.to_string(),
            recipients: vec![
                ("bob@example.com".into(), RecipientRole::To),
                ("blind@example.com".into(), RecipientRole::Bcc),
            ],
            from: "alice@example.com".into(),
            draft_key: None,
            draft_hash: None,
            server_copy: None,
        }
    }

    /// `(uid, Message-ID)` of each copy in the server's Sent folder.
    fn sent_copies(server: &RejectingImapServer) -> Vec<(u32, String)> {
        server
            .contents(SENT)
            .into_iter()
            .map(|m| (m.uid, m.message_id))
            .collect()
    }

    /// The whole path of a send: committed to the outbox, submitted over
    /// SMTP, its verdicts recorded, its copy appended over IMAP with the
    /// UID the server's `APPENDUID` named, and done.
    #[tokio::test]
    async fn a_message_goes_through_the_outbox_over_both_wires() {
        let (smtp, imap) = (RecordingSmtpServer::start(), imap());
        let account = Account::new();
        let mid = "<over-the-wire@example.com>";
        let id = enqueue(&account, mid, Some(SENT));
        let (store, blobs) = account.open();

        let result = send::submit(&built(mid), &smtp_config(&smtp))
            .await
            .expect("the server answered");
        assert!(result.all_succeeded(), "{result:?}");
        let state =
            outbox::record_submission(&store, &blobs, id, &result.submit_outcome()).unwrap();
        assert_eq!(state, OutboxState::SentPendingAppend);
        let recipients: Vec<Vec<String>> = smtp
            .deliveries()
            .into_iter()
            .map(|d| d.recipients)
            .collect();
        assert_eq!(
            recipients,
            vec![
                vec!["bob@example.com".to_string()],
                vec!["blind@example.com".to_string()]
            ],
            "the blind recipient is in an envelope of its own"
        );

        let mut sent = ImapSentMailbox::new(imap_config(&imap));
        let drained = outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
            .await
            .unwrap();
        sent.close().await;
        assert_eq!(drained.completed, 1);
        assert_eq!(sent_copies(&imap), vec![(1, mid.to_string())]);
        let row = outbox::load(&store, id).unwrap().unwrap();
        assert_eq!(row.state, OutboxState::Done);
        assert_eq!(row.appended_uid, Some(1), "APPENDUID landed on the row");
    }

    /// The server files the copy and closes the connection before its
    /// answer: the row waits for its APPEND, and the retry's dedup search
    /// finds the copy by its Message-ID instead of filing a second one.
    #[tokio::test]
    async fn an_append_whose_answer_was_lost_is_deduped_over_the_wire() {
        let imap = imap();
        let account = Account::new();
        let mid = "<lost-ack@example.com>";
        let id = enqueue(&account, mid, Some(SENT));
        let (store, blobs) = account.open();
        outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();

        imap.hang_up_after_appends(1);
        let mut sent = ImapSentMailbox::new(imap_config(&imap));
        outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
            .await
            .unwrap();
        assert_eq!(state_of(&account, id), OutboxState::SentPendingAppend);
        assert_eq!(
            sent_copies(&imap),
            vec![(1, mid.to_string())],
            "the server has it"
        );

        let later = outbox::unix_now() + outbox::BACKOFF_MAX_SECS + 1;
        let drained = outbox::drain(&store, &blobs, ACCOUNT, &mut sent, later)
            .await
            .unwrap();
        sent.close().await;
        assert_eq!(drained.deduped, 1, "the retry found the copy");
        assert_eq!(
            sent_copies(&imap),
            vec![(1, mid.to_string())],
            "and filed no second"
        );
        assert_eq!(state_of(&account, id), OutboxState::Done);
    }

    /// The server's own refusal of the APPEND leaves the row waiting for
    /// it, the refusal's words on the row, and nothing filed.
    #[tokio::test]
    async fn a_refused_append_keeps_the_row_and_the_servers_words() {
        let imap = imap();
        imap.refuse("APPEND", Some("NO [OVERQUOTA] Mailbox is full"));
        let account = Account::new();
        let mid = "<over-quota@example.com>";
        let id = enqueue(&account, mid, Some(SENT));
        let (store, blobs) = account.open();
        outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();

        let mut sent = ImapSentMailbox::new(imap_config(&imap));
        outbox::drain(&store, &blobs, ACCOUNT, &mut sent, outbox::unix_now())
            .await
            .unwrap();
        sent.close().await;
        let row = outbox::load(&store, id).unwrap().unwrap();
        assert_eq!(row.state, OutboxState::SentPendingAppend);
        assert!(
            row.last_error
                .as_deref()
                .is_some_and(|e| e.contains("[OVERQUOTA] Mailbox is full")),
            "{:?}",
            row.last_error
        );
        assert!(sent_copies(&imap).is_empty());
    }

    /// Two drains of one account while the first is inside a slow APPEND:
    /// the engine lock keeps the second out, and the server holds one copy.
    #[tokio::test]
    async fn a_drain_beside_a_slow_append_files_no_second_copy() {
        let imap = imap();
        imap.set_append_delay(std::time::Duration::from_millis(300));
        let account = Account::new();
        let mid = "<slow-append@example.com>";
        let id = enqueue(&account, mid, Some(SENT));
        let (store, blobs) = account.open();
        outbox::record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();
        let lock = account.lock_path();

        let mut first = ImapSentMailbox::new(imap_config(&imap));
        let mut second = ImapSentMailbox::new(imap_config(&imap));
        let now = outbox::unix_now();
        let holder = outbox::drain_guarded_at(&lock, &store, &blobs, ACCOUNT, &mut first, now);
        let racer = async {
            // The holder has the lock once its APPEND reached the server.
            while imap.contents(SENT).is_empty() {
                tokio::task::yield_now().await;
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            let (store, blobs) = account.open();
            outbox::drain_guarded_at(&lock, &store, &blobs, ACCOUNT, &mut second, now)
                .await
                .unwrap()
        };
        let (holder, refused) = tokio::join!(holder, racer);
        assert!(refused.is_none(), "the second drain did not run");
        assert_eq!(holder.unwrap().expect("the lock").completed, 1);
        assert_eq!(sent_copies(&imap), vec![(1, mid.to_string())]);
        assert_eq!(state_of(&account, id), OutboxState::Done);
        first.close().await;
        second.close().await;
    }
}
