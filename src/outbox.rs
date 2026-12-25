//! The durable outbox: submission state that survives a kill -9 (#0037 item 5).
//!
//! Best-effort "SMTP, then APPEND to Sent and hope" is exactly the design that
//! loses sent mail in Thunderbird, mutt and aerc
//! (`.agents/research/sent-folder-durability-in-mail-clients.md`). The store
//! makes the alternative cheap: the raw RFC822 bytes and a row describing what
//! must happen to them are committed *before* the SMTP conversation starts, so
//! every crash window has a defined recovery.
//!
//! ## The state machine
//!
//! ```text
//!            enqueue                submit 250              append acked
//!   (nothing) ------> pending_send ------------> sent_pending_append ------> done
//!                          |  ^                         ^     |
//!         clean pre-submission failure                  |     | append failed
//!                          |  |  (attempts += 1,        '-----'  (attempts += 1)
//!                          |  |   marker cleared)
//!                          |  '------------------ retry (operator, from failed)
//!                          |
//!            ambiguous SMTP failure --> failed  (manual inspection, never re-sent)
//!            crash after the marker --> failed  (same rule, decided on resume)
//! ```
//!
//! Every arrow is one committed transaction, and each state answers exactly one
//! question about a process that died mid-send:
//!
//! - `pending_send`: SMTP has provably not been accepted, so the resume path
//!   submits. A crash between the commit and the SMTP conversation lands here,
//!   and re-sending is correct because the server never saw the message.
//!   "Provably" is what `submission_started_at` buys: the sender commits that
//!   marker immediately before it opens the SMTP session, so a `pending_send`
//!   row found on restart with a NULL marker was never attempted, while one
//!   with a marker died somewhere inside the conversation and is as ambiguous
//!   as a dropped connection. [`sweep_pending_sends`] hands the first kind
//!   back for submission and moves the second to `failed`. The sweep runs on
//!   every drain, not only after a restart, so it first leaves alone the rows
//!   a submission in this very process is still working on
//!   ([`LiveSubmission`], PERSO-280): their marker is a session under way,
//!   not a crash leftover.
//! - `sent_pending_append`: the server returned 250 and owns the message now.
//!   SMTP must never run again for this row; only the APPEND is retried. A crash
//!   between the 250 and the APPEND lands here, and so does a [`discard`] of
//!   an invitation version some recipient may hold, from any state but `done`,
//!   which keeps the row only to file its copy (PERSO-304).
//! - `failed`: an *ambiguous* SMTP failure, where the message may or may not
//!   have been accepted. Automatic recovery cannot be safe in either direction,
//!   so the row stops here for a human. It is never auto re-sent. A
//!   connection never set up (the lookup, the connect or the TLS handshake
//!   failed) stops here too, its reason saying nothing was sent, but only
//!   once the drains have retried it for [`UNREACHED_RETRY_SECS`] after it
//!   was queued (see below).
//! - `done`: the message is in the Sent mailbox (or the account does not want a
//!   local APPEND at all, see [`crate::config::appends_to_sent`]).
//!
//! ## One verdict per recipient
//!
//! SMTP here is one conversation per recipient ([`crate::send::submit`]), so
//! "the message was accepted" is not a fact about the message: a submission can
//! end with one recipient holding it, one refused for good and one still to
//! try. That is what [`SubmitOutcome::PerRecipient`] carries and what the
//! [`Envelope`] records, next to the addresses themselves (#0063). The four
//! states above still describe the row, and the verdicts decide which one it
//! moves to:
//!
//! - a recipient with no verdict parks the row in `failed`, whatever the
//!   others did;
//! - a recipient the transport never reached (the lookup, the connect or the
//!   TLS handshake failed, so nothing was sent to it) keeps the row in
//!   `pending_send` like one that can still be tried, until
//!   [`UNREACHED_RETRY_SECS`] after the row was queued (`created`); a pass
//!   after that, or a sweep that finds the row still queued then, parks it
//!   in `failed` with [`Envelope::retry_stopped`], so the drains send a
//!   message written offline once the connection is back and none leaves
//!   more than a day late (PERSO-330). Nothing reached the server for it,
//!   so the re-send cannot deliver twice;
//! - a recipient that can still be tried keeps the row in `pending_send`, one
//!   attempt older, and the next pass attempts only the recipients that are
//!   still outstanding;
//! - once nothing is outstanding the row goes on to `sent_pending_append` (or
//!   straight to `done`) if anybody took the message, and to `failed` if the
//!   server refused them all.
//!
//! A message that reached some of its recipients and not others keeps a note in
//! `last_error` for good, which is what keeps the row in
//! [`unfinished_rows`] after it is `done`: an operator has to be told which
//! recipient never got it, and there is nowhere else to tell them.
//!
//! ## One drain per account
//!
//! [`drain`] is the state machine and takes no lock, so two of them running at
//! once for one account each read the open rows, each miss what the other has
//! not finished, and each APPEND them. That is not hypothetical: every send
//! calls the drain to file its own Sent copy, so six sends inside six seconds
//! ran six overlapping drains and left the oldest message in Sent six times
//! (#0116). [`drain_guarded`] is therefore the only entry point the live path
//! uses. It runs the pass under the same per-account advisory lock the
//! mutation queue drains under ([`crate::engine_lock`]), so at most one drain
//! per account exists at a time, in this process or any other, and a drain
//! that is refused the lock does nothing at all rather than duplicating work
//! the holder is already doing. The holder sweeps again while a pass completed
//! something, and every sweep reads the clock afresh, so a row a refused peer
//! left behind, stamped while the holder was inside its APPEND, is filed by
//! the holder instead of waiting for the next tick.
//!
//! `flock` is what makes the lock safe to hold across a slow APPEND: the
//! kernel releases it when the holding fd closes, however the holder went
//! away, so a killed process leaves nothing to reap and no lease to expire.
//! What a killed process does leave is a row whose APPEND may or may not have
//! landed, which is why the attempt is committed to the row *before* the
//! APPEND runs (see below) rather than after it.
//!
//! ## Exactly once
//!
//! SMTP runs at most once per row *and recipient*: [`record_submission`] is the
//! only writer that leaves `pending_send`, the marker turns "we may have
//! submitted" into a committed fact, the driver only submits rows still in that
//! state with no marker, and a resubmission attempts
//! [`Envelope::outstanding`] rather than the whole address list, so a recipient
//! that answered 250 is never spoken to twice. [`retry`] re-arms a `failed` row
//! for a human who has established that the message did not arrive; it clears
//! the marker, so the row is again a single-attempt row rather than a second
//! attempt on top of an unknown first, and it inherits the same delivered set.
//! The APPEND is idempotent by construction instead: an attempt that is not
//! the row's first (`attempts > 0`) runs `UID SEARCH HEADER MESSAGE-ID` in the
//! Sent mailbox first and skips the APPEND on a hit, because the earlier
//! attempt may have been ambiguous in the same way SMTP can be. `APPENDUID` is
//! the definitive acknowledgement and its UID is stored on the row.
//!
//! `attempts` counts APPENDs *started*, not APPENDs that failed: the increment
//! is committed immediately before the request goes out, which is the same
//! trick `submission_started_at` plays for SMTP. A drain that dies inside its
//! APPEND therefore leaves `attempts > 0` behind, so the drain that reclaims
//! the row runs the dedup search first instead of blindly appending a copy the
//! server may already hold. The first attempt on a row still costs no search,
//! because the decision reads the counter as it was before the increment.
//!
//! ## The admission gate
//!
//! Nothing above helps if the same message is queued twice, and a draft is one
//! message however many times send is pressed: every build mints a fresh
//! `Message-ID`, so a second submission looks unrelated to this state machine
//! and to the Sent dedup search. The envelope therefore carries the draft it
//! was built from, and [`enqueue`] refuses a draft that already has a row the
//! outbox owns ([`AlreadyInFlight`]). The in-process half of the gate lives
//! with the caller that races with itself, [`crate::send::send_draft`].
//!
//! ## Blob refcounting
//!
//! The raw bytes live in the content-addressed blob store like any other blob,
//! and the outbox row holds a plain `blobs`-table reference taken by
//! [`crate::store::BlobStore::acquire`] with **no `message_blobs` row**: that
//! table's foreign key targets `messages`, and an outbox row is a submission,
//! not a message. The reference is released when the row reaches `done`, and
//! when a `failed` row is explicitly discarded with [`discard`] -- never on the
//! transition into `failed` itself, because the whole point of that state is
//! that a human can still read the bytes that did not make it.
//!
//! ## Surviving a store rebuild
//!
//! The rest of the store is dropped and rebuilt when its file goes bad or its
//! schema version moves, because the server holds it back. Nothing holds an
//! outbox row back, so it is carried across the rebuild instead, with its raw
//! blob (#0066, [`crate::store::rebuild`]). A row that cannot be carried is
//! named in a note file next to the store rather than discarded silently.
//!
//! ## Transport seam
//!
//! [`SentMailbox`] is the only thing this module knows about IMAP. The live
//! implementation is [`crate::imap_client::ImapSentMailbox`]; tests drive the
//! state machine against an in-memory fake, so every crash window is covered
//! offline and deterministically.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use log::{debug, info, warn};
use rusqlite::OptionalExtension;

use crate::store::blobs::BlobHash;
use crate::store::{BlobStore, Store};
use crate::timing::TimingSpan;

/// Where a row is in the send state machine. The same four strings the schema's
/// `CHECK` constraint accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxState {
    /// Committed, not yet submitted. Safe to submit.
    PendingSend,
    /// SMTP returned 250; only the APPEND is outstanding.
    SentPendingAppend,
    /// In the Sent mailbox, or deliberately not saved there.
    Done,
    /// Ambiguous SMTP failure. Parked for manual inspection, never re-sent.
    Failed,
}

impl OutboxState {
    pub fn as_str(self) -> &'static str {
        match self {
            OutboxState::PendingSend => "pending_send",
            OutboxState::SentPendingAppend => "sent_pending_append",
            OutboxState::Done => "done",
            OutboxState::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending_send" => Some(OutboxState::PendingSend),
            "sent_pending_append" => Some(OutboxState::SentPendingAppend),
            "done" => Some(OutboxState::Done),
            "failed" => Some(OutboxState::Failed),
            _ => None,
        }
    }

    /// True for the two states that still need work from the driver.
    pub fn is_open(self) -> bool {
        matches!(
            self,
            OutboxState::PendingSend | OutboxState::SentPendingAppend
        )
    }
}

impl std::fmt::Display for OutboxState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One `outbox` row.
#[derive(Debug, Clone)]
pub struct OutboxRow {
    pub id: i64,
    pub account: String,
    /// The Sent mailbox to APPEND into, or `None` when this account saves no
    /// local copy (Gmail, Graph, Proton, or an explicit `save_to_sent = never`).
    pub target_mailbox: Option<String>,
    pub message_id: String,
    pub raw_blob: BlobHash,
    pub state: OutboxState,
    /// APPEND attempts *started* so far, committed before each one goes out
    /// rather than after it comes back, so an attempt whose process died is
    /// counted too (#0116). SMTP has no counter: it runs at most once.
    pub attempts: i64,
    pub last_error: Option<String>,
    pub appended_uid: Option<i64>,
    pub created: i64,
    /// When the row last moved: a state transition, a recorded failure, or the
    /// commit that opened an APPEND attempt. Read with [`backoff_secs`] to
    /// decide whether the row may be attempted again.
    pub updated: i64,
    /// When the sender last committed "the SMTP session is about to open".
    /// `None` means the transport was provably never entered for this row.
    pub submission_started_at: Option<i64>,
    /// The envelope the row was enqueued with, when it is readable.
    pub envelope: Option<Envelope>,
}

impl OutboxRow {
    /// Whether [`retry`] of this row may deliver the message a second time
    /// (PERSO-330): it is `failed` with its submission marker set, and some
    /// recipient a retry re-sends to is not one the last pass never reached
    /// ([`Envelope::unsent`]). No search runs before the SMTP re-send, so
    /// the user has to find out whether it arrived.
    ///
    /// A row every recipient refused has its marker cleared and nothing
    /// outstanding; a row with no readable envelope, or one an older build
    /// parked, which records no unsent recipients, may have been delivered.
    /// The envelope does not record a 4xx, so a 4xx beside an unreached
    /// recipient reads as possibly delivered though nothing was sent: an
    /// imprecision accepted, on the side of warning.
    pub fn may_be_delivered(&self) -> bool {
        if self.state != OutboxState::Failed {
            return false;
        }
        if self.left_drafts() {
            return true;
        }
        if self.submission_started_at.is_none() {
            return false;
        }
        match &self.envelope {
            None => true,
            Some(envelope) => !envelope.outstanding().is_empty() && !self.owed_never_reached(),
        }
    }

    /// Whether the last pass of this row, the one its marker names, never
    /// reached the server for any recipient the row still owes
    /// ([`Envelope::unsent`]), so none of them holds the message.
    ///
    /// The lines speak only for the pass that wrote them. This build's
    /// [`retry`] clears them with the marker in one write, so a stale line
    /// needs an older build's retry, which keeps the envelope, and a resend
    /// marked in the very second the first pass was: the marker is in whole
    /// seconds, and that collision is accepted.
    fn owed_never_reached(&self) -> bool {
        let Some(envelope) = &self.envelope else {
            return false;
        };
        let outstanding = envelope.outstanding();
        self.submission_started_at.is_some()
            && envelope.unsent_at == self.submission_started_at
            && !outstanding.is_empty()
            && outstanding.iter().all(|(addr, _)| envelope.is_unsent(addr))
    }

    /// Whether the drains send this row again on its own because its last
    /// pass never reached the server for any recipient still owed it
    /// (PERSO-330): it is `pending_send` and its envelope names the
    /// recipients that pass never reached ([`Envelope::unsent`]), lines a
    /// pass that reached the server replaces and [`retry`] clears. Until
    /// [`OutboxRow::retry_until`].
    pub fn retries_unreached(&self) -> bool {
        self.state == OutboxState::PendingSend
            && self
                .envelope
                .as_ref()
                .is_some_and(|envelope| !envelope.unsent.is_empty())
    }

    /// When a drain may send a row the drains retry
    /// ([`OutboxRow::retries_unreached`]) again: once the backoff its
    /// attempts earned is over.
    pub fn retry_at(&self) -> Option<i64> {
        self.retries_unreached()
            .then(|| self.updated + backoff_secs(self.attempts))
    }

    /// When the drains stop retrying such a row:
    /// [`UNREACHED_RETRY_SECS`] after it was queued.
    pub fn retry_until(&self) -> Option<i64> {
        self.retries_unreached()
            .then(|| self.created + UNREACHED_RETRY_SECS)
    }

    /// Whether the row was parked because the drains stopped retrying it,
    /// [`UNREACHED_RETRY_SECS`] after it was queued without reaching the
    /// server ([`Envelope::retry_stopped`]).
    pub fn retry_stopped(&self) -> bool {
        self.state == OutboxState::Failed
            && self
                .envelope
                .as_ref()
                .is_some_and(|envelope| envelope.retry_stopped.is_some())
    }

    /// Whether the row ended with proof that no recipient has the message.
    pub fn reached_nobody(&self) -> bool {
        self.state == OutboxState::Failed
            && !self.may_be_delivered()
            && self
                .envelope
                .as_ref()
                .is_some_and(|envelope| envelope.delivered.is_empty())
    }

    /// Whether the row was withdrawn unsent because its draft changed while
    /// it waited ([`Envelope::withdrawn`]).
    pub fn is_withdrawn(&self) -> bool {
        self.state == OutboxState::Failed
            && self
                .envelope
                .as_ref()
                .is_some_and(|envelope| envelope.withdrawn.is_some())
    }

    /// Whether the row was parked because its draft left the server's Drafts
    /// folder on another machine ([`Envelope::left_drafts`]).
    fn left_drafts(&self) -> bool {
        self.state == OutboxState::Failed
            && self
                .envelope
                .as_ref()
                .is_some_and(|envelope| envelope.left_drafts.is_some())
    }

    /// Whether the message went out while a newer text of its draft stayed in
    /// Drafts ([`Envelope::draft_kept`]).
    pub fn kept_its_draft(&self) -> bool {
        self.envelope
            .as_ref()
            .is_some_and(|envelope| envelope.draft_kept.is_some())
    }

    /// Whether the message went out, but not to every recipient (#0063): a
    /// `done` row with a note, unless the note is only about its edited draft
    /// ([`Envelope::draft_kept`]) or about the copy of a discarded row.
    pub fn is_partial(&self) -> bool {
        let short = self
            .envelope
            .as_ref()
            .is_some_and(|envelope| envelope.partial_note().is_some());
        self.state == OutboxState::Done
            && self.last_error.is_some()
            && !self.is_discarded()
            && (short || !self.kept_its_draft())
    }

