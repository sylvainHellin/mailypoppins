//! The results of the `send.*` family (P4-U12).
//!
//! Wire shapes, so they live in the crate a client links rather than in the
//! daemon crate a client must never link, beside [`crate::draft`]. Every one of
//! them is `Serialize + Deserialize`, which is what lets the CLI render from the
//! typed value the daemon sent instead of from a JSON object that happens to
//! look like it.
//!
//! **Nothing here carries a path.** A Sent copy lives on a server and a queued
//! message lives in a blob the client has no business opening, so a send reports
//! who has the message, where the copy went and what the row is now, and never
//! where any of it is on disk. The one file name `mp draft send-approved` prints comes
//! from `draft.list`, which is the family whose subject *is* the drafts
//! directory.

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// A send
// ---------------------------------------------------------------------------

/// One recipient's own verdict.
///
/// SMTP is one conversation per recipient here, so a submission can end with
/// some recipients holding the message and others not (`SND-08`); this is that
/// split, per address, in the order the message was built with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct RecipientOutcome {
    /// The address as the submission attempted it.
    pub address: String,
    /// `To`, `Cc` or `Bcc`, which is what the line prints in brackets.
    pub role: String,
    /// Whether that address's own conversation ended in a 250.
    pub delivered: bool,
    /// The reason it did not, absent when it did.
    pub error: Option<String>,
    /// Whether the transport never reached the server for it (the lookup,
    /// the connect or the TLS handshake failed), so nothing was sent and it
    /// cannot hold the message (PERSO-330). A client words a parked
    /// recipient by it rather than as one with no verdict. Absent from an
    /// older daemon, which reads as `false`: worded as before. Sent only when
    /// `true`, so every other recipient's shape is the one it was.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nothing_sent: bool,
}

/// Where the local copy of a sent message ended up.
///
/// Not a path and not a UID: the copy is a message in a server mailbox, and the
/// only thing a client renders about it is whether it is there yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SentCopy {
    /// The account files no local copy: the server does it (Gmail, Graph,
    /// Proton) or the user said `save_to_sent = "never"`.
    NotRequested,
    /// SMTP is done and the APPEND is still outstanding.
    Pending,
    /// The copy is in the Sent mailbox (`SND-09`).
    Filed,
}

/// What one send did, end to end: `send.draft`, `send.invite`, and one element
/// of a `send.approved` batch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SendOutcome {
    /// The account the message went out from.
    pub account: String,
    /// The draft it was built from, absent for an invitation.
    pub selector: Option<String>,
    /// The `Message-ID` the build minted, which is what an operator matches an
    /// outbox row by; `""` only for a draft of a `send.approved` batch that
    /// failed before a message was built.
    pub message_id: String,
    /// The one honest line about where the message actually is, which the CLI
    /// prints in brackets (`SendReport::status_line`).
    pub status_line: String,
    /// Every recipient, in build order.
    pub recipients: Vec<RecipientOutcome>,
    /// Where the local copy went.
    pub sent_copy: SentCopy,
    /// The bookkeeping error a submission that *did* go out nevertheless hit
    /// while retiring the draft file. Never a failed send: the message is on the
    /// server either way.
    pub settle_error: Option<String>,
    /// Until when the outbox sends it again on its own, as a unix timestamp,
    /// [`UNREACHED_RETRY_HOURS`] after it was queued: the transport never
    /// reached the server for any recipient still owed it (the lookup, the
    /// connect or the TLS handshake failed), so nothing was sent to them,
    /// and the drains retry it under the backoff (PERSO-330). A client
    /// words such a send as not sent yet rather than failed. Absent for
    /// every other send, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub retry_until: Option<i64>,
}

/// What one `send.approved` batch did, in the order it walked the drafts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ApprovedOutcome {
    /// The account whose approved drafts were sent.
    pub account: String,
    /// One outcome per draft attempted, in listing order.
    pub results: Vec<SendOutcome>,
    /// How many of them reached at least one recipient.
    pub sent: usize,
    /// How many reached none.
    pub failed: usize,
}

// ---------------------------------------------------------------------------
// The outbox
// ---------------------------------------------------------------------------