    /// What became of the draft while the row waited, for the clients:
    /// [`WITHDRAWN`], [`LEFT_DRAFTS`] or [`DRAFT_KEPT`]. `None` once the user discarded it.
    pub fn draft_note(&self) -> Option<&'static str> {
        if self.is_discarded() {
            None
        } else if self.is_withdrawn() {
            Some(WITHDRAWN)
        } else if self.left_drafts() {
            Some(LEFT_DRAFTS)
        } else {
            self.kept_its_draft().then_some(DRAFT_KEPT)
        }
    }

    /// The hash to compare the draft file with before this row is submitted,
    /// `None` when the row is sent whatever its draft says: it records none,
    /// some recipient has or may have the message, so withdrawing it could
    /// make a second send reach the same people, or it is not waiting.
    pub fn withdrawable_hash(&self) -> Option<&str> {
        let envelope = self.envelope.as_ref()?;
        let untouched = self.state == OutboxState::PendingSend
            && self.submission_started_at.is_none()
            && envelope.delivered.is_empty()
            && !envelope.unclear;
        envelope.draft_hash.as_deref().filter(|_| untouched)
    }

    /// Whether the user discarded the row ([`Envelope::discarded`]).
    pub fn is_discarded(&self) -> bool {
        self.envelope
            .as_ref()
            .is_some_and(|envelope| envelope.discarded.is_some())
    }

    /// Whether the row was discarded and stays only to file its copy in the
    /// server's Sent folder: out of every outbox view, and neither
    /// discarded nor retried again ([`discard`]). A discarded row that ended
    /// otherwise (given up, [`give_up_filing`], or parked by a store
    /// rebuild) is listed for the user to discard.
    pub fn is_filing(&self) -> bool {
        self.is_discarded() && self.state == OutboxState::SentPendingAppend
    }

    /// Whether the row only records a message sent to nobody that no
    /// server's Sent folder keeps ([`file_unsent`] with no target): a
    /// filing row with nowhere to file, which no drain ends or counts and
    /// which stays so [`refile_discarded`] files its local copy again
    /// after a store rebuild (PERSO-389).
    pub fn is_record(&self) -> bool {
        self.is_filing() && self.target_mailbox.is_none()
    }
}

/// How long a discarded row keeps trying to file its copy in the server's
/// Sent folder once the server first refused it: counted from that first
/// refusal after the discard ([`Envelope::first_refused`]), and ended only
/// by another refusal ([`AppendOutcome::Refused`]), so a machine that was
/// shut or offline never gives a row up on its first contact, and a server
/// that is only unreachable never ends one (PERSO-304).
pub const DISCARDED_FILING_SECS: i64 = 7 * 24 * 3600;

/// How long a send the transport never reached the server for is sent again
/// on its own, counted from `created`, when it was queued
/// ([`mp_protocol::send::UNREACHED_RETRY_HOURS`], PERSO-330). From then on
/// the drains park it in `failed` instead, so nothing leaves more than a day
/// after it was written, however long the machine was offline or shut.
pub const UNREACHED_RETRY_SECS: i64 = mp_protocol::send::UNREACHED_RETRY_HOURS * 3600;

/// The SMTP envelope a resumed submission needs, and what became of each
/// recipient in it.
///
/// Stored on the row rather than recovered from the message bytes because the
/// two are not the same thing: lettre drops the `Bcc` header when it builds the
/// message (that is what makes a Bcc blind), so a submission rebuilt from
/// headers alone would silently lose every blind recipient. The envelope is
/// the sender's own record of who the message is going to.
///
/// It is also the sender's record of who already has it (#0063). SMTP is one
/// conversation per recipient here (see [`crate::send::submit`]), so a
/// submission can end with some recipients holding the message and others not,
/// and the row has to survive a restart knowing which is which: `delivered` is
/// what a retry must skip, `rejected` is what the user has to be told about.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Envelope {
    /// Envelope sender, as the `MAIL FROM` address is derived from it.
    pub from: String,
    /// Every recipient with its header role, in the order they were built.
    pub recipients: Vec<(String, crate::send::RecipientRole)>,
    /// The recipients whose own `RCPT TO`/`DATA` ended in a 250. Never
    /// submitted again, by any path, which is what keeps a retry from
    /// delivering twice.
    pub delivered: Vec<String>,
    /// The recipients the server refused for good, with the reason it gave.
    /// Never submitted again either: a 5xx does not become a 250 by waiting.
    pub rejected: Vec<(String, String)>,
    /// The recipients the last submission pass never reached: the lookup,
    /// the connect or the TLS handshake failed, so nothing was sent to them
    /// (PERSO-330). Replaced by every pass that records verdicts and
    /// cleared by [`retry`], so it describes the last pass: on a queued row
    /// it is what the drains retry for a day
    /// ([`OutboxRow::retries_unreached`]), and on a parked one what a retry
    /// cannot deliver twice. An older build skips the line, and a parked
    /// row without it reads as one that may have reached them
    /// ([`OutboxRow::may_be_delivered`]).
    pub unsent: Vec<String>,
    /// The submission marker ([`OutboxRow::submission_started_at`]) of the
    /// pass that wrote [`Envelope::unsent`]: the lines speak for that pass
    /// alone. An older build's retry clears the marker and leaves the
    /// envelope, so a later pass parked under another marker finds lines
    /// that are not its own, and they are not honoured.
    pub unsent_at: Option<i64>,
    /// When the drains stopped retrying the row, as a unix time: it had not
    /// reached the server [`UNREACHED_RETRY_SECS`] after it was queued, so
    /// it was parked in `failed` (PERSO-330). What tells the user that
    /// `mp outbox retry` sends it ([`OutboxRow::retry_stopped`]); cleared by
    /// [`retry`], and skipped by an older build.
    pub retry_stopped: Option<i64>,
    /// The draft this submission was built from, when it came from one. The
    /// durable half of the admission gate: a second send of the same draft
    /// finds this row instead of enqueuing a second copy (#0063).
    pub draft_key: Option<String>,
    /// The server-side draft a staged Graph submission created for this row
    /// and has not yet sent or discarded ([`crate::graph_send`], #0063 item
    /// 3): the one item a resume may send in place of creating another, and
    /// the one it must discard before creating another.
    pub graph_draft: Option<String>,
    /// The draft's copy in the server's Drafts folder (#0143), as
    /// `(mailbox, server_message_id)`: what the row's transition out of
    /// `pending_send` queues a delete of once every recipient holds the
    /// message. Carried across a store rebuild with the rest of the envelope.
    pub draft_copy: Option<(String, String)>,
    /// When the row was discarded while some recipient may hold the
    /// invitation version it carries, as a unix time: the row then stays in
    /// `sent_pending_append` only to file its copy in the server's Sent
    /// folder, out of every outbox view ([`discard`], PERSO-304).
    pub discarded: Option<i64>,
    /// When the server itself first refused the copy of a discarded row
    /// after its discard ([`AppendOutcome::Refused`]), as a unix time: the
    /// week [`DISCARDED_FILING_SECS`] runs from here.
    pub first_refused: Option<i64>,
    /// The hash of the draft the message was built from
    /// ([`crate::send::draft_change::draft_hash`]): what a submission from
    /// the outbox compares the draft file with, since the user may edit it
    /// while the message waits. Absent on a row an older build queued and on
    /// a message built from no draft, which are sent without the comparison.
    pub draft_hash: Option<String>,
    /// When the row was withdrawn unsent because its draft changed while it
    /// waited ([`withdraw`]), as a unix time.
    pub withdrawn: Option<i64>,
    /// When the row was parked because its draft left the server's Drafts
    /// folder on another machine ([`park_left_drafts`]), as a unix time;
    /// cleared by [`retry`].
    pub left_drafts: Option<i64>,
    /// When the message went out although its draft had been edited since it
    /// was built, as a unix time: the edited file stayed in Drafts
    /// ([`note_draft_kept`]), and the row is listed until the user discards it.
    pub draft_kept: Option<i64>,
    /// Set by [`retry`] of a row that may have reached its recipients
    /// ([`OutboxRow::may_be_delivered`]): the retry clears the marker that
    /// said so, and the row must still not be withdrawn for its draft.
    pub unclear: bool,
}

/// Two recipient strings that name the same recipient.
///
/// Compared as written rather than by parsed address: the strings in
/// `recipients` are the ones the send path attempted, so the verdicts come
/// back in exactly that spelling. Case and surrounding space are the only
/// slack allowed.
fn same_recipient(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Flatten a value into one line, so it cannot forge an encoding line break.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

impl Envelope {
    /// One `role:address` per line, `from` first.
    ///
    /// A hand-rolled encoding rather than JSON because the shape is a handful
    /// of fields of plain text and an address can hold neither a newline nor a
    /// colon before its role prefix. The per-recipient verdicts are further
    /// lines of the same shape, so a file written by an older build decodes as
    /// "nothing recorded yet", which is the truth about it.
    pub fn encode(&self) -> String {
        let mut out = format!("from:{}", one_line(&self.from));
        for (addr, role) in &self.recipients {
            out.push('\n');
            out.push_str(match role {
                crate::send::RecipientRole::To => "to:",
                crate::send::RecipientRole::Cc => "cc:",
                crate::send::RecipientRole::Bcc => "bcc:",
            });
            out.push_str(&one_line(addr));
        }
        for addr in &self.delivered {
            out.push_str("\ndelivered:");
            out.push_str(&one_line(addr));
        }
        for addr in &self.unsent {
            out.push_str("\nunsent:");
            out.push_str(&one_line(addr));
        }
        if let Some(at) = self.unsent_at {
            out.push_str(&format!("\nunsent-at:{at}"));
        }
        if let Some(at) = self.retry_stopped {
            out.push_str(&format!("\nretry-stopped:{at}"));
        }
        for (addr, reason) in &self.rejected {
            out.push_str("\nrejected:");
            out.push_str(&one_line(addr));
            out.push('\t');
            out.push_str(&one_line(reason));
        }
        if let Some(key) = &self.draft_key {
            out.push_str("\ndraft:");
            out.push_str(&one_line(key));
        }
        if let Some(id) = &self.graph_draft {
            out.push_str("\ngraph-draft:");
            out.push_str(&one_line(id));
        }
        if let Some((mailbox, message_id)) = &self.draft_copy {
            out.push_str("\ndraft-copy:");
            out.push_str(&one_line(message_id));
            out.push('\t');
            out.push_str(&one_line(mailbox));
        }
        if let Some(at) = self.discarded {
            out.push_str(&format!("\ndiscarded:{at}"));
        }
        if let Some(at) = self.first_refused {
            out.push_str(&format!("\ndiscard-refused:{at}"));
        }
        if let Some(hash) = &self.draft_hash {
            out.push_str("\ndraft-hash:");
            out.push_str(&one_line(hash));
        }
        if let Some(at) = self.withdrawn {
            out.push_str(&format!("\nwithdrawn:{at}"));
        }
        if let Some(at) = self.left_drafts {
            out.push_str(&format!("\nleft-drafts:{at}"));
        }
        if let Some(at) = self.draft_kept {
            out.push_str(&format!("\ndraft-kept:{at}"));
        }
        if self.unclear {
            out.push_str("\nunclear:1");
        }
        out
    }

    /// Parse [`Envelope::encode`]. Unknown lines are skipped rather than
    /// failing the row: a readable partial envelope is still better than
    /// refusing to load a submission that has to be shown to a human.
    pub fn decode(text: &str) -> Self {
        use crate::send::RecipientRole;
        let mut env = Envelope::default();
        for line in text.lines() {
            let Some((role, addr)) = line.split_once(':') else {
                continue;
            };
            match role {
                "from" => env.from = addr.to_string(),
                "to" => env.recipients.push((addr.to_string(), RecipientRole::To)),
                "cc" => env.recipients.push((addr.to_string(), RecipientRole::Cc)),
                "bcc" => env.recipients.push((addr.to_string(), RecipientRole::Bcc)),
                "delivered" => env.delivered.push(addr.to_string()),
                "unsent" => env.unsent.push(addr.to_string()),
                "unsent-at" => env.unsent_at = addr.parse().ok(),
                "retry-stopped" => env.retry_stopped = addr.parse().ok(),
                "rejected" => {
                    let (addr, reason) = addr.split_once('\t').unwrap_or((addr, ""));
                    env.rejected.push((addr.to_string(), reason.to_string()));
                }
                "draft" => env.draft_key = Some(addr.to_string()),
                "graph-draft" => env.graph_draft = Some(addr.to_string()),
                "draft-copy" => {
                    if let Some((message_id, mailbox)) = addr.split_once('\t') {
                        env.draft_copy = Some((mailbox.to_string(), message_id.to_string()));
                    }
                }
                "discarded" => env.discarded = addr.parse().ok(),
                "discard-refused" => env.first_refused = addr.parse().ok(),
                "draft-hash" => env.draft_hash = Some(addr.to_string()),
                "withdrawn" => env.withdrawn = addr.parse().ok(),
                "left-drafts" => env.left_drafts = addr.parse().ok(),
                "draft-kept" => env.draft_kept = addr.parse().ok(),
                "unclear" => env.unclear = true,
                _ => {}
            }
        }
        env
    }

    /// True when there is enough here to submit from.
    pub fn is_submittable(&self) -> bool {
        !self.from.is_empty() && !self.recipients.is_empty()
    }

    pub fn is_delivered(&self, addr: &str) -> bool {
        self.delivered.iter().any(|a| same_recipient(a, addr))
    }

    pub fn is_rejected(&self, addr: &str) -> bool {
        self.rejected.iter().any(|(a, _)| same_recipient(a, addr))
    }

    /// Whether the last pass never reached `addr` ([`Envelope::unsent`]).
    pub fn is_unsent(&self, addr: &str) -> bool {
        self.unsent.iter().any(|a| same_recipient(a, addr))
    }

    /// The recipients that have neither taken the message nor been refused it.
    /// Exactly what a resubmission may attempt, and nothing else.
    pub fn outstanding(&self) -> Vec<(String, crate::send::RecipientRole)> {
        self.recipients
            .iter()
            .filter(|(addr, _)| !self.is_delivered(addr) && !self.is_rejected(addr))
            .cloned()
            .collect()
    }

    /// Record a 250. Idempotent, and it wins over an earlier rejection: a
    /// recipient that has the message must never be attempted again whatever
    /// else was said about it.
    pub fn record_delivered(&mut self, addr: &str) {
        self.rejected.retain(|(a, _)| !same_recipient(a, addr));
        if !self.is_delivered(addr) {
            self.delivered.push(addr.to_string());
        }
    }

    /// Record a refusal that will not change on a retry. Ignored for a
    /// recipient that already took the message.
    pub fn record_rejected(&mut self, addr: &str, reason: &str) {
        if self.is_delivered(addr) || self.is_rejected(addr) {
            return;
        }
        self.rejected.push((addr.to_string(), reason.to_string()));
    }

    /// The line a message that reached some but not all of its recipients
    /// carries for the rest of its life, in `last_error` and therefore in
    /// `mp outbox list`. `None` when nobody was refused.
    pub fn partial_note(&self) -> Option<String> {
        if self.rejected.is_empty() {
            return None;
        }
        let refused = self
            .rejected
            .iter()
            .map(|(addr, reason)| {
                if reason.is_empty() {
                    addr.clone()
                } else {
                    format!("{addr} ({reason})")
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        Some(format!(
            "delivered to {} of {} recipient(s); never delivered to {refused}",
            self.delivered.len(),
            self.recipients
                .len()
                .max(self.delivered.len() + self.rejected.len()),
        ))
    }
}

/// What one submission pass did to each recipient it attempted (#0063).
///
/// The five buckets are the answers the state machine can act on, and every
/// recipient of the pass lands in exactly one of them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecipientVerdicts {
    /// A 250 of its own. Terminal for that recipient.
    pub delivered: Vec<String>,
    /// A refusal that will not change (a 5xx, an address the transport cannot
    /// even form an envelope from). Terminal for that recipient.
    pub rejected: Vec<(String, String)>,
    /// A refusal that may well change (a 4xx, no connection, no credentials).
    /// The recipient stays outstanding and is attempted again under backoff.
    pub retryable: Vec<(String, String)>,
    /// No verdict came back, so the recipient may or may not hold the message.
    /// Parks the whole row for a human, and is never attempted automatically.
    pub ambiguous: Vec<(String, String)>,
    /// The connection was never set up (the lookup, the connect or the TLS
    /// handshake failed), so nothing was sent. Beside no `ambiguous`
    /// recipient the row stays outstanding and is attempted again under
    /// backoff, as a `retryable` one is, until [`UNREACHED_RETRY_SECS`]
    /// after it was queued, and is parked in `failed` from then on
    /// (PERSO-330). Its own bucket so the row's reason says nothing was
    /// sent, and so the day is counted.
    pub unsent: Vec<(String, String)>,
}

impl RecipientVerdicts {
    /// One line naming what happened, for `last_error`.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        let list = |what: &str, rs: &[(String, String)]| {
            let detail = rs
                .iter()
                .map(|(addr, reason)| format!("{addr}: {reason}"))
                .collect::<Vec<_>>()
                .join("; ");
            format!("{what} {detail}")
        };
        if !self.delivered.is_empty() {
            parts.push(format!("delivered to {}", self.delivered.join(", ")));
        }
        if !self.rejected.is_empty() {
            parts.push(list("refused for", &self.rejected));
        }
        if !self.retryable.is_empty() {
            parts.push(list("not yet delivered to", &self.retryable));
        }
        if !self.ambiguous.is_empty() {
            parts.push(list("no verdict for", &self.ambiguous));
        }
        if !self.unsent.is_empty() {
            parts.push(list("not sent to", &self.unsent));
        }
        if parts.is_empty() {
            "no recipients were attempted".to_string()
        } else {
            parts.join(" | ")
        }
    }
}

/// Refusal marker: this draft already has a submission the outbox owns, so a
/// second one would be a second copy in the recipient's mailbox (#0063).
///
/// Carried as an error rather than as a silent no-op because the caller has a
/// user in front of it who pressed send and is owed an answer.
#[derive(Debug)]
pub struct AlreadyInFlight(pub String);

impl std::fmt::Display for AlreadyInFlight {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AlreadyInFlight {}

/// True when an error is the admission gate refusing a duplicate send.
pub fn is_already_in_flight(err: &anyhow::Error) -> bool {
    err.chain().any(|c| c.is::<AlreadyInFlight>())
}

/// True when an error is the store being held by another writer.
///
/// The distinction the send path needs (#0063 review): a store that will not
/// open is a store that cannot answer "is this draft already in flight", and
/// the send may proceed without a durable record. A *busy* store is one that
/// can answer and has not been asked yet, so proceeding would drive past an
/// admission gate another process is holding. That one is retryable, not a
/// licence to send.
pub fn is_store_busy(err: &anyhow::Error) -> bool {
    err.chain().any(|c| {
        matches!(
            c.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::SqliteFailure(e, _))
                if matches!(
                    e.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                )
        )
    })
}

/// What the SMTP conversation did, from the state machine's point of view.
///
/// The distinction that matters is not "worked / did not work" but "does the
/// server possibly hold the message". Everything before the message bytes are
/// on the wire is a clean failure (no copy exists, retry is safe); everything
/// from there on is ambiguous (a copy may exist, retry may duplicate).
#[derive(Debug, Clone)]
pub enum SubmitOutcome {
    /// 250, for at least one recipient.
    Accepted,
    /// The failure happened before submission could have been accepted:
    /// no transport, no auth, a rejected recipient address, an unparseable
    /// envelope. Nothing was delivered, so the row stays submittable.
    CleanPreSubmission(String),
    /// The server refused the login itself (PERSO-296), before any recipient
    /// could take the message. Nothing was delivered, and nothing will be
    /// until the user acts, so the row stays submittable with no attempt
    /// spent and its retry time kept: the login gate, not the backoff, is
    /// what keeps the server from being asked again.
    LoginRefused(String),
    /// The failure leaves it unknown whether the server accepted the message:
    /// a dropped connection, a timeout. The row goes to `failed` for a human.
    Ambiguous(String),
    /// One verdict per recipient, from a transport that talks to them one at a
    /// time (#0063). The row transition is derived from the whole set, and the
    /// verdicts themselves are committed to the envelope so a later pass knows
    /// who already has the message.
    PerRecipient(RecipientVerdicts),
}

/// Marker error a [`SentMailbox`] attaches when the server itself answered
/// the Sent search or the APPEND with a refusal (an IMAP `NO` or `BAD`), as
/// against a connection that failed, timed out or was never made: only such
/// an answer counts towards giving up a discarded row's copy
/// ([`DISCARDED_FILING_SECS`]).
#[derive(Debug)]
pub struct SentRefused(pub String);

impl std::fmt::Display for SentRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the server refused it: {}", self.0)
    }
}

impl std::error::Error for SentRefused {}

/// Whether `err` is the server's refusal ([`SentRefused`]) rather than a
/// failure to reach it.
pub fn is_sent_refusal(err: &anyhow::Error) -> bool {
    err.chain().any(|c| c.is::<SentRefused>())
}

/// What the APPEND attempt did.
#[derive(Debug, Clone)]
pub enum AppendOutcome {
    /// `APPENDUID` (or, on a server without UIDPLUS, the tagged `OK` plus a
    /// lookup) acknowledged the copy.
    Appended { uid: Option<i64> },
    /// The dedup search found the message already in the Sent mailbox, so the
    /// APPEND was skipped. This is what makes a retry after an ambiguous
    /// APPEND safe.
    AlreadyPresent { uid: Option<i64> },
    /// The copy is not there and the row stays retryable: the server could
    /// not be reached or did not answer.
    Failed(String),
    /// The copy is not there because the server answered the Sent search or
    /// the APPEND with a refusal ([`SentRefused`]). The row stays retryable,
    /// but a discarded one refused again a week after the server's first
    /// refusal is given up ([`DISCARDED_FILING_SECS`]).
    Refused(String),
}

/// Marker error for a submission that never produced a verdict.
///
/// Attached by a transport (see [`crate::graph::GraphClient::send_mime`]) when
/// the request went out but no answer came back, so the message may or may not
/// have been accepted. [`classify_submission_error`] turns it into
/// [`SubmitOutcome::Ambiguous`], which parks the row in `failed` instead of
/// risking a duplicate.
#[derive(Debug)]
pub struct AmbiguousSubmission(pub String);

impl std::fmt::Display for AmbiguousSubmission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the server gave no verdict: {}", self.0)
    }
}

impl std::error::Error for AmbiguousSubmission {}

/// Read a failed submission's error chain: ambiguous when it carries an
/// [`AmbiguousSubmission`], a refused login when it carries a
/// [`crate::login_gate::LoginRejected`], a clean pre-submission failure
/// otherwise.
pub fn classify_submission_error(err: &anyhow::Error) -> SubmitOutcome {
    if err.chain().any(|c| c.is::<AmbiguousSubmission>()) {
        SubmitOutcome::Ambiguous(format!("{err:#}"))
    } else if crate::login_gate::login_rejected(err).is_some() {
        SubmitOutcome::LoginRefused(format!("{err:#}"))
    } else {
        SubmitOutcome::CleanPreSubmission(format!("{err:#}"))
    }
}

/// The IMAP operations the outbox needs, and nothing else.
///
/// Kept as a trait so the state machine can be tested against an in-memory
/// fake: the two acceptance criteria are crash windows, and reproducing those
/// against a live server is neither offline nor deterministic.
pub trait SentMailbox {
    /// `UID SEARCH HEADER MESSAGE-ID "<id>"` in `mailbox`. An empty result
    /// means "not there"; an error means "could not tell", which the caller
    /// treats as a retryable failure rather than as a miss.
    fn search_message_id(
        &mut self,
        mailbox: &str,
        message_id: &str,
    ) -> impl std::future::Future<Output = Result<Vec<u32>>> + Send;

    /// `APPEND` into `mailbox` with `\Seen`, returning the `APPENDUID` when the
    /// server offers one.
    fn append(
        &mut self,
        mailbox: &str,
        raw: &[u8],
    ) -> impl std::future::Future<Output = Result<Option<u32>>> + Send;
}

/// Base retry delay in seconds; each further attempt doubles it.
pub const BACKOFF_BASE_SECS: i64 = 30;
/// Ceiling on the retry delay, so a long-broken server settles at one attempt
/// per sync tick rather than drifting into never.
pub const BACKOFF_MAX_SECS: i64 = 900;

/// How long after `updated` a row with `attempts` failures may be retried.
pub fn backoff_secs(attempts: i64) -> i64 {
    if attempts <= 0 {
        return 0;
    }
    let shift = (attempts - 1).min(16) as u32;
    (BACKOFF_BASE_SECS.saturating_mul(1i64 << shift)).min(BACKOFF_MAX_SECS)
}

// ---------------------------------------------------------------------------
// Row lifecycle
// ---------------------------------------------------------------------------

/// Commit the raw message and its outbox row, *before* SMTP.
///
/// The blob file is written outside the transaction (idempotent and
/// content-addressed, per [`BlobStore::acquire`]'s contract) and the row plus
/// its blob reference go in together. When this returns, a crash can only lose
/// the SMTP attempt, never the message.
///
/// `target_mailbox` is `None` when the account saves no local copy; the row
/// then goes straight from `pending_send` to `done` on a 250.
///
/// An envelope that names a draft is admitted at most once at a time (#0063):
/// if that draft already has a row the outbox owns, this refuses with
/// [`AlreadyInFlight`] instead of queuing a second copy of the same message.
pub fn enqueue(
    store: &Store,
    blobs: &BlobStore,
    account: &str,
    target_mailbox: Option<&str>,
    message_id: &str,
    raw: &[u8],
    envelope: &Envelope,
) -> Result<i64> {
    let mut span = TimingSpan::with_context("outbox_enqueue", format!("{} bytes", raw.len()));
    // Before the blob is written, so a refused send leaves nothing behind.
    refuse_a_second_submission(store.conn(), account, envelope)?;
    let hash = blobs.write(raw)?;
    span.mark("blob_written");

    let now = unix_now();
    // IMMEDIATE, not the default DEFERRED: this transaction reads to decide
    // whether it may write, and under WAL a deferred read taken before a
    // competing enqueue commits turns the INSERT into `SQLITE_BUSY_SNAPSHOT`.
    // The loser of that race must see the winner's row and be refused by the
    // gate, not fail on the write (#0063 review).
    let tx = store
        .immediate_transaction()
        .context("opening the outbox enqueue transaction")?;
    // Again inside the transaction, where a concurrent enqueue that has
    // already committed is visible.
    refuse_a_second_submission(&tx, account, envelope)?;
    tx.execute(
        "INSERT INTO outbox (
            account, target_mailbox, message_id, raw_blob, state, attempts,
            last_error, appended_uid, created, updated, submission_started_at, envelope
         ) VALUES (?1, ?2, ?3, ?4, 'pending_send', 0, NULL, NULL, ?5, ?5, NULL, ?6)",
        rusqlite::params![
            account,
            target_mailbox,
            message_id,
            hash.as_str(),
            now,
            envelope.encode()
        ],
    )
    .context("inserting the outbox row")?;
    let id = tx.last_insert_rowid();
    blobs.acquire(&tx, &hash, raw.len() as u64)?;
    let unreferenced = drop_replaced(&tx, blobs, account, envelope)?;
    tx.commit().context("committing the outbox row")?;
    unreferenced.remove();
    span.mark("committed");

    info!("[outbox] queued {message_id} as row {id} for {account}");
    Ok(id)
}

/// How the draft key of an invitation opens that its client named by an id.
pub const INVITE_KEY: &str = "invite:";

/// Delete the rows the message of `envelope` just replaced in the outbox: the
/// withdrawn ones of its draft ([`withdraw`]), and for an invitation the ones
/// of the same request that reached nobody, since a retry of one would send
/// the invitation a second time.
fn drop_replaced(
    conn: &rusqlite::Connection,
    blobs: &BlobStore,
    account: &str,
    envelope: &Envelope,
) -> Result<crate::store::Unreferenced> {
    let Some(key) = envelope.draft_key.as_deref().map(one_line) else {
        return Ok(crate::store::Unreferenced::default());
    };
    let mut unreferenced = crate::store::Unreferenced::default();
    for row in rows_in_states(conn, account, "state = 'failed'")? {
        let of_this_draft = row
            .envelope
            .as_ref()
            .and_then(|envelope| envelope.draft_key.as_deref())
            .is_some_and(|other| one_line(other) == key);
        let replaced = row.is_withdrawn() || (key.starts_with(INVITE_KEY) && row.reached_nobody());
        if !(replaced && of_this_draft) {
            continue;
        }
        conn.execute("DELETE FROM outbox WHERE id = ?1", [row.id])
            .context("deleting a replaced outbox row")?;
        unreferenced.absorb(blobs.release(conn, &row.raw_blob)?);
    }
    Ok(unreferenced)
}

/// The durable half of the admission gate (#0063).
///
/// A draft is one message however many times the user presses send: the TUI
/// can reach [`crate::send::send_draft`] twice for the same draft (the cursor
/// send and the approved batch it is also in), and a draft whose file could
/// not be retired after a send is still sitting there to be sent again. Every
/// build mints a fresh `Message-ID`, so neither the outbox nor the Sent dedup
/// search would see the second one as the same message; the draft key is what
/// does.
///
/// Only rows the outbox still owns count. A `failed` row is a human's problem
/// and a `done` row is finished, so neither blocks a deliberate re-send.
fn refuse_a_second_submission(
    conn: &rusqlite::Connection,
    account: &str,
    envelope: &Envelope,
) -> Result<()> {
    let Some(key) = envelope.draft_key.as_deref() else {
        return Ok(());
    };
    // Compared flattened on both sides: the stored key went through `one_line`
    // on the way in, so a path-fallback key holding a tab or a trailing space
    // would never compare equal to its own encoding (#0063 review).
    if let Some((id, state)) = find_active_submission(conn, account, &[one_line(key)])? {
        return Err(anyhow::Error::new(AlreadyInFlight(format!(
            "this draft is already in the outbox as row {id} ({state}); \
             it is sent once, not twice"
        ))));
    }
    Ok(())
}

/// Refuse a send of a draft whose newest outbox row is `done` (#0063 review).
///
/// The second guard behind retiring the file when a resume finishes a send
/// ([`crate::send::retire_draft_of_row`]): a file that could not be retired is
/// still `approved`, [`refuse_a_second_submission`] sees only rows in flight,
/// and `mp draft send-approved` would send the message again under a fresh
/// `Message-ID`.
///
/// A deliberate re-send stays possible. The documented one, after a partial
/// delivery, is a file the send marked with the row's `Message-ID` whose
/// `status:` the user set back to `approved`; `sent_as` is that frontmatter
/// `message_id:`, and a file carrying the done row's id is let through.
///
/// A `failed` newest row blocks only when its send was started
/// (`submission_started_at` set): an ambiguous send, which may have reached
/// its recipients, or one whose last pass never reached the server
/// (PERSO-330), which the refusal says sent nothing. Only the row can
/// resend either under the same `Message-ID` (`mp outbox retry`, which on
/// Graph checks Sent Items first) or release it (`mp outbox discard`). A
/// row that failed with proof that nothing went out (before its send
/// started, or refused by every recipient) has its marker cleared, is a
/// human's call as at enqueue, and does not block.
pub fn refuse_a_finished_draft(
    store: &Store,
    account: &str,
    key: &str,
    sent_as: Option<&str>,
) -> Result<()> {
    let key = one_line(key);
    let mut stmt = store.conn().prepare(
        "SELECT id, state, message_id, envelope, submission_started_at FROM outbox
         WHERE account = ?1 ORDER BY id DESC",
    )?;
    let rows = stmt.query_map([account], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<String>>(3)?,
            row.get::<_, Option<i64>>(4)?,
        ))
    })?;
    for row in rows {
        let (id, state, message_id, encoded, started) = row?;
        let holds_the_draft = encoded
            .as_deref()
            .map(Envelope::decode)
            .and_then(|env| env.draft_key)
            .is_some_and(|other| one_line(&other) == key);
        if !holds_the_draft {
            continue;
        }
        if state == OutboxState::Done.as_str() && sent_as.map(str::trim) != Some(&*message_id) {
            return Err(anyhow::Error::new(AlreadyInFlight(format!(
                "this draft was already sent as {message_id} (outbox row {id}); it is sent \
                 once, not twice. To send it again on purpose, give it a new id: line"
            ))));
        }
        if state == OutboxState::Failed.as_str() && started.is_some() {
            // A row whose last pass never reached the server holds the draft
            // as well, since a send of it anew beside a later retry of the
            // row would deliver twice; it is told apart only in its words.
            let what = if load(store, id)?.is_some_and(|row| !row.may_be_delivered()) {
                "never reached the server, so nothing was sent; send it"
            } else {
                "may have reached its recipients; resend it"
            };
            return Err(anyhow::Error::new(AlreadyInFlight(format!(
                "this draft's last send ({message_id}, outbox row {id}) {what} as the same \
                 message with `mp outbox retry {id}`, or drop that row with \
                 `mp outbox discard {id}` to send the draft anew"
            ))));
        }
        return Ok(());
    }
    Ok(())
}