/// How long the outbox sends a message that never reached the server again
/// on its own, counted from when it was queued (PERSO-330): a drain after
/// that parks the row as `failed` instead, so nothing leaves more than this
/// long after it was written. Here so the daemon's rule and the clients'
/// words for it are one number; ts-rs exports no constants, so the desktop
/// spells it and a test pins it to this line.
pub const UNREACHED_RETRY_HOURS: i64 = 24;

/// One row of `send.outbox_list`, with every field the listing renders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct OutboxRow {
    /// The row id, which is what `mp outbox retry|discard` names.
    pub id: i64,
    /// The row's own state, spelled as the store holds it.
    pub state: String,
    /// Whether it is a `done` row that kept a note, which is a message some
    /// recipient never got (`SND-08`) rather than a finished one.
    pub partial: bool,
    /// Whether the transport was provably never entered for it, which is what
    /// the "the next sync sends it" note is about. A row the drains retry
    /// because its last pass never reached the server says so with
    /// `retry_at`, which a client reads first.
    pub never_submitted: bool,
    /// The `Message-ID` the row carries.
    pub message_id: String,
    /// The Sent mailbox the copy is owed to, absent when no copy is filed.
    pub target_mailbox: Option<String>,
    /// When the row last moved, as a unix timestamp; the client renders it in
    /// local time.
    pub updated: i64,
    /// The last error, or the partial-delivery note for a `partial` row.
    pub last_error: Option<String>,
    /// The recipients the server refused for good, with the reason it gave.
    pub rejected: Vec<(String, String)>,
    /// The recipients that have neither taken the message nor been refused it.
    pub outstanding: Vec<String>,
    /// Whether `send.outbox_retry` of this `failed` row may deliver the
    /// message a second time: a recipient a retry re-sends to got no verdict
    /// (a deadline, a connection lost mid-conversation, a crashed send), so
    /// the server may hold it, and no search runs before the re-send
    /// (PERSO-330). `false` for a row whose outstanding recipients the
    /// transport never reached, and for every row not `failed`. Absent from
    /// an older daemon, which reads as `true`: a client warns as it did.
    #[serde(default = "absent_may_be_delivered")]
    pub may_be_delivered: bool,
    /// Whether the user discarded the row already (PERSO-308): it is listed
    /// again only because it ended otherwise, its copy given up or the row
    /// parked by a store rebuild, and it is never sent again, so
    /// `send.outbox_retry` refuses it and `send.outbox_discard` removes it.
    /// Absent from an older daemon, which reads as `false`.
    #[serde(default)]
    pub discarded: bool,
    /// Whether `send.outbox_discard` of this row keeps the invitation version
    /// it carries (PERSO-204, PERSO-308): an iMIP `REQUEST` or `CANCEL` some
    /// recipient may hold, whose copy the discard files in the Sent mailbox,
    /// on the server too where the account files its own copies, so the
    /// version stays on the organizer's agenda and the bytes are not
    /// released. Absent from an older daemon, which reads as `false`.
    #[serde(default)]
    pub discard_keeps_version: bool,
    /// When the outbox sends this `pending_send` row again on its own, as a
    /// unix timestamp: its last pass never reached the server (the lookup,
    /// the connect or the TLS handshake failed) for any recipient still
    /// owed it, so nothing was sent to them, and the drains retry it under
    /// the backoff until `retry_until` (PERSO-330). The first drain from
    /// then on sends it. Absent for every other row, and from an older
    /// daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub retry_at: Option<i64>,
    /// When the drains stop retrying it, [`UNREACHED_RETRY_HOURS`] after it
    /// was queued, as a unix timestamp; present with `retry_at`. A drain
    /// after it parks the row as `failed`, with `retry_stopped`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub retry_until: Option<i64>,
    /// Whether this `failed` row was parked because the drains stopped
    /// retrying it [`UNREACHED_RETRY_HOURS`] after it was queued, having
    /// never reached the server (PERSO-330): `send.outbox_retry` sends it. Sent
    /// only when `true`, and absent from an older daemon, which reads as
    /// `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retry_stopped: bool,
    /// What became of this row's draft, as a clause every client shows after
    /// the row it names: it was edited and the message withdrawn unsent
    /// (`withdrawn`); it was edited and the message went out as it was before,
    /// to some of its recipients at least; or it left the server's Drafts
    /// folder on another machine, which may have sent it, so this row waits
    /// for `send.outbox_retry` or `send.outbox_discard`. Absent for every
    /// other row, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub draft_note: Option<String>,
    /// Whether the message was withdrawn unsent because its draft was edited
    /// while it waited: nobody has it, and `send.outbox_retry` refuses it,
    /// since the draft is approved and sent again. The state and `draft_note`
    /// do not say it, as a `failed` row whose earlier text reached some
    /// recipients carries a note too. Sent only when `true`, and absent from
    /// an older daemon, which reads as `false`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withdrawn: bool,
}