/// The active outbox submission whose draft key matches any of `keys`, as its
/// row id and state string.
///
/// "Active" is `pending_send` or `sent_pending_append`, the two states the
/// admission gate (#0063) owns; a `done` or `failed` row does not hold the
/// draft. `keys` are compared flattened on both sides, so a caller passes the
/// key already `one_line`d.
fn find_active_submission(
    conn: &rusqlite::Connection,
    account: &str,
    keys: &[String],
) -> Result<Option<(i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT id, state, envelope FROM outbox
         WHERE account = ?1 AND state IN ('pending_send', 'sent_pending_append')
         ORDER BY id",
    )?;
    let rows = stmt.query_map([account], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
        ))
    })?;
    for row in rows {
        let (id, state, encoded) = row?;
        let holds_the_draft = encoded
            .as_deref()
            .map(Envelope::decode)
            .and_then(|env| env.draft_key)
            .map(|other| one_line(&other))
            .is_some_and(|other| keys.contains(&other));
        if holds_the_draft {
            return Ok(Some((id, state)));
        }
    }
    Ok(None)
}

/// The active outbox submission still holding this draft, if any: its row id
/// and state.
///
/// This is the read side of the admission gate ([`refuse_a_second_submission`]
/// is the write side): it lets a delete refuse to pull a draft file out from
/// under an in-flight send (#0063). `keys` is the draft's key in every form a
/// send might have enqueued it under, `id:<id>` and its `path:<path>` fallback.
pub fn active_submission_for_draft(
    store: &Store,
    account: &str,
    keys: &[String],
) -> Result<Option<(i64, OutboxState)>> {
    let flattened: Vec<String> = keys.iter().map(|k| one_line(k)).collect();
    match find_active_submission(store.conn(), account, &flattened)? {
        Some((id, state)) => Ok(Some((
            id,
            OutboxState::parse(&state)
                .expect("outbox state came from the state column's CHECK set"),
        ))),
        None => Ok(None),
    }
}

/// The newest outbox row enqueued for the draft `key`, whatever its state:
/// what became of a message sent once under that key, which a caller that
/// must not send it twice reads before it sends it again (PERSO-348).
pub fn newest_for_draft(store: &Store, account: &str, key: &str) -> Result<Option<OutboxRow>> {
    let key = one_line(key);
    let mut stmt = store
        .conn()
        .prepare("SELECT id, envelope FROM outbox WHERE account = ?1 ORDER BY id DESC")?;
    let rows = stmt.query_map([account], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))
    })?;
    for row in rows {
        let (id, encoded) = row?;
        let holds_the_draft = encoded
            .as_deref()
            .map(Envelope::decode)
            .and_then(|env| env.draft_key)
            .is_some_and(|other| one_line(&other) == key);
        if holds_the_draft {
            return load(store, id);
        }
    }
    Ok(None)
}

/// Commit "the SMTP session is about to open" for a `pending_send` row.
///
/// The marker is what makes the resume path decidable: without it a
/// `pending_send` row found after a crash could equally be one that never
/// reached the transport (safe to send) and one that died between the first
/// byte and the 250 (a possible duplicate). Called immediately before the
/// submission and committed on its own, so the window it does not cover is the
/// one instruction between the commit and the connect.
///
/// Refuses any state but `pending_send`, so a caller that re-runs a send cannot
/// re-arm a row that has already left the transport.
/// The refusal is an error like a failed write: either way no marker landed,
/// and a send that went ahead would be one the resume cannot see.
pub fn mark_submission_started(store: &Store, id: i64) -> Result<()> {
    let now = unix_now();
    let changed = store
        .conn()
        .execute(
            "UPDATE outbox SET submission_started_at = ?2, updated = ?2
             WHERE id = ?1 AND state = 'pending_send'",
            rusqlite::params![id, now],
        )
        .context("marking the outbox row as entering submission")?;
    if changed == 0 {
        anyhow::bail!("outbox row {id} is not pending_send, so its send start was not recorded");
    }
    Ok(())
}

/// Record on a `pending_send` row which server-side draft a staged Graph
/// submission holds for it, or that it holds none any more (#0063 item 3).
///
/// Committed on its own, immediately after the draft is created and after it
/// is discarded, so a process that dies anywhere in between leaves a row that
/// names the item a resume has to send or clean up. A row that has left
/// `pending_send` is not touched: its draft, if any, is already settled.
pub fn set_graph_draft(store: &Store, id: i64, draft: Option<&str>) -> Result<()> {
    let Some(row) = load(store, id)? else {
        return Ok(());
    };
    if row.state != OutboxState::PendingSend {
        return Ok(());
    }
    let mut envelope = row.envelope.unwrap_or_default();
    envelope.graph_draft = draft.map(str::to_string);
    store
        .conn()
        .execute(
            "UPDATE outbox SET envelope = ?2 WHERE id = ?1 AND state = 'pending_send'",
            rusqlite::params![id, envelope.encode()],
        )
        .context("recording the Graph draft of an outbox row")?;
    Ok(())
}

/// Every `pending_send` row of one account, oldest first, marker or not and
/// without moving any of them.
///
/// The Graph resume reads these instead of [`sweep_pending_sends`]: a Graph
/// submission that died inside its delivering request can be settled by
/// asking the mailbox whether the message is in Sent Items, so a marker there
/// is a question to put to the server rather than a reason to park the row
/// ([`crate::graph_send::resume_rows`]).
pub fn pending_send_rows(store: &Store, account: &str) -> Result<Vec<OutboxRow>> {
    rows_in_states(store.conn(), account, "state = 'pending_send'")
}

/// Record what SMTP did. The only transition out of `pending_send`.
///
/// Returns the state the row is now in.
pub fn record_submission(
    store: &Store,
    blobs: &BlobStore,
    id: i64,
    outcome: &SubmitOutcome,
) -> Result<OutboxState> {
    let row = load(store, id)?
        .with_context(|| format!("outbox row {id} disappeared before its SMTP result"))?;
    if row.state != OutboxState::PendingSend {
        // Belt and braces: a second submission result for a row that already
        // left `pending_send` would be a double SMTP, so refuse to record it.
        warn!(
            "[outbox] ignoring an SMTP result for row {id}, already in state {}",
            row.state
        );
        return Ok(row.state);
    }

    let now = unix_now();
    match outcome {
        SubmitOutcome::Accepted => {
            if row.target_mailbox.is_none() {
                // Nothing to APPEND: the server saves the copy itself, or the
                // user asked for no local copy at all.
                finish_done(store, blobs, &row, None, now)?;
                owe_draft_copy_delete(store, &row);
                Ok(OutboxState::Done)
            } else {
                let tx = store
                    .conn()
                    .unchecked_transaction()
                    .context("opening the sent transition")?;
                tx.execute(
                    "UPDATE outbox SET state = 'sent_pending_append', last_error = NULL,
                     updated = ?2 WHERE id = ?1",
                    rusqlite::params![id, now],
                )
                .context("marking the outbox row sent_pending_append")?;
                owe_draft_copy_delete(store, &row);
                tx.commit().context("committing the sent transition")?;
                Ok(OutboxState::SentPendingAppend)
            }
        }
        SubmitOutcome::CleanPreSubmission(err) => {
            // The row stays submittable, so it must also stay *decidable*: the
            // marker goes back to NULL because this failure proves the server
            // never took the message, and `attempts` is bumped so the automatic
            // resubmission on the next resume backs off instead of hammering a
            // server that is refusing the message for a standing reason.
            store
                .conn()
                .execute(
                    "UPDATE outbox SET attempts = attempts + 1, last_error = ?2, updated = ?3,
                     submission_started_at = NULL WHERE id = ?1",
                    rusqlite::params![id, err, now],
                )
                .context("recording a clean pre-submission failure")?;
            Ok(OutboxState::PendingSend)
        }
        SubmitOutcome::LoginRefused(err) => {
            // As a clean failure, the marker goes back to NULL; unlike one,
            // no attempt is spent and `updated` stays, so the row goes out on
            // the first drain after the login is taken again, with no backoff
            // grown over the time the refusal was held (PERSO-296).
            store
                .conn()
                .execute(
                    "UPDATE outbox SET last_error = ?2, submission_started_at = NULL
                     WHERE id = ?1",
                    rusqlite::params![id, err],
                )
                .context("recording a refused login")?;
            Ok(OutboxState::PendingSend)
        }
        SubmitOutcome::Ambiguous(err) => {
            store
                .conn()
                .execute(
                    "UPDATE outbox SET state = 'failed', last_error = ?2, updated = ?3
                     WHERE id = ?1",
                    rusqlite::params![id, err, now],
                )
                .context("marking the outbox row failed")?;
            warn!(
                "[outbox] row {id} ({}) failed ambiguously and will not be re-sent: {err}",
                row.message_id
            );
            Ok(OutboxState::Failed)
        }
        SubmitOutcome::PerRecipient(verdicts) => {
            record_per_recipient(store, blobs, row, verdicts, now)
        }
    }
}

/// Fold one pass's per-recipient verdicts into the row (#0063).
///
/// The verdicts go into the envelope first, on their own commit: whatever the
/// row's state becomes, who holds the message is a fact about the world and
/// the next pass must not re-derive it. The crash window this leaves (verdicts
/// committed, state not) is the same one that has always sat between the 250
/// and its record, and it resolves the same way: the marker is still set, so
/// [`sweep_pending_sends`] parks the row for a human rather than re-sending.
///
/// The state then follows from what is left outstanding:
///
/// - a recipient with no verdict at all parks the row in `failed`, because a
///   message that may have been delivered is never re-sent automatically;
/// - a recipient the transport never reached keeps the row in `pending_send`
///   as one that can still be retried does, until [`UNREACHED_RETRY_SECS`]
///   after the row was queued, and parks it in `failed` from then on, its
///   retries stopped ([`Envelope::retry_stopped`], PERSO-330);
/// - recipients that can still be retried keep the row in `pending_send`, one
///   attempt older, so the backoff applies and only they are attempted again;
/// - otherwise every recipient is settled: the row goes on towards `done` when
///   at least one took the message, and to `failed` when the server refused
///   them all.
fn record_per_recipient(
    store: &Store,
    blobs: &BlobStore,
    mut row: OutboxRow,
    verdicts: &RecipientVerdicts,
    now: i64,
) -> Result<OutboxState> {
    let mut envelope = row.envelope.clone().unwrap_or_default();
    for addr in &verdicts.delivered {
        envelope.record_delivered(addr);
    }
    for (addr, reason) in &verdicts.rejected {
        envelope.record_rejected(addr, reason);
    }
    envelope.unsent = verdicts
        .unsent
        .iter()
        .map(|(addr, _)| addr.clone())
        .collect();
    envelope.unsent_at = (!envelope.unsent.is_empty())
        .then_some(row.submission_started_at)
        .flatten();
    // Nothing reached the server for the recipients still owed it, and none
    // came back without a verdict, so a re-send cannot deliver twice: the
    // drains send it again on its own for a day after it was queued, and a
    // pass from then on parks it, so it never leaves more than a day late.
    let unreached = verdicts.ambiguous.is_empty() && !verdicts.unsent.is_empty();
    let retries_stopped = unreached && now >= row.created + UNREACHED_RETRY_SECS;
    if retries_stopped {
        envelope.retry_stopped = Some(now);
    }
    store
        .conn()
        .execute(
            "UPDATE outbox SET envelope = ?2, updated = ?3 WHERE id = ?1",
            rusqlite::params![row.id, envelope.encode(), now],
        )
        .context("recording the per-recipient verdicts")?;
    row.envelope = Some(envelope.clone());

    let summary = verdicts.summary();
    if unreached && !retries_stopped {
        // A retryable failure's shape: the marker goes back to NULL, so the
        // sweep hands the row back, and the attempt arms the backoff.
        store
            .conn()
            .execute(
                "UPDATE outbox SET attempts = attempts + 1, last_error = ?2, updated = ?3,
                 submission_started_at = NULL WHERE id = ?1",
                rusqlite::params![row.id, summary, now],
            )
            .context("recording a submission that never reached the server")?;
        info!(
            "[outbox] row {} ({}) never reached the server; the drains send it again until {}: \
             {summary}",
            row.id,
            row.message_id,
            row.created + UNREACHED_RETRY_SECS
        );
        return Ok(OutboxState::PendingSend);
    }
    if !verdicts.ambiguous.is_empty() || !verdicts.unsent.is_empty() {
        store
            .conn()
            .execute(
                "UPDATE outbox SET state = 'failed', last_error = ?2, updated = ?3
                 WHERE id = ?1",
                rusqlite::params![row.id, summary, now],
            )
            .context("marking the outbox row failed")?;
        if retries_stopped {
            warn!(
                "[outbox] row {} ({}) still never reached the server a day after it was queued; \
                 parked, and only `mp outbox retry` sends it: {summary}",
                row.id, row.message_id
            );
        } else {
            warn!(
                "[outbox] row {} ({}) is parked and will not be re-sent on its own: {summary}",
                row.id, row.message_id
            );
        }
        return Ok(OutboxState::Failed);
    }

    if !envelope.outstanding().is_empty() {
        // Same shape as a clean pre-submission failure, and for the same
        // reason: nothing was accepted for these recipients, so the marker
        // goes back to NULL and the row stays decidable.
        store
            .conn()
            .execute(
                "UPDATE outbox SET attempts = attempts + 1, last_error = ?2, updated = ?3,
                 submission_started_at = NULL WHERE id = ?1",
                rusqlite::params![row.id, summary, now],
            )
            .context("recording a partly undelivered submission")?;
        return Ok(OutboxState::PendingSend);
    }

    if envelope.delivered.is_empty() {
        // A refusal from every recipient proves nothing went out, so the
        // marker goes back to NULL as it does after a clean failure: a
        // corrected resend of the same draft must not read this row as one
        // that may have reached its recipients.
        store
            .conn()
            .execute(
                "UPDATE outbox SET state = 'failed', last_error = ?2, updated = ?3,
                 submission_started_at = NULL WHERE id = ?1",
                rusqlite::params![row.id, summary, now],
            )
            .context("marking the outbox row failed")?;
        warn!(
            "[outbox] row {} ({}) was refused by every recipient: {summary}",
            row.id, row.message_id
        );
        return Ok(OutboxState::Failed);
    }

    // At least one recipient holds the message, and nothing is outstanding:
    // the Sent copy is owed exactly as it is after a clean 250. What the
    // partial case adds is the note, which survives into `done` so the row
    // stays listed until a human has seen who did not get it.
    // A draft copy goes only when every recipient has the message, the
    // condition its file is retired under: a partly delivered draft keeps
    // both (#0143).
    let delivered_to_all = envelope.rejected.is_empty();
    if row.target_mailbox.is_none() {
        finish_done(store, blobs, &row, None, now)?;
        if delivered_to_all {
            owe_draft_copy_delete(store, &row);
        }
        Ok(OutboxState::Done)
    } else {
        let tx = store
            .conn()
            .unchecked_transaction()
            .context("opening the sent transition")?;
        tx.execute(
            "UPDATE outbox SET state = 'sent_pending_append', last_error = ?2,
             updated = ?3 WHERE id = ?1",
            rusqlite::params![row.id, envelope.partial_note(), now],
        )
        .context("marking the outbox row sent_pending_append")?;
        if delivered_to_all {
            owe_draft_copy_delete(store, &row);
        }
        tx.commit().context("committing the sent transition")?;
        Ok(OutboxState::SentPendingAppend)
    }
}

/// Queue the removal of the sent draft's copies from the server's Drafts
/// folder (#0143), on the transition out of `pending_send` of a row whose
/// every recipient holds the message.
///
/// Best effort, like the post-send flag: the message went out, and a failure
/// to queue the delete must not make the send look failed. A copy that
/// outlives it is a draft whose file was retired, which the drafts mirror's
/// reconcile deletes at its next pass.
fn owe_draft_copy_delete(store: &Store, row: &OutboxRow) {
    let Some((mailbox, message_id)) = row
        .envelope
        .as_ref()
        .and_then(|envelope| envelope.draft_copy.clone())
    else {
        return;
    };
    let op = crate::ops::ServerOp::DeleteDraft {
        mailbox,
        message_id,
        uid: None,
        uidvalidity: None,
    };
    if let Err(e) = crate::pending_ops::enqueue_draft_op(store, &row.account, &op) {
        warn!(
            "[outbox] row {} was sent and the delete of its draft copy could not be queued: {e:#}",
            row.id
        );
    }
}

/// Record what the APPEND did.
pub fn record_append(
    store: &Store,
    blobs: &BlobStore,
    id: i64,
    outcome: &AppendOutcome,
) -> Result<OutboxState> {
    let row = load(store, id)?
        .with_context(|| format!("outbox row {id} disappeared before its APPEND result"))?;
    if row.state != OutboxState::SentPendingAppend {
        // Same belt and braces as `record_submission`: only a row that is
        // actually waiting for an APPEND may be completed by one. A second
        // result for a row already `done` would run `finish_done` twice and
        // release the raw blob twice, unlinking bytes another reference still
        // points at.
        warn!(
            "[outbox] ignoring an APPEND result for row {id}, already in state {}",
            row.state
        );
        return Ok(row.state);
    }
    let now = unix_now();
    match outcome {
        AppendOutcome::Appended { uid } | AppendOutcome::AlreadyPresent { uid } => {
            finish_done(store, blobs, &row, *uid, now)?;
            Ok(OutboxState::Done)
        }
        AppendOutcome::Failed(err) | AppendOutcome::Refused(err) => {
            // Only the server's own refusal ends a discarded row, and only a
            // week after the discard: a machine that was off or offline has
            // not offered the copy to anyone.
            if matches!(outcome, AppendOutcome::Refused(_)) && row.is_discarded() {
                let mut envelope = row.envelope.clone().unwrap_or_default();
                match envelope.first_refused {
                    Some(first) if now - first >= DISCARDED_FILING_SECS => {
                        give_up_filing(store, blobs, &row, err, now)?;
                        return Ok(OutboxState::Done);
                    }
                    Some(_) => {}
                    None => {
                        // The week starts at the server's first refusal.
                        envelope.first_refused = Some(now);
                        store
                            .conn()
                            .execute(
                                "UPDATE outbox SET envelope = ?2 WHERE id = ?1",
                                rusqlite::params![id, envelope.encode()],
                            )
                            .context("recording the first refusal of a discarded copy")?;
                    }
                }
            }
            // `attempts` was already incremented by `begin_append_attempt`
            // before the request went out, so a failure only records what went
            // wrong and restarts the backoff clock.
            store
                .conn()
                .execute(
                    "UPDATE outbox SET last_error = ?2, updated = ?3 WHERE id = ?1",
                    rusqlite::params![id, err, now],
                )
                .context("recording a failed APPEND")?;
            Ok(row.state)
        }
    }
}

/// The mailbox role a locally-ingested sent copy lands in.
pub const SENT_ROLE: &str = "sent";

/// `done`, the local ingest of the sent copy and the blob release.
///
/// Every path to `done` funnels through here, so the local `messages` row is
/// written exactly once per message however the row got there: appended by us,
/// found already present by the dedup search, or never appended at all because
/// the server saves the copy itself.
///
/// The ingest runs *before* the release, so the raw blob's refcount passes from
/// the outbox reference to the message's own reference without ever touching
/// zero (a zero would unlink the file, see [`BlobStore::release`]).
///
/// It is also where a send reaches the contacts index, whichever path
/// finished it (PERSO-237): the copy it inserted and the envelope's Bcc
/// recipients are owed to the index ([`crate::contacts::window::owe`]),
/// which the caller's bump or the next sync's merge takes.
fn finish_done(
    store: &Store,
    blobs: &BlobStore,
    row: &OutboxRow,
    uid: Option<i64>,
    now: i64,
) -> Result<()> {
    let contacts = crate::config::account_dir(&row.account);
    match blobs.read(&row.raw_blob) {
        Ok(raw) => match ingest_sent_copy(
            store,
            blobs,
            &row.account,
            SENT_ROLE,
            &raw,
            &row.message_id,
            uid,
        ) {
            Ok(inserted) => crate::contacts::window::owe(
                &contacts,
                inserted
                    .map(crate::contacts::window::Owed::Stored)
                    .into_iter()
                    .collect(),
            ),
            // A local copy that failed to materialise is a display
            // problem, not a delivery problem: the message is on the
            // server and the next Sent sync brings it in.
            Err(e) => warn!(
                "[outbox] row {} was sent but could not be ingested locally: {e:#}",
                row.id
            ),
        },
        Err(e) => warn!(
            "[outbox] row {} was sent but its raw blob is unreadable ({e:#}); \
             the local Sent copy waits for the next sync",
            row.id
        ),
    }

    // `done` clears the error it took to get here, with one exception: a
    // message some recipients never got keeps that note for good, because it
    // is the only place the user is ever told (#0063).
    // So does one whose edited draft stayed in Drafts, read from the row as it
    // is now, since an APPEND takes long enough for the note to land meanwhile.
    // A row the user discarded is not listed again for it.
    let current = load(store, row.id)?.unwrap_or_else(|| row.clone());
    let note = done_note(&current);
    let tx = store
        .conn()
        .unchecked_transaction()
        .context("opening the outbox completion transaction")?;
    tx.execute(
        "UPDATE outbox SET state = 'done', last_error = ?4, appended_uid = ?2, updated = ?3
         WHERE id = ?1",
        rusqlite::params![row.id, uid, now, note],
    )
    .context("marking the outbox row done")?;
    let unreferenced = blobs.release(&tx, &row.raw_blob)?;
    tx.commit().context("committing the outbox completion")?;
    unreferenced.remove();
    crate::contacts::window::owe(&contacts, blind_recipients(row));
    Ok(())
}

/// What a `done` row still has to say ([`unfinished_rows`]): who never got its
/// message, and that a newer text of its draft was not sent with it.
fn done_note(row: &OutboxRow) -> Option<String> {
    let envelope = row.envelope.as_ref().filter(|_| !row.is_discarded())?;
    let kept = envelope.draft_kept.map(|_| DRAFT_KEPT.to_string());
    let notes: Vec<String> = envelope.partial_note().into_iter().chain(kept).collect();
    (!notes.is_empty()).then(|| notes.join("; "))
}

/// The Bcc recipients of a finished row, one observation each: the Sent copy
/// carries no `Bcc:` header, so the envelope is the one record of them.
fn blind_recipients(row: &OutboxRow) -> Vec<crate::contacts::window::Owed> {
    let Some(envelope) = &row.envelope else {
        return Vec::new();
    };
    let date = chrono::Utc::now().to_rfc3339();
    envelope
        .recipients
        .iter()
        .filter(|(_, role)| *role == crate::send::RecipientRole::Bcc)
        .map(|(address, _)| {
            crate::contacts::window::Owed::Unstored(crate::sync::FreshObservation {
                sequence: 0,
                role: crate::types::MailboxRole::Sent,
                from: String::new(),
                to: String::new(),
                cc: None,
                bcc: Some(address.clone()),
                date: date.clone(),
            })
        })
        .collect()
}

/// Drop a terminal row and its blob reference.
///
/// The one way a `failed` row's bytes are released: while the row is parked for
/// inspection the reference is deliberately held, so this has to be explicit.
///
/// A row that carries a version of an invitation (an iMIP `REQUEST` or
/// `CANCEL`) which some recipient may hold has its copy filed in the local
/// Sent mailbox first ([`keep_the_version`]), so the version stays on the
/// organizer's agenda and a later change is built on it, at a higher
/// `SEQUENCE` (PERSO-204). Whether it did is the answer, since the agenda
/// then changed and the caller tells the clients so.
///
/// That local copy is the store's, and the store is a cache: a store rebuilt
/// from the server would lose it, and the next change would reuse the
/// `SEQUENCE` on the version before. On an account that APPENDs its own
/// copies the row is therefore not dropped but kept in
/// `sent_pending_append`, marked [`Envelope::discarded`], so the drain files
/// the copy in the server's Sent folder like any sent message's
/// ([`keep_for_filing`], PERSO-304). Such a row is out of every outbox view
/// ([`unfinished_rows`], [`counts`]) and is not discarded a second time; an
/// APPEND that still fails [`DISCARDED_FILING_SECS`] after the discard is
/// given up, the copy staying local. An account whose server files its own
/// copy (Gmail, Proton) or that keeps none drops the row as before.
pub fn discard(store: &Store, blobs: &BlobStore, id: i64) -> Result<bool> {
    discard_row(store, blobs, id, false)
}

/// [`discard`] for a Microsoft Graph row: a row that is not `done` may have
/// left a draft on the server, so a [`ServerCleanup`] naming its `Message-ID`
/// and recorded draft is committed with the delete (#0063 review). The next
/// Graph resume removes those drafts and the cleanup
/// ([`crate::send::graph_submit::clear_server_cleanups`]), so the discard
/// needs no network and leaves nothing on the server that nothing names.
///
/// A Graph row is always dropped: `sendMail` files its copy in Sent Items
/// itself, and the drain APPENDs over IMAP, which a Graph account has none
/// of.
pub fn discard_graph(store: &Store, blobs: &BlobStore, id: i64) -> Result<bool> {
    discard_row(store, blobs, id, true)
}

fn discard_row(store: &Store, blobs: &BlobStore, id: i64, graph: bool) -> Result<bool> {
    let Some(row) = load(store, id)? else {
        return Ok(false);
    };
    discard_loaded(store, blobs, row, graph)
}

/// [`discard_row`] of `row` as it was read.
fn discard_loaded(store: &Store, blobs: &BlobStore, row: OutboxRow, graph: bool) -> Result<bool> {
    let id = row.id;
    if let Some(refusal) = discarded_refusal(&row) {
        anyhow::bail!("{refusal}");
    }
    // A row discarded once and listed again (given up, or parked by a store
    // rebuild) filed its version at that discard and goes for good now.
    // Before the release, so the blob passes from the row's reference to
    // the copy's without touching zero, as in [`finish_done`].
    let kept = !row.is_discarded() && keep_the_version(store, blobs, &row)?;
    if kept && !graph && row.target_mailbox.is_some() {
        // A drain that finished the row since it was read filed its copy in
        // Sent itself, which is all the kept row was for.
        keep_for_filing(store, &row)?;
        return Ok(true);
    }
    let tx = store
        .conn()
        .unchecked_transaction()
        .context("opening the outbox discard transaction")?;
    // The row holds its blob reference exactly while it is not `done`
    // (`finish_done` and `give_up_filing` release it in the transaction
    // that ends the row), and the drain holds no slot this discard takes,
    // so it may have finished the row since it was read: the release goes
    // with the delete of a row that is still not `done`, never with the
    // state that was read.
    let still_held = tx
        .execute("DELETE FROM outbox WHERE id = ?1 AND state <> 'done'", [id])
        .context("deleting the outbox row")?
        == 1;
    if !still_held {
        tx.execute("DELETE FROM outbox WHERE id = ?1", [id])
            .context("deleting the outbox row")?;
    }
    let mut unreferenced = crate::store::Unreferenced::default();
    if still_held {
        unreferenced = blobs.release(&tx, &row.raw_blob)?;
        if graph {
            let graph_draft = row.envelope.as_ref().and_then(|e| e.graph_draft.clone());
            owe_graph_cleanup(&tx, &row, graph_draft)?;
        }
    }
    tx.commit().context("committing the outbox discard")?;
    unreferenced.remove();
    Ok(kept)
}

/// Record that the server may keep a draft of `row`, which left the outbox
/// unsent, for the next Graph resume to remove ([`ServerCleanup`]).
fn owe_graph_cleanup(
    conn: &rusqlite::Connection,
    row: &OutboxRow,
    graph_draft: Option<String>,
) -> Result<()> {
    conn.execute(
        &format!(
            "INSERT INTO {} (account, message_id, graph_draft, created)
             VALUES (?1, ?2, ?3, ?4)",
            crate::store::schema::GRAPH_CLEANUPS_TABLE
        ),
        rusqlite::params![row.account, row.message_id, graph_draft, unix_now()],
    )
    .context("recording the Graph cleanup of a row that left the outbox")?;
    Ok(())
}

/// Whether some recipient may hold the message of `row`: one took it, the
/// server took it whole (`sent_pending_append`), a submission started that
/// came back with no verdict (a `pending_send` row with its marker set, a
/// `failed` row with a recipient neither delivered nor refused for good),
/// or a `failed` row records no verdicts at all. A row never submitted, one
/// every recipient refused for good, and one whose last pass never reached
/// the server for the recipients it still owes (PERSO-330, the row the
/// drains parked once its day of retries was over among them) reached
/// nobody, unless an earlier pass delivered it to someone.
pub(crate) fn someone_may_hold(row: &OutboxRow) -> bool {
    let delivered = row
        .envelope
        .as_ref()
        .is_some_and(|envelope| !envelope.delivered.is_empty());
    match row.state {
        OutboxState::Done => false,
        OutboxState::SentPendingAppend => true,
        OutboxState::PendingSend => delivered || row.submission_started_at.is_some(),
        OutboxState::Failed => match &row.envelope {
            None => true,
            Some(envelope) => {
                delivered || (!envelope.outstanding().is_empty() && !row.owed_never_reached())
            }
        },
    }
}

/// File the copy of the invitation version `row` carries in the local Sent
/// mailbox, before a discard drops the row, when some recipient may hold it
/// ([`someone_may_hold`]); a plain mail, a reply, and a version nobody can
/// hold are left alone (PERSO-204). Whether it filed one is the answer.
///
/// The organizer's agenda and [`crate::reconcile::next_sequence`] read the
/// account's sent copies only, and a discarded row files none, so without
/// this the version an attendee holds would be unknown to the account: the
/// next change would be built on the version before it, to its attendees,
/// at the `SEQUENCE` the attendee already holds. The copy goes in under a
/// synthetic UID ([`ingest_sent_copy`]), which no IMAP prune reaches (it is
/// above every UID a server issues) and which a server copy, if the server
/// has one, takes over through its `Message-ID`. A copy that cannot be
/// filed fails the discard rather than lose the version.
fn keep_the_version(store: &Store, blobs: &BlobStore, row: &OutboxRow) -> Result<bool> {
    if !someone_may_hold(row) {
        return Ok(false);
    }
    let raw = blobs
        .read(&row.raw_blob)
        .with_context(|| format!("reading outbox row {} before its discard", row.id))?;
    if !carries_a_version(&raw) {
        return Ok(false);
    }
    ingest_sent_copy(
        store,
        blobs,
        &row.account,
        SENT_ROLE,
        &raw,
        &row.message_id,
        None,
    )
    .with_context(|| {
        format!(
            "filing the invitation outbox row {} carries before its discard",
            row.id
        )
    })?;
    Ok(true)
}

/// Whether `raw` is a version of an invitation: an iMIP `REQUEST` or
/// `CANCEL`, which the organizer's agenda and the next `SEQUENCE` are built
/// on (PERSO-204).
fn carries_a_version(raw: &[u8]) -> bool {
    crate::calendar::itip_of_message(raw)
        .is_some_and(|itip| matches!(itip.method.as_deref(), Some("REQUEST" | "CANCEL")))
}

/// Whether a [`discard`] of `row` would keep the invitation version it
/// carries ([`keep_the_version`]), which is what the outbox listing tells
/// a client before it asks (PERSO-308): the row is not discarded already,
/// some recipient may hold it, and its bytes are an invitation version.
pub fn discard_keeps_version(blobs: &BlobStore, row: &OutboxRow) -> Result<bool> {
    if row.is_discarded() || !someone_may_hold(row) {
        return Ok(false);
    }
    let raw = blobs
        .read(&row.raw_blob)
        .with_context(|| format!("reading outbox row {}", row.id))?;
    Ok(carries_a_version(&raw))
}

/// File again, from its own bytes, the local Sent copy of every row of
/// `store` the user discarded and that still holds them (not `done`): what
/// [`keep_the_version`] filed at the discard, which a store rebuild drops
/// with the rest of `messages` while it carries the row (PERSO-304).
/// [`crate::store::Store::open`] calls it once a rebuild has carried the
/// outbox, before anything reads the agenda or the next `SEQUENCE`. The
/// ingest is the one [`ingest_sent_copy`] does, so a copy already there is
/// left as it is; one that cannot be filed is logged and the rest go on, as
/// nothing may fail an open. Answers how many it filed.
pub fn refile_discarded(store: &Store, blobs: &BlobStore) -> usize {
    let ids: Vec<i64> = match store
        .conn()
        .prepare("SELECT id FROM outbox WHERE state <> 'done' ORDER BY id")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()
        }) {
        Ok(ids) => ids,
        Err(e) => {
            warn!("[outbox] could not list the discarded rows after a rebuild: {e}");
            return 0;
        }
    };
    let mut filed = 0;
    for id in ids {
        let row = match load(store, id) {
            Ok(Some(row)) if row.is_discarded() => row,
            Ok(_) => continue,
            Err(e) => {
                warn!("[outbox] row {id} could not be read after a rebuild: {e:#}");
                continue;
            }
        };
        let refiled = blobs.read(&row.raw_blob).and_then(|raw| {
            ingest_sent_copy(
                store,
                blobs,
                &row.account,
                SENT_ROLE,
                &raw,
                &row.message_id,
                None,
            )
        });
        match refiled {
            Ok(_) => filed += 1,
            Err(e) => warn!(
                "[outbox] the discarded row {} ({}) lost its local Sent copy in a store rebuild \
                 and it could not be filed again ({e:#}); until its copy reaches Sent on the \
                 server, the agenda shows the version before it",
                row.id, row.message_id
            ),
        }
    }
    filed
}