/// What an older daemon's row, which carries no `may_be_delivered`, reads as.
fn absent_may_be_delivered() -> bool {
    true
}

/// The three counts under the listing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts", ts(rename = "OutboxListingCounts"))]
pub struct OutboxCounts {
    /// Rows still working: queued, or waiting for their Sent copy.
    pub open: usize,
    /// Rows parked for a human.
    pub failed: usize,
    /// Rows that went out to some recipients and not others.
    pub partial: usize,
}

/// The `result` of `send.outbox_list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct OutboxListing {
    /// The account that was listed.
    pub account: String,
    /// Whether this account has ever had an outbox at all. `false` is a fact
    /// rather than an error: the client prints "nothing has been queued …" and
    /// exits 0 for it.
    pub ever_used: bool,
    /// The unfinished rows, in id order, which the client prints without
    /// re-sorting.
    pub rows: Vec<OutboxRow>,
    /// The counts line under them.
    pub counts: OutboxCounts,
}

// ---------------------------------------------------------------------------
// The undo-send hold
// ---------------------------------------------------------------------------

/// One send waiting out its undo window (`SND-04`, P6-U2).
///
/// The payload of all four `send.hold_*` events and one row of
/// [`HoldListing`], so a client decodes one shape whether it watched the
/// countdown start or joined halfway through it.
///
/// `remaining_secs` is the daemon's own remainder and is `0` on a hold that
/// fired or was cancelled: the client never subtracts, because a countdown
/// computed from a local clock drifts against the daemon that owns the timer
/// and two windows would then disagree about one hold.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HoldStatus {
    /// The operation id `send.draft` or `send.approved` answered with, which
    /// is what `send.cancel_hold` names.
    pub operation_id: String,
    /// The account the message would go out from.
    pub account: String,
    /// The `id:` of the draft that is waiting; the first of them for a batch.
    pub draft_id: String,
    /// Its subject, empty when it has none.
    pub subject: String,
    /// The window it was armed with, which is `email.send_hold_secs`.
    pub hold_secs: u64,
    /// What is left of that window, `0` once it fired or was cancelled.
    pub remaining_secs: u64,
    /// When it fires, RFC3339 in UTC, so a late client renders a deadline.
    pub fires_at: String,
    /// The kind word of the client that asked: `tui`, `cli` or `gui`.
    pub origin: String,
}

/// The `result` of `send.hold_status`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct HoldListing {
    /// Every hold the daemon is carrying, in arm order.
    pub holds: Vec<HoldStatus>,
}

/// The `result` of a settled `send.outbox_retry`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct OutboxRetryOutcome {
    /// The row that was retried.
    pub row_id: i64,
    /// What became of it, `None` when the retry finished it and the row is
    /// gone.
    pub state: Option<String>,
    /// How many rows the drain finished on the way, their Sent copies
    /// filed or found already filed.
    pub completed: usize,
    /// How many of those `completed` found their copy already in the Sent
    /// folder, by the Message-ID search an earlier APPEND whose answer was
    /// lost arms, and filed none: absent from a daemon before PERSO-210.
    #[serde(default)]
    pub deduped: usize,
    /// Whether the row is a `done` row that kept a note, a message some
    /// recipient never got (`SND-08`), rather than one that reached everyone;
    /// absent from a daemon before PERSO-210. `completed` and `deduped` are
    /// the whole drain's, every row of the account it finished, so this is
    /// what speaks for the retried row alone.
    #[serde(default)]
    pub partial: bool,
}