/// Why `row` cannot be discarded or retried, when the user discarded it
/// already ([`OutboxRow::is_discarded`]): it is no message to send, and
/// what is left of it, the filing of its copy, happens on its own.
pub fn discarded_refusal(row: &OutboxRow) -> Option<String> {
    if !row.is_filing() {
        return None;
    }
    let id = row.id;
    if row.is_record() {
        return Some(format!(
            "outbox row {id} records a message sent to nobody; there is nothing to send or \
             discard"
        ));
    }
    Some(match row.state {
        OutboxState::SentPendingAppend => format!(
            "outbox row {id} was discarded already; its copy is filed in {} on its own",
            row.target_mailbox.as_deref().unwrap_or("Sent")
        ),
        _ => format!("outbox row {id} was discarded already"),
    })
}

/// Why `row` cannot be retried, when the user discarded it: a discarded row
/// is never sent again, whatever state it is in. One still filing its copy
/// says so ([`discarded_refusal`]); one that ended otherwise (given up, or
/// parked by a store rebuild that could not read its state) is the user's
/// to drop with a discard.
///
/// Nor can a row withdrawn because its draft changed ([`withdraw`]): its text
/// is the one the user replaced.
pub fn retry_refusal(row: &OutboxRow) -> Option<String> {
    if row.is_withdrawn() {
        return Some(format!(
            "outbox row {} holds the text from before its draft was edited, so it is not sent \
             again; approve the draft and send it, or discard the row to remove it",
            row.id
        ));
    }
    if !row.is_discarded() {
        return None;
    }
    discarded_refusal(row).or_else(|| {
        Some(format!(
            "outbox row {} was discarded, so it is not sent again; discard it to remove it",
            row.id
        ))
    })
}

/// Turn the discarded `row`, whose invitation version [`keep_the_version`]
/// filed locally, into one that only files its copy in the server's Sent
/// folder ([`discard`]): `sent_pending_append`, marked
/// [`Envelope::discarded`], its error cleared, its bytes held until the
/// drain's [`finish_done`] releases them.
///
/// The mark also releases the draft the row was sent from, as dropping the
/// row did: a send of that draft is the user's call again
/// ([`refuse_a_second_submission`], [`refuse_a_finished_draft`]). An APPEND
/// attempted before the discard may have landed, so a row already waiting
/// for one keeps its attempt count, which has the drain search Sent first;
/// any other row has started none. Answers whether it kept the row: not
/// when a drain finished it since `row` was read, its copy filed already.
fn keep_for_filing(store: &Store, row: &OutboxRow) -> Result<bool> {
    let now = unix_now();
    let mut envelope = row.envelope.clone().unwrap_or_default();
    envelope.discarded = Some(now);
    envelope.draft_key = None;
    // Kept or reset in the statement, from the row as it is now: a drain
    // may have committed an APPEND attempt since `row` was read, and writing
    // back the count read then would hide that attempt from the dedup
    // search. A drain may also have finished the row since (the discard
    // holds no slot the drain takes): a `done` row released its bytes and
    // filed its copy, so it is left as it is.
    let changed = store
        .conn()
        .execute(
            "UPDATE outbox SET state = 'sent_pending_append', envelope = ?2,
             attempts = CASE WHEN state = 'sent_pending_append' THEN attempts ELSE 0 END,
             last_error = NULL, updated = ?3
             WHERE id = ?1 AND state IN ('pending_send', 'failed', 'sent_pending_append')",
            rusqlite::params![row.id, envelope.encode(), now],
        )
        .context("keeping a discarded invitation row to file its copy")?;
    if changed == 0 {
        info!(
            "[outbox] row {} ({}) was filed in Sent while it was being discarded; nothing \
             left to keep",
            row.id, row.message_id
        );
        return Ok(false);
    }
    info!(
        "[outbox] row {} ({}) discarded; its invitation version is kept and its copy goes to {}",
        row.id,
        row.message_id,
        row.target_mailbox.as_deref().unwrap_or("Sent")
    );
    Ok(true)
}

/// File `raw`, an invitation version the account sends nobody, as its own
/// Sent copy: the cancellation of an invitation that names no attendee
/// but its organizer, which is the organizer's record that the event is
/// off (PERSO-389).
///
/// The local copy goes in at once, under a synthetic UID
/// ([`ingest_sent_copy`]), so the agenda reads the change before this
/// returns. A row goes in too, as the one [`keep_for_filing`] leaves of a
/// discard: `sent_pending_append`, marked [`Envelope::discarded`], so no
/// outbox view lists it, no submission is ever made of it, and
/// [`refile_discarded`] files the local copy again after a store rebuild
/// while it lasts. With a `target_mailbox`, a drain APPENDs it to that
/// server Sent folder and ends it there; with none (the user wants no
/// server copy), it stays for good as the version's only durable record
/// ([`OutboxRow::is_record`]). Answers the row's id.
pub fn file_unsent(
    store: &Store,
    blobs: &BlobStore,
    account: &str,
    target_mailbox: Option<&str>,
    message_id: &str,
    raw: &[u8],
    from: &str,
) -> Result<i64> {
    ingest_sent_copy(store, blobs, account, SENT_ROLE, raw, message_id, None)
        .with_context(|| format!("filing {message_id} in the local Sent mailbox"))?;
    let hash = blobs.write(raw)?;
    let now = unix_now();
    let envelope = Envelope {
        from: from.to_string(),
        discarded: Some(now),
        ..Default::default()
    };
    let tx = store
        .immediate_transaction()
        .context("opening the outbox filing transaction")?;
    tx.execute(
        "INSERT INTO outbox (
            account, target_mailbox, message_id, raw_blob, state, attempts,
            last_error, appended_uid, created, updated, submission_started_at, envelope
         ) VALUES (?1, ?2, ?3, ?4, 'sent_pending_append', 0, NULL, NULL, ?5, ?5, NULL, ?6)",
        rusqlite::params![
            account,
            target_mailbox,
            message_id,
            hash.as_str(),
            now,
            envelope.encode()
        ],
    )
    .context("inserting the outbox filing row")?;
    let id = tx.last_insert_rowid();
    blobs.acquire(&tx, &hash, raw.len() as u64)?;
    tx.commit().context("committing the outbox filing row")?;
    match target_mailbox {
        Some(target) => info!(
            "[outbox] filing {message_id}, sent to nobody, in {target} as row {id} for {account}"
        ),
        None => info!(
            "[outbox] keeping {message_id}, sent to nobody, as row {id} for {account}, with no \
             server copy"
        ),
    }
    Ok(id)
}

/// End a discarded row whose copy the server's Sent folder refused again a
/// week or more after its first refusal ([`DISCARDED_FILING_SECS`]): `done`, its bytes
/// released, the local copy [`keep_the_version`] filed left as the only
/// one. The row keeps a note saying so, which keeps it in
/// [`unfinished_rows`] and in the counts until the user discards it, as a
/// partial delivery's note does.
fn give_up_filing(
    store: &Store,
    blobs: &BlobStore,
    row: &OutboxRow,
    err: &str,
    now: i64,
) -> Result<()> {
    let mailbox = row.target_mailbox.as_deref().unwrap_or("Sent");
    let note = format!(
        "discarded, and its copy could not be filed in Sent on the server ({mailbox}: {err}); \
         this version of the invitation exists only on this machine, and a store rebuilt \
         from the server will not have it"
    );
    warn!(
        "[outbox] row {} ({}) gave up filing its copy in {mailbox}, which the server still \
         refused a week after it first did ({err}); the version stays in the local store only",
        row.id, row.message_id
    );
    let tx = store
        .conn()
        .unchecked_transaction()
        .context("opening the give-up of a discarded row")?;
    tx.execute(
        "UPDATE outbox SET state = 'done', last_error = ?3, updated = ?2 WHERE id = ?1",
        rusqlite::params![row.id, now, note],
    )
    .context("ending a discarded row whose copy was never filed")?;
    let unreferenced = blobs.release(&tx, &row.raw_blob)?;
    tx.commit()
        .context("committing the give-up of a discarded row")?;
    unreferenced.remove();
    Ok(())
}

/// The server drafts a discarded Graph row may have left, still to be removed
/// (#0063 review): its `Message-ID` and the draft id it had recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerCleanup {
    pub id: i64,
    pub message_id: String,
    pub graph_draft: Option<String>,
}

/// Every server cleanup [`discard_graph`] recorded for one account, oldest
/// first.
pub fn server_cleanups(store: &Store, account: &str) -> Result<Vec<ServerCleanup>> {
    let mut stmt = store.conn().prepare(&format!(
        "SELECT id, message_id, graph_draft FROM {} WHERE account = ?1 ORDER BY id",
        crate::store::schema::GRAPH_CLEANUPS_TABLE
    ))?;
    let rows = stmt.query_map([account], |row| {
        Ok(ServerCleanup {
            id: row.get(0)?,
            message_id: row.get(1)?,
            graph_draft: row.get(2)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("reading the Graph cleanups")
}

/// Forget one server cleanup once its drafts are gone.
pub fn clear_server_cleanup(store: &Store, id: i64) -> Result<()> {
    store
        .conn()
        .execute(
            &format!(
                "DELETE FROM {} WHERE id = ?1",
                crate::store::schema::GRAPH_CLEANUPS_TABLE
            ),
            [id],
        )
        .context("clearing a Graph cleanup")?;
    Ok(())
}

/// One row by id.
pub fn load(store: &Store, id: i64) -> Result<Option<OutboxRow>> {
    let row = store
        .conn()
        .query_row(
            "SELECT id, account, target_mailbox, message_id, raw_blob, state, attempts,
                    last_error, appended_uid, created, updated, submission_started_at,
                    envelope
             FROM outbox WHERE id = ?1",
            [id],
            row_from_sql,
        )
        .optional()
        .context("loading an outbox row")?;
    Ok(row)
}

/// The newest row of `account` that queued the message `message_id`.
pub fn load_by_message_id(
    store: &Store,
    account: &str,
    message_id: &str,
) -> Result<Option<OutboxRow>> {
    let row = store
        .conn()
        .query_row(
            "SELECT id, account, target_mailbox, message_id, raw_blob, state, attempts,
                    last_error, appended_uid, created, updated, submission_started_at,
                    envelope
             FROM outbox WHERE account = ?1 AND message_id = ?2
             ORDER BY id DESC LIMIT 1",
            [account, message_id],
            row_from_sql,
        )
        .optional()
        .context("loading an outbox row by its Message-ID")?;
    Ok(row)
}

/// Every row in a non-terminal state, oldest first.
pub fn open_rows(store: &Store, account: &str) -> Result<Vec<OutboxRow>> {
    rows_in_states(
        store.conn(),
        account,
        "state IN ('pending_send', 'sent_pending_append')",
    )
}

/// Every row not `done` yet, oldest first: queued, sent with its copy still
/// to file, or parked in `failed`.
pub fn undone_rows(store: &Store, account: &str) -> Result<Vec<OutboxRow>> {
    rows_in_states(store.conn(), account, "state <> 'done'")
}

/// Every row that still has something to say, oldest first: what
/// `mp outbox list` shows.
///
/// `done` rows are the boring majority and say nothing an operator can act on,
/// so they are left out rather than paged over. The exception is a `done` row
/// that kept a note (#0063): a message one of its recipients never got is
/// exactly what an operator has to be told, and there is nowhere else to tell
/// them, so it stays listed until it is discarded.
///
/// A row the user discarded that still files its copy in Sent is left out
/// too: it is no message waiting to be sent, and there is nothing left to
/// do with it ([`discard`]).
pub fn unfinished_rows(store: &Store, account: &str) -> Result<Vec<OutboxRow>> {
    let mut rows = rows_in_states(
        store.conn(),
        account,
        "(state <> 'done' OR last_error IS NOT NULL)",
    )?;
    rows.retain(|row| !row.is_filing());
    Ok(rows)
}

fn rows_in_states(
    conn: &rusqlite::Connection,
    account: &str,
    predicate: &str,
) -> Result<Vec<OutboxRow>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT id, account, target_mailbox, message_id, raw_blob, state, attempts,
                last_error, appended_uid, created, updated, submission_started_at,
                envelope
         FROM outbox
         WHERE account = ?1 AND {predicate}
         ORDER BY id",
    ))?;
    let rows = stmt.query_map([account], row_from_sql)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// What a resume pass decided about this account's `pending_send` rows.
#[derive(Debug, Default)]
pub struct PendingSends {
    /// Rows whose marker is NULL: nothing of them reached the server, so the
    /// send path may submit them exactly as if they had just been enqueued.
    /// A row the drains retried for a day is not among them, but parked
    /// ([`sweep_pending_sends`]).
    pub resubmittable: Vec<OutboxRow>,
    /// Rows that carried a marker and have just been moved to `failed`. The
    /// message may or may not have been delivered, so nothing automatic can be
    /// safe; a human reads them with `mp outbox list`.
    pub stranded: Vec<i64>,
}

/// The outbox rows a submission in this process is working on, by store file
/// and row id (PERSO-280).
///
/// The marker alone cannot tell a crash leftover from a session under way: the
/// sweep runs on every drain (the sync tick, `sync`, `mp outbox retry`), so a
/// drain landing inside the seconds a live SMTP session takes reads a committed
/// marker with no verdict yet. Keyed by the store's path rather than the
/// account because the same row id exists in every account's store.
static LIVE_SUBMISSIONS: LazyLock<Mutex<HashSet<(PathBuf, i64)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// One row's slot in [`LIVE_SUBMISSIONS`]: taken by a send or a resume before
/// it marks the row, held until its verdict is committed, and released when
/// it is dropped, however the submission ended.
///
/// A row whose slot is held is neither parked nor resubmitted by
/// [`sweep_pending_sends`] or a resume. A slot dropped without a verdict (an
/// error between the marker and the record) leaves the row as ambiguous as a
/// crash would, and the next sweep parks it.
#[derive(Debug)]
pub struct LiveSubmission((PathBuf, i64));

impl LiveSubmission {
    /// `None` when a submission in this process already holds the row.
    pub fn claim(store: &Store, id: i64) -> Option<Self> {
        let slot = (store.path().to_path_buf(), id);
        let mut live = LIVE_SUBMISSIONS.lock().unwrap_or_else(|e| e.into_inner());
        live.insert(slot.clone()).then(|| LiveSubmission(slot))
    }

    /// Whether a submission in this process holds the row right now.
    pub fn is_held(store: &Store, id: i64) -> bool {
        let live = LIVE_SUBMISSIONS.lock().unwrap_or_else(|e| e.into_inner());
        live.contains(&(store.path().to_path_buf(), id))
    }
}

impl Drop for LiveSubmission {
    fn drop(&mut self) {
        let mut live = LIVE_SUBMISSIONS.lock().unwrap_or_else(|e| e.into_inner());
        live.remove(&self.0);
    }
}

/// Classify (and part-resolve) the `pending_send` rows left by a crash.
///
/// Runs before any resubmission, on startup and on every drain. The stranded
/// rows are transitioned here, one committed transaction each; the
/// resubmittable ones are handed back because SMTP belongs to the caller that
/// owns the credentials (see [`crate::send::resume_outbox`]). A row a
/// submission in this process holds ([`LiveSubmission`]) is in neither list:
/// its marker is a session still under way, whose verdict is about to be
/// recorded (PERSO-280).
///
/// A row the drains retry because its last pass never reached the server
/// ([`OutboxRow::retries_unreached`]) and whose day is over
/// ([`UNREACHED_RETRY_SECS`] after `created`) is parked here too, never
/// handed back: a machine shut or offline since its last pass would
/// otherwise send it more than a day after it was written (PERSO-330). It
/// is parked as that pass would have parked it, marker and all
/// ([`Envelope::unsent_at`]), so a send of its draft is held and a retry
/// is not warned about, with [`Envelope::retry_stopped`] set. It is in
/// neither list: nothing of it was sent, so it is no stranded send.
pub fn sweep_pending_sends(store: &Store, account: &str) -> Result<PendingSends> {
    let mut out = PendingSends::default();
    let now = unix_now();
    for row in open_rows(store, account)? {
        if row.state != OutboxState::PendingSend {
            continue;
        }
        if LiveSubmission::is_held(store, row.id) {
            debug!(
                "[outbox] row {} is being submitted right now; leaving it",
                row.id
            );
            continue;
        }
        match row.submission_started_at {
            None if row.retry_until().is_some_and(|until| now >= until) => {
                stop_retrying(store, &row, now)?;
            }
            None => out.resubmittable.push(row),
            Some(started) => {
                let err = format!(
                    "submission started at {started} and never returned a verdict; \
                     the message may or may not have been delivered"
                );
                // Only the marker read above: a submission that ended between
                // the read and the check recorded its verdict before it let go
                // of the row, and a clean failure among them is `pending_send`
                // again with the marker cleared, which must stay submittable.
                let changed = store
                    .conn()
                    .execute(
                        "UPDATE outbox SET state = 'failed', last_error = ?2, updated = ?3
                         WHERE id = ?1 AND state = 'pending_send'
                           AND submission_started_at = ?4",
                        rusqlite::params![row.id, err, now, started],
                    )
                    .context("failing a stranded submission")?;
                if changed == 0 {
                    continue;
                }
                warn!(
                    "[outbox] row {} ({}) died inside its SMTP session; parked as failed, \
                     never auto re-sent",
                    row.id, row.message_id
                );
                out.stranded.push(row.id);
            }
        }
    }
    Ok(out)
}

/// Park a row whose day of retries is over ([`sweep_pending_sends`]):
/// `failed`, its marker back from the pass that never reached the server,
/// its reason kept, and [`Envelope::retry_stopped`] set. A submission that
/// took the row since it was read keeps it.
fn stop_retrying(store: &Store, row: &OutboxRow, now: i64) -> Result<()> {
    let Some(mut envelope) = row.envelope.clone() else {
        return Ok(());
    };
    envelope.retry_stopped = Some(now);
    let changed = store
        .conn()
        .execute(
            "UPDATE outbox SET state = 'failed', submission_started_at = ?2, envelope = ?3,
             updated = ?4
             WHERE id = ?1 AND state = 'pending_send' AND submission_started_at IS NULL",
            rusqlite::params![row.id, envelope.unsent_at, envelope.encode(), now],
        )
        .context("parking a send whose day of retries is over")?;
    if changed == 1 {
        warn!(
            "[outbox] row {} ({}) did not reach the server within a day of being queued; \
             parked unsent, and only `mp outbox retry` sends it",
            row.id, row.message_id
        );
    }
    Ok(())
}

/// What the user reads about a row [`withdraw`] took back.
pub const WITHDRAWN: &str = "not sent, because its draft was edited while it waited in the \
     outbox; the draft is in Drafts without its approval, and approving and sending it again \
     sends the new text";

/// What the user reads about a row parked by [`park_left_drafts`].
pub const LEFT_DRAFTS: &str = "not sent from this machine, because its draft was sent or deleted \
     on another machine while it waited in the outbox; check the Sent folder, then retry the row \
     to send it anyway or discard it";

/// What the user reads about a row whose edited draft stayed in Drafts
/// ([`note_draft_kept`]).
pub const DRAFT_KEPT: &str = "the version from before the last edit of its draft was sent; the \
     edited draft is in Drafts without its approval";

/// Withdraw `row`, whose draft the user edited while it waited: `failed` with
/// no marker, so it neither goes out nor blocks a send of the edited draft,
/// and listed with [`WITHDRAWN`] until the draft is sent again ([`enqueue`])
/// or the user discards it. Refused, `false`, when a submission took the row
/// since it was read.
pub fn withdraw(store: &Store, row: &OutboxRow, now: i64) -> Result<bool> {
    let Some(mut envelope) = row.envelope.clone() else {
        return Ok(false);
    };
    envelope.withdrawn = Some(now);
    park_unsent(store, row, envelope, WITHDRAWN, now)
}

/// Park `row`, whose draft left the server's Drafts folder on another machine
/// while it waited here: that machine may have sent it, so only a [`retry`]
/// the user is warned about sends it ([`OutboxRow::may_be_delivered`]).
/// Refused, `false`, when a submission took the row since it was read. Called
/// with the row's send slot held.
pub fn park_left_drafts(store: &Store, row: &OutboxRow, now: i64) -> Result<bool> {
    let Some(mut envelope) = row.envelope.clone() else {
        return Ok(false);
    };
    envelope.left_drafts = Some(now);
    park_unsent(store, row, envelope, LEFT_DRAFTS, now)
}

/// Move `row`, which waits and which no submission touched, to `failed` with
/// no marker, `envelope` and `reason`.
fn park_unsent(
    store: &Store,
    row: &OutboxRow,
    mut envelope: Envelope,
    reason: &str,
    now: i64,
) -> Result<bool> {
    envelope.unsent = Vec::new();
    envelope.unsent_at = None;
    let graph_draft = envelope.graph_draft.take();
    let tx = store
        .conn()
        .unchecked_transaction()
        .context("opening the transaction that parks an unsent row")?;
    let changed = tx
        .execute(
            "UPDATE outbox SET state = 'failed', last_error = ?2, envelope = ?3, updated = ?4
             WHERE id = ?1 AND state = 'pending_send' AND submission_started_at IS NULL",
            rusqlite::params![row.id, reason, envelope.encode(), now],
        )
        .context("parking an unsent row")?
        == 1;
    if changed && graph_draft.is_some() {
        owe_graph_cleanup(&tx, row, graph_draft)?;
    }
    tx.commit().context("committing a parked unsent row")?;
    if changed {
        warn!("[outbox] row {} ({}): {reason}", row.id, row.message_id);
    }
    Ok(changed)
}

/// Record why row `id` keeps waiting although it was due: its state, attempts
/// and clock stay, so the next drain looks at it again.
pub fn note_waiting(store: &Store, id: i64, reason: &str) -> Result<()> {
    store
        .conn()
        .execute(
            "UPDATE outbox SET last_error = ?2 WHERE id = ?1 AND state = 'pending_send'",
            rusqlite::params![id, reason],
        )
        .context("recording why an outbox row waits")?;
    Ok(())
}

/// Record on row `id` that its message went out while a newer text of its
/// draft stayed in Drafts, so every client lists the row with [`DRAFT_KEPT`]
/// until the user discards it.
pub fn note_draft_kept(store: &Store, id: i64) -> Result<()> {
    let Some(mut row) = load(store, id)? else {
        return Ok(());
    };
    let Some(envelope) = row.envelope.as_mut() else {
        return Ok(());
    };
    envelope.draft_kept = Some(unix_now());
    let encoded = envelope.encode();
    // A row still to file its copy gets the note once it is `done`
    // ([`finish_done`]); its clock stays, which its backoff is counted from.
    store
        .conn()
        .execute(
            "UPDATE outbox SET envelope = ?2,
             last_error = CASE WHEN state = 'done' THEN ?3 ELSE last_error END
             WHERE id = ?1",
            rusqlite::params![id, encoded, done_note(&row)],
        )
        .context("recording that an edited draft was kept")?;
    Ok(())
}

/// Re-arm a `failed` row for one more submission.
///
/// The operator's half of the exactly-once rule: automatic recovery cannot know
/// whether an ambiguous submission arrived, a human can find out. The marker is
/// cleared, so the row goes back to being a never-attempted `pending_send` and
/// the next resume submits it exactly once.
pub fn retry(store: &Store, id: i64) -> Result<()> {
    let row = load(store, id)?.with_context(|| format!("no outbox row {id}"))?;
    if let Some(refusal) = retry_refusal(&row) {
        return Err(anyhow::anyhow!("{refusal}"));
    }
    if row.state != OutboxState::Failed {
        return Err(anyhow::anyhow!(
            "outbox row {id} is {}, and only a failed row can be retried",
            row.state
        ));
    }
    // The unreached recipients describe the pass that parked the row, and
    // the next pass records its own; so does the end of its retries.
    let envelope = row.envelope.as_ref().map(|envelope| {
        Envelope {
            unsent: Vec::new(),
            unsent_at: None,
            retry_stopped: None,
            left_drafts: None,
            unclear: envelope.unclear || row.may_be_delivered(),
            ..envelope.clone()
        }
        .encode()
    });
    store
        .conn()
        .execute(
            "UPDATE outbox SET state = 'pending_send', last_error = NULL,
             submission_started_at = NULL, updated = ?2,
             envelope = COALESCE(?3, envelope) WHERE id = ?1",
            rusqlite::params![id, unix_now(), envelope],
        )
        .context("re-arming a failed outbox row")?;
    info!(
        "[outbox] row {id} ({}) re-armed for one more send",
        row.message_id
    );
    Ok(())
}

/// How many rows are not `done`, split into "still working" and "parked".
///
/// This is what the TUI badge renders, so it reads the rows `mp outbox list`
/// would and no `done` row without a note, the boring majority.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutboxCounts {
    pub open: usize,
    pub failed: usize,
    /// Rows whose message went out, but not to every recipient it was
    /// addressed to (#0063, [`OutboxRow::is_partial`]). Parked in the sense
    /// that only a human can close them, by reading the row and discarding it.
    pub partial: usize,
    /// Rows the user discarded that still file their copy in the server's
    /// Sent folder ([`OutboxRow::is_filing`]): work for the drain, which
    /// no outbox view lists, so [`OutboxCounts::total`] leaves them out.
    pub filing: usize,
}

impl OutboxCounts {
    pub fn total(self) -> usize {
        self.open + self.failed + self.partial
    }
}

pub fn counts(store: &Store, account: &str) -> Result<OutboxCounts> {
    let mut counts = OutboxCounts::default();
    let rows = rows_in_states(
        store.conn(),
        account,
        "(state <> 'done' OR last_error IS NOT NULL)",
    )?;
    for row in rows {
        match row.state {
            // Nothing to file and nothing to show ([`OutboxRow::is_record`]).
            _ if row.is_record() => {}
            _ if row.is_filing() => counts.filing += 1,
            OutboxState::Failed => counts.failed += 1,
            OutboxState::Done if row.is_partial() => counts.partial += 1,
            // A discarded row given up on, or a sent one whose edited draft
            // stayed in Drafts, is the user's to read and drop: counted here,
            // since a client that starts reads the outbox for this count.
            OutboxState::Done => counts.failed += 1,
            OutboxState::PendingSend | OutboxState::SentPendingAppend => counts.open += 1,
        }
    }
    Ok(counts)
}

/// The counts for an account whose store may not exist yet: zero when it
/// does not, an error when it exists and cannot be read (in the daemon, a
/// read pool that stayed busy past its wait among the reasons), so the
/// caller keeps the counts it holds rather than publishing zeros.
pub fn counts_for_account(account: &str) -> Result<OutboxCounts> {
    let path = crate::config::store_path(account);
    if !path.exists() {
        return Ok(OutboxCounts::default());
    }
    let store = crate::store::pool::read_store(&path)?;
    counts(&store, account)
}

/// Map one selected row. A state or hash the schema should have made
/// impossible is reported as a column-type error rather than silently skipped,
/// so a corrupted store fails the read and gets rebuilt instead of quietly
/// losing a pending send.
fn row_from_sql(row: &rusqlite::Row<'_>) -> rusqlite::Result<OutboxRow> {
    let raw_blob: String = row.get(4)?;
    let state: String = row.get(5)?;
    let bad = |idx: usize, name: &str| {
        rusqlite::Error::InvalidColumnType(idx, name.to_string(), rusqlite::types::Type::Text)
    };
    Ok(OutboxRow {
        id: row.get(0)?,
        account: row.get(1)?,
        target_mailbox: row.get(2)?,
        message_id: row.get(3)?,
        raw_blob: BlobHash::parse(&raw_blob).map_err(|_| bad(4, "raw_blob"))?,
        state: OutboxState::parse(&state).ok_or_else(|| bad(5, "state"))?,
        attempts: row.get(6)?,
        last_error: row.get(7)?,
        appended_uid: row.get(8)?,
        created: row.get(9).unwrap_or(0),
        updated: row.get(10).unwrap_or(0),
        submission_started_at: row.get(11).unwrap_or(None),
        envelope: row
            .get::<_, Option<String>>(12)
            .unwrap_or(None)
            .map(|text| Envelope::decode(&text)),
    })
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// The retry driver
// ---------------------------------------------------------------------------

/// What one [`drain`] pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrainResult {
    /// Rows that reached `done`.
    pub completed: usize,
    /// Rows whose APPEND was skipped because the message was already in Sent.
    pub deduped: usize,
    /// Rows that are still open after this pass (backoff, or another failure).
    pub still_open: usize,
    /// Rows left in `pending_send` because they were never submitted and this
    /// pass does not submit (see [`drain`]).
    pub awaiting_submission: usize,
}

/// How many passes one guarded drain makes at most.
///
/// The lock holder does the work its refused peers could not (see
/// [`drain_guarded`]), and a pass that completed nothing has nothing left to
/// pick up, so the loop normally stops after two. The ceiling is only there so
/// that an account being sent from continuously cannot hold the lock forever;
/// what it leaves behind waits for the next tick, which is where it would have
/// waited anyway.
///
/// Every sweep takes a fresh timestamp, and that is load-bearing rather than
/// tidy. The row a re-sweep exists to pick up was committed *after* the caller
/// captured its `now`, so it is only eligible against a clock read after it
/// was stamped; reusing the captured value puts it in a backoff it was never
/// in and the loop breaks on a sweep that completed nothing.
const MAX_SWEEPS: usize = 4;

/// [`drain`] under the per-account engine lock: the entry point the live path
/// uses.
///
/// `Ok(None)` means another drain for this account is already running, here or
/// in another process, and this call did nothing. That is a success: the
/// holder files the Sent copies, including the one this caller was about to
/// duplicate (#0116).
pub async fn drain_guarded<M: SentMailbox>(
    store: &Store,
    blobs: &BlobStore,
    account: &str,
    mailbox: &mut M,
    now: i64,
) -> Result<Option<DrainResult>> {
    let lock_path = crate::config::account_dir(account).join("store.lock");
    drain_guarded_at(&lock_path, store, blobs, account, mailbox, now).await
}

/// The mechanism, split out so a test can point it at a tempdir, exactly as
/// [`crate::engine_lock::EngineLock::take_turn_at`] is.
pub async fn drain_guarded_at<M: SentMailbox>(
    lock_path: &std::path::Path,
    store: &Store,
    blobs: &BlobStore,
    account: &str,
    mailbox: &mut M,
    now: i64,
) -> Result<Option<DrainResult>> {
    let Some(_lock) = crate::engine_lock::EngineLock::take_turn_at(lock_path, account)? else {
        info!("[outbox] another engine is draining {account}; leaving the APPENDs to it");
        return Ok(None);
    };

    // Sweep again while the last pass got somewhere: a peer that was refused
    // the lock left its row for whoever holds it, and a row enqueued while
    // this drain was inside a slow APPEND is not in the pass that started
    // before it existed.
    let mut total = DrainResult::default();
    for _ in 0..MAX_SWEEPS {
        // A fresh clock per sweep, see [`MAX_SWEEPS`]: `now` was captured
        // before the lock was taken, and the rows this loop is here for were
        // stamped after that. `max` keeps an injected `now` authoritative, so
        // a test that hands this a future timestamp still gets it.
        let pass = drain(store, blobs, account, mailbox, now.max(unix_now())).await?;
        total.completed += pass.completed;
        total.deduped += pass.deduped;
        total.still_open = pass.still_open;
        total.awaiting_submission = pass.awaiting_submission;
        if pass.completed == 0 {
            break;
        }
    }
    Ok(Some(total))
}

/// Drive every `sent_pending_append` row for `account` towards `done`.
///
/// Half of the resume path: it runs on startup and on the normal sync tick, and
/// it drives the APPEND only. Rows in `pending_send` are counted and left
/// alone, because re-submitting them needs the SMTP transport and the account's
/// credentials, which the caller owns: [`crate::send::resume_outbox`] runs
/// [`sweep_pending_sends`] and the resubmission around this pass.
///
/// This is the state machine and it takes no lock, so it is the shape a test
/// drives. Two of these running at once for one account APPEND the same rows
/// twice; the live path therefore goes through [`drain_guarded`] instead.
///
/// Retries are safe by construction: a row whose counter says an APPEND has
/// already been started for it runs the Message-ID dedup search first and skips
/// the APPEND on a hit, so an earlier attempt that was ambiguous, or that died
/// with its process, cannot produce a second copy.
pub async fn drain<M: SentMailbox>(
    store: &Store,
    blobs: &BlobStore,
    account: &str,
    mailbox: &mut M,
    now: i64,
) -> Result<DrainResult> {
    let mut span = TimingSpan::with_context("outbox_drain", account.to_string());
    let mut result = DrainResult::default();

    for row in open_rows(store, account)? {
        if row.state == OutboxState::PendingSend {
            result.awaiting_submission += 1;
            continue;
        }
        if row.is_record() {
            // Kept for a store rebuild to file again, never filed itself.
            continue;
        }
        if row.updated + backoff_secs(row.attempts) > now {
            result.still_open += 1;
            continue;
        }
        let Some(target) = row.target_mailbox.clone() else {
            // A row with no target should have gone straight to `done` on the
            // 250; heal it rather than retry forever.
            finish_done(store, blobs, &row, None, now)?;
            result.completed += 1;
            continue;
        };

        // Read the counter before the attempt is committed: an increment is
        // what marks the attempt as started, so the question "has this row been
        // appended before?" has to be asked of the row as it was.
        let attempted_before = row.attempts > 0;
        if !begin_append_attempt(store, row.id, now)? {
            // The row left `sent_pending_append` between the SELECT and here.
            // Nothing to do and nothing to report: whoever moved it owns it.
            continue;
        }

        let outcome = append_once(blobs, mailbox, &row, &target, attempted_before).await;
        let deduped = matches!(outcome, AppendOutcome::AlreadyPresent { .. });
        match record_append(store, blobs, row.id, &outcome)? {
            OutboxState::Done => {
                result.completed += 1;
                if deduped {
                    result.deduped += 1;
                }
            }
            _ => result.still_open += 1,
        }
    }

    span.mark("drained");
    Ok(result)
}

/// Commit "an APPEND for this row is about to go out" before it goes out.
///
/// The APPEND's half of `submission_started_at`. A process killed inside its
/// APPEND leaves the row exactly as this statement left it, so the next drain
/// reads `attempts > 0`, runs the dedup search and cannot file a second copy of
/// a message the server may already hold. `updated` moves with it, so the
/// row's own backoff is what holds the reclaim off until the dead attempt can
/// no longer be in flight.
///
/// `false` when the row is no longer waiting for an APPEND, which is the
/// caller's signal to leave it alone.
fn begin_append_attempt(store: &Store, id: i64, now: i64) -> Result<bool> {
    let changed = store
        .conn()
        .execute(
            "UPDATE outbox SET attempts = attempts + 1, updated = ?2
             WHERE id = ?1 AND state = 'sent_pending_append'",
            rusqlite::params![id, now],
        )
        .context("opening an APPEND attempt on the outbox row")?;
    Ok(changed == 1)
}

/// One APPEND attempt for one row, dedup search included.
///
/// `attempted_before` is the row's attempt counter as it stood before this
/// attempt was committed. It keeps the search off the common path: a row nobody
/// has ever appended cannot already be in Sent under this Message-ID, because
/// the ID is minted per build and the outbox admits one row per draft.
async fn append_once<M: SentMailbox>(
    blobs: &BlobStore,
    mailbox: &mut M,
    row: &OutboxRow,
    target: &str,
    attempted_before: bool,
) -> AppendOutcome {
    if attempted_before {
        // The earlier attempt may have been ambiguous (the copy landed but the
        // acknowledgement did not come back, or the process died holding it),
        // so look before appending.
        match mailbox.search_message_id(target, &row.message_id).await {
            Ok(uids) if !uids.is_empty() => {
                info!(
                    "[outbox] row {} is already in {target}; skipping the APPEND",
                    row.id
                );
                return AppendOutcome::AlreadyPresent {
                    uid: uids.first().map(|u| *u as i64),
                };
            }
            Ok(_) => {}
            Err(e) => {
                // Could not tell. Appending now might duplicate, so do not.
                let error = format!("Sent dedup search failed: {e:#}");
                return if is_sent_refusal(&e) {
                    AppendOutcome::Refused(error)
                } else {
                    AppendOutcome::Failed(error)
                };
            }
        }
    }

    let raw = match blobs.read(&row.raw_blob) {
        Ok(raw) => raw,
        Err(e) => return AppendOutcome::Failed(format!("raw blob unreadable: {e:#}")),
    };
    match mailbox.append(target, &raw).await {
        Ok(uid) => AppendOutcome::Appended {
            uid: uid.map(|u| u as i64),
        },
        Err(e) if is_sent_refusal(&e) => AppendOutcome::Refused(format!("APPEND failed: {e:#}")),
        Err(e) => AppendOutcome::Failed(format!("APPEND failed: {e:#}")),
    }
}

/// Ingest an acknowledged sent message into the local store.
///
/// Without this the message is on the server but invisible locally until the
/// next Sent sync. The UID is the `APPENDUID` when the server gave one, and
/// otherwise a synthetic id derived from the Message-ID (the same trick the
/// Graph path uses, [`crate::ingest::graph_uid`]), which the next real sync
/// rebinds to the server UID through the `message_id` index.
///
/// Answers the contacts observation of the row when this inserted it,
/// numbered once it is committed, as a sync's insert is (PERSO-234), and
/// `None` when the row was already there: a sync that got to the server's
/// copy first inserted it, and counted it.
pub fn ingest_sent_copy(
    store: &Store,
    blobs: &BlobStore,
    account: &str,
    mailbox_role: &str,
    raw: &[u8],
    message_id: &str,
    uid: Option<i64>,
) -> Result<Option<crate::sync::FreshObservation>> {
    let Some(mut email) = crate::parse::parse_rfc822_to_fetched_email(raw) else {
        warn!("[outbox] the sent copy of {message_id} did not parse; not ingesting it");
        return Ok(None);
    };
    email.flags = email.flags.with_seen(true);
    // Begun before the commit: the copy inserts a listed row, and a window
    // read between the commit and its patch must know a patch is coming.
    let pending = crate::sync::listeners::begin(store.path());
    let outcome = crate::ingest::ingest_message(
        store,
        blobs,
        &crate::ingest::IngestInput {
            account,
            mailbox: mailbox_role,
            uid: uid.unwrap_or_else(|| crate::ingest::graph_uid(message_id)),
            email: &email,
            raw: Some(raw),
        },
    )?;
    record_listed(pending, mailbox_role, &outcome);
    Ok(outcome.inserted.then(|| {
        crate::sync::FreshObservation::of(&crate::types::MailboxRole::from(mailbox_role), &email)
    }))
}

/// Record the listed changes the committed ingest of a Sent copy into
/// `mailbox` made on `pending`, begun before it, for the daemon's
/// `list.patch`, as a sync pass records its own ingests (D3i).
fn record_listed(
    pending: crate::sync::listeners::Pending,
    mailbox: &str,
    outcome: &crate::ingest::IngestOutcome,
) {
    pending.record(crate::sync::ListedChanges {
        rows: outcome.listed(mailbox),
        resets: Vec::new(),
        marked: Vec::new(),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An invitation update `alice` sent as `message_id`, as raw bytes.
    fn invitation_raw(message_id: &str) -> Vec<u8> {
        format!(
            "From: alice@example.com\r\nTo: bob@example.com\r\nSubject: Review\r\n\
             Message-ID: {message_id}\r\nMIME-Version: 1.0\r\n\
             Content-Type: text/calendar; method=REQUEST; charset=UTF-8\r\n\r\n\
             BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nMETHOD:REQUEST\r\n\
             BEGIN:VEVENT\r\nUID:race@example.com\r\nSEQUENCE:1\r\n\
             DTSTAMP:20240101T120000Z\r\nDTSTART:20240110T090000Z\r\n\
             ORGANIZER:mailto:alice@example.com\r\nATTENDEE:mailto:bob@example.com\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        )
        .into_bytes()
    }

    /// A row of `raw` the server took whole, waiting for its APPEND, in a
    /// fresh store: the store, its blobs, the row id and its blob hash.
    fn appending(dir: &std::path::Path, raw: &[u8]) -> (Store, BlobStore, i64, BlobHash) {
        let store = Store::open(dir.join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.join("blobs"));
        let message_id = crate::send::message_id_of(raw);
        let envelope = Envelope {
            from: "alice@example.com".into(),
            recipients: vec![("bob@example.com".into(), crate::send::RecipientRole::To)],
            ..Default::default()
        };
        let id = enqueue(
            &store,
            &blobs,
            "alice",
            Some("Sent"),
            &message_id,
            raw,
            &envelope,
        )
        .unwrap();
        record_submission(&store, &blobs, id, &SubmitOutcome::Accepted).unwrap();
        let hash = load(&store, id).unwrap().unwrap().raw_blob;
        (store, blobs, id, hash)
    }

    /// The local Sent copies of `message_id`.
    fn sent_copies(store: &Store, message_id: &str) -> i64 {
        store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE mailbox = 'sent' AND message_id = ?1",
                [message_id],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// A drain files the copy of a row between the discard's read of it and
    /// its write: the discard of an invitation leaves the row done rather
    /// than waiting for a second APPEND, and the blob keeps the one reference
    /// the local copy holds.
    #[test]
    fn a_discard_racing_the_drain_of_an_invitation_never_re_arms_a_filed_row() {
        let dir = tempfile::tempdir().unwrap();
        let raw = invitation_raw("<race-1@example.com>");
        let (store, blobs, id, hash) = appending(dir.path(), &raw);

        let read = load(&store, id).unwrap().unwrap();
        assert!(begin_append_attempt(&store, id, unix_now()).unwrap());
        record_append(
            &store,
            &blobs,
            id,
            &AppendOutcome::Appended { uid: Some(100) },
        )
        .unwrap();
        assert!(discard_loaded(&store, &blobs, read, false).unwrap());

        let row = load(&store, id).unwrap().unwrap();
        assert_eq!(row.state, OutboxState::Done, "the drain's verdict stands");
        assert!(!row.is_filing());
        assert_eq!(counts(&store, "alice").unwrap().filing, 0);
        assert_eq!(sent_copies(&store, "<race-1@example.com>"), 1);
        assert_eq!(
            crate::store::blobs::refcount(store.conn(), &hash).unwrap(),
            1
        );
        assert!(blobs.contains(&hash));
    }

    /// PERSO-308: the listing says a discard keeps the version of a sent
    /// invitation, as the discard itself then does, and not of a plain mail,
    /// of a version nobody can hold, or of a row discarded already.
    #[test]
    fn a_discard_keeps_the_version_of_an_invitation_someone_may_hold() {
        let dir = tempfile::tempdir().unwrap();
        let raw = invitation_raw("<keeps-1@example.com>");
        let (store, blobs, id, _) = appending(dir.path(), &raw);
        let sent = load(&store, id).unwrap().unwrap();
        assert!(discard_keeps_version(&blobs, &sent).unwrap());

        let never_submitted = OutboxRow {
            state: OutboxState::PendingSend,
            submission_started_at: None,
            ..sent.clone()
        };
        assert!(!discard_keeps_version(&blobs, &never_submitted).unwrap());
        let mut discarded = sent.clone();
        discarded.state = OutboxState::Failed;
        discarded.envelope.as_mut().unwrap().discarded = Some(1);
        assert!(!discard_keeps_version(&blobs, &discarded).unwrap());

        assert!(discard_loaded(&store, &blobs, sent, false).unwrap());
        assert!(load(&store, id).unwrap().unwrap().is_filing());

        let other = tempfile::tempdir().unwrap();
        let plain = b"From: alice@example.com\r\nTo: bob@example.com\r\n\
                      Message-ID: <keeps-2@example.com>\r\nSubject: hi\r\n\r\nbody\r\n";
        let (store, blobs, id, _) = appending(other.path(), plain);
        let row = load(&store, id).unwrap().unwrap();
        assert!(!discard_keeps_version(&blobs, &row).unwrap());
    }

    /// PERSO-330: an invitation change the drains parked once its day of
    /// retries was over never reached the server, so a discard keeps no
    /// version of it, which nobody holds; one parked with no verdict for its
    /// recipient may have reached them, and its version is kept.
    #[test]
    fn a_discard_keeps_no_version_of_an_invitation_that_never_reached_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let parked_after_a_day = |message_id: &str, verdicts: RecipientVerdicts| {
            let envelope = Envelope {
                from: "alice@example.com".into(),
                recipients: vec![("bob@example.com".into(), crate::send::RecipientRole::To)],
                ..Default::default()
            };
            let raw = invitation_raw(message_id);
            let id = enqueue(
                &store,
                &blobs,
                "alice",
                Some("Sent"),
                message_id,
                &raw,
                &envelope,
            )
            .unwrap();
            store
                .conn()
                .execute(
                    "UPDATE outbox SET created = created - ?2 WHERE id = ?1",
                    rusqlite::params![id, UNREACHED_RETRY_SECS + 60],
                )
                .unwrap();
            mark_submission_started(&store, id).unwrap();
            let outcome = SubmitOutcome::PerRecipient(verdicts);
            assert_eq!(
                record_submission(&store, &blobs, id, &outcome).unwrap(),
                OutboxState::Failed
            );
            load(&store, id).unwrap().unwrap()
        };

        let stopped = parked_after_a_day(
            "<stopped-1@example.com>",
            RecipientVerdicts {
                unsent: vec![("bob@example.com".into(), "could not connect".into())],
                ..Default::default()
            },
        );
        assert!(stopped.retry_stopped());
        assert!(!discard_keeps_version(&blobs, &stopped).unwrap());
        assert!(!discard_loaded(&store, &blobs, stopped, false).unwrap());
        assert_eq!(sent_copies(&store, "<stopped-1@example.com>"), 0);

        let silent = parked_after_a_day(
            "<silent-1@example.com>",
            RecipientVerdicts {
                ambiguous: vec![("bob@example.com".into(), "connection reset".into())],
                ..Default::default()
            },
        );
        assert!(discard_keeps_version(&blobs, &silent).unwrap());
    }

    /// The same race on a plain mail: the discard deletes the row the drain
    /// finished and releases nothing more, so the local copy keeps its bytes.
    #[test]
    fn a_discard_racing_the_drain_of_a_plain_mail_releases_its_bytes_once() {
        let dir = tempfile::tempdir().unwrap();
        let raw = b"From: alice@example.com\r\nTo: bob@example.com\r\n\
                    Message-ID: <race-2@example.com>\r\nSubject: hi\r\n\r\nbody\r\n";
        let (store, blobs, id, hash) = appending(dir.path(), raw);

        let read = load(&store, id).unwrap().unwrap();
        assert!(begin_append_attempt(&store, id, unix_now()).unwrap());
        record_append(
            &store,
            &blobs,
            id,
            &AppendOutcome::Appended { uid: Some(100) },
        )
        .unwrap();
        assert!(!discard_loaded(&store, &blobs, read, false).unwrap());

        assert!(load(&store, id).unwrap().is_none());
        assert_eq!(sent_copies(&store, "<race-2@example.com>"), 1);
        assert_eq!(
            crate::store::blobs::refcount(store.conn(), &hash).unwrap(),
            1
        );
        assert!(blobs.contains(&hash));
    }

    /// A row as the discard read it, then moved by a drain before the
    /// discard writes it back: the discard keeps the attempt the drain
    /// committed on a row already waiting for its APPEND, which arms the
    /// dedup search, and starts any other row at none (PERSO-304).
    #[test]
    fn keeping_a_discarded_row_never_writes_back_a_stale_attempt_count() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let envelope = Envelope {
            from: "alice@example.com".into(),
            recipients: vec![("bob@example.com".into(), crate::send::RecipientRole::To)],
            ..Default::default()
        };
        let row_in = |message_id: &str, state: &str, attempts: i64| {
            let id = enqueue(
                &store,
                &blobs,
                "alice",
                Some("Sent"),
                message_id,
                format!("Message-ID: {message_id}\r\n\r\nx").as_bytes(),
                &envelope,
            )
            .unwrap();
            store
                .conn()
                .execute(
                    "UPDATE outbox SET state = ?2, attempts = ?3 WHERE id = ?1",
                    rusqlite::params![id, state, attempts],
                )
                .unwrap();
            id
        };

        let appending = row_in("<a@x>", "sent_pending_append", 1);
        let read = load(&store, appending).unwrap().unwrap();
        assert!(begin_append_attempt(&store, appending, unix_now()).unwrap());
        keep_for_filing(&store, &read).unwrap();
        let kept = load(&store, appending).unwrap().unwrap();
        assert_eq!(kept.attempts, 2, "the drain's attempt stands");
        assert!(kept.is_filing());

        let parked = row_in("<b@x>", "failed", 3);
        let read = load(&store, parked).unwrap().unwrap();
        keep_for_filing(&store, &read).unwrap();
        let kept = load(&store, parked).unwrap().unwrap();
        assert_eq!(kept.attempts, 0, "no APPEND was started for it");
        assert_eq!(kept.state, OutboxState::SentPendingAppend);
    }

    #[test]
    fn states_round_trip_through_their_sql_spelling() {
        for state in [
            OutboxState::PendingSend,
            OutboxState::SentPendingAppend,
            OutboxState::Done,
            OutboxState::Failed,
        ] {
            assert_eq!(OutboxState::parse(state.as_str()), Some(state));
        }
        assert_eq!(OutboxState::parse("almost_sent"), None);
    }

    #[test]
    fn only_the_two_working_states_are_open() {
        assert!(OutboxState::PendingSend.is_open());
        assert!(OutboxState::SentPendingAppend.is_open());
        assert!(!OutboxState::Done.is_open());
        assert!(!OutboxState::Failed.is_open());
    }

    #[test]
    fn backoff_doubles_and_then_flattens() {
        assert_eq!(backoff_secs(0), 0);
        assert_eq!(backoff_secs(1), BACKOFF_BASE_SECS);
        assert_eq!(backoff_secs(2), BACKOFF_BASE_SECS * 2);
        assert_eq!(backoff_secs(3), BACKOFF_BASE_SECS * 4);
        assert_eq!(backoff_secs(99), BACKOFF_MAX_SECS);
        // Never longer than the ceiling, whatever the counter says.
        assert!(backoff_secs(i64::MAX) <= BACKOFF_MAX_SECS);
    }
}
