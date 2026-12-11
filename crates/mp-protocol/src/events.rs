//! Typed event payloads, for the kinds whose payload is a shape rather than a
//! resource reference (P3b-U6).
//!
//! A `state.event` notification carries `{instance_id, revision, kind,
//! payload}`, and most kinds put a resource identifier in that payload. A sync
//! outcome is different: it is the outcome of a command, it names no resource,
//! and both the CLI and the GUI deserialise the whole of it. The struct
//! therefore lives here, beside the framing, rather than in the daemon crate a
//! client must never link.
//!
//! What it deliberately does not carry is a rendered line.
//! [`mp_client::format`] turns a [`SyncCompleted`] into the TUI's status line
//! and into `mp sync`'s lines; a payload that carried either would make every
//! other client re-parse English.

use serde::{Deserialize, Serialize};

/// The `kind` a completed sync tick travels as.
pub const KIND_SYNC_COMPLETED: &str = "sync.completed";

/// The `kind` an account's runtime readiness travels as: `ready` once it
/// serves, `blocked` when it cannot.
pub const KIND_ACCOUNT_STATE_CHANGED: &str = "account.state_changed";

/// The payload of an [`KIND_ACCOUNT_STATE_CHANGED`] event: the account, the
/// runtime state the snapshot's `accounts[].state` also uses, and the reason
/// when it is `blocked`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountStateChanged {
    /// The configured account name.
    pub account: String,
    /// `opening`, `ready` or `blocked`.
    pub state: crate::state::AccountState,
    /// Why the runtime cannot serve, on `blocked` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One message a tick ingested into an inbox, as the new-mail notification
/// ([`MailArrived`]) reads it (#0009, PERSO-186).
///
/// Two fields and no more: the notifier prints a sender and a subject, and a
/// payload that carried a row id or a uid would invite a client to treat an
/// arrival as an address into a list it has not refetched yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Arrival {
    /// The `From:` header as the message carried it.
    pub from: String,
    /// The subject, empty when the message had none.
    pub subject: String,
}

/// How a client should present one tick.
///
/// Decided by the daemon and carried on the wire rather than recomputed on
/// arrival: a client that derived its own could disagree with the daemon after
/// a rule change and show a warning tick as clean, which is the one thing the
/// non-converging detector (#0115) and the rolled-back-mutation report (#0039)
/// exist to prevent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The tick did what it could and nothing needs attention.
    Ok,
    /// The tick ran, and something in it needs attention.
    Warning,
    /// The tick failed.
    Error,
}

/// What one sync tick did, as the `sync.completed` event carries it.
///
/// Every counter is `u64` on the wire even though the engine counts in `usize`:
/// a wire shape may not change width with the machine that produced it.
/// `non_converging` is canonical - sorted and deduplicated by the constructor -
/// so two payloads describing one tick compare equal and a formatter is a
/// straight walk over it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SyncCompleted {
    /// The account this tick belongs to.
    pub account: String,
    /// How a client presents it.
    pub severity: Severity,
    /// Messages ingested as new rows.
    pub saved: u64,
    /// Messages the store already held.
    pub skipped: u64,
    /// Rows whose flags were updated from the server.
    pub flags_updated: u64,
    /// Rows deleted because the server no longer lists their UID.
    pub pruned: u64,
    /// Rows found vanished and not deleted, because the pass came back short
    /// and the diff cannot be trusted yet (#0072).
    pub prunes_deferred: u64,
    /// Rows found through their Message-ID and moved onto the UID the server now
    /// gives their message: a row a local move left on its sentinel, reached in
    /// its destination, or a row a UIDVALIDITY reset renumbered.
    pub uid_rebound: u64,
    /// Mailboxes refetched in full after a UIDVALIDITY mismatch.
    pub uidvalidity_resets: u64,
    /// How many mailboxes stopped at the body-fetch deadline with mail still
    /// to download (#0113). A count and not a list of names, because that is
    /// what `SyncResult` holds today; widening it is its own ticket.
    pub bodies_truncated: u64,
    /// Server names of the mailboxes that downloaded the same UIDs again
    /// (#0115), sorted and deduplicated.
    pub non_converging: Vec<String>,
    /// Queued mutations that failed and were rolled back (#0039).
    pub failed_mutations: u64,
    /// The engine's error, rendered with `{:#}`, or `null` on a tick that ran.
    /// The one free-text field there is, and never a status line.
    pub error: Option<String>,
    /// Every message of the account the sync has given up on for now and
    /// holds no row for, as the store stands after this tick (PERSO-334), by
    /// mailbox and UID: the whole list each time, not this tick's share, so a
    /// client replaces what it holds. A failed tick (`error` set) carries
    /// none and says nothing about it; the list stands as the last tick that
    /// ran left it. Absent from a daemon that predates it, and when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ts", ts(as = "Option<Vec<GivenUpMessage>>", optional))]
    pub given_up: Vec<GivenUpMessage>,
}

/// One message the sync has given up on for now (#0074, PERSO-333): listed by
/// the server, never stored, and asked for again later.
///
/// The mailbox and, on IMAP, the UID are all mp knows of it: no row was ever
/// written, so there is no sender or subject to show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct GivenUpMessage {
    /// The mailbox's store key, the selector segment and the sidebar's slug
    /// (`inbox`, `archive`, a server folder name).
    pub mailbox: String,
    /// The UID the IMAP server lists it under; `null` for a Graph message,
    /// whose store key is a 63-bit hash of its Message-ID that means nothing
    /// to a user and that a JavaScript number cannot hold. A Graph `reason`
    /// names the Message-ID instead.
    #[serde(default)]
    pub uid: Option<u32>,
    /// Why it is not in the store.
    pub kind: GivenUpKind,
    /// The server's own words for a refusal, mp's reason for a message it
    /// could not store.
    pub reason: String,
    /// When mp asks the IMAP server for it again, RFC 3339 with the daemon's
    /// offset. `null` for a Graph message, which only a full sync from the
    /// TUI or the desktop app asks for again: a quick pass on a delta token
    /// walks the changed messages only, and an unchanged message is none.
    #[serde(default)]
    pub retry_at: Option<String>,
}

/// Why a message the sync gave up on is not in the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum GivenUpKind {
    /// The server refused to send it when asked for it alone.
    Refused,
    /// The server sent it and mp could not store it.
    Unwritable,
}

/// New mail in an account's Inbox that the daemon judged worth a system
/// notification, as `mail.arrived` carries it (PERSO-186).
///
/// Published once the account's post-tick judges are done with the tick that
/// brought it in: the blocked senders and the mail hooks, either of which may
/// have moved a message to Junk. What is left is unread, still in the Inbox,
/// not from a blocked sender and not from the account's own address, and was
/// above what the account held before the tick, so a first sync, a backlog
/// drain or a renumbered mailbox announces nothing.
///
/// The presenter is elected as a reminder's is
/// ([`crate::reminder::CalendarReminder::presenter`]): only the client on
/// `presenter_connection` raises the notification, so a desktop app and a TUI
/// open together notify once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MailArrived {
    /// The account whose Inbox the mail arrived in.
    pub account: String,
    /// The messages, in the order the tick ingested them; never empty.
    pub arrivals: Vec<Arrival>,
    /// The kind of the connection that raises the system notification:
    /// [`crate::reminder::PRESENTER_GUI`] when a desktop app is connected,
    /// else [`crate::reminder::PRESENTER_TUI`] when a TUI is, else none.
    pub presenter: Option<String>,
    /// That connection itself, as its `state.bootstrap` named it
    /// (`connection`).
    #[serde(default)]
    pub presenter_connection: Option<u64>,
}

/// The `kind` a mutation-queue drain outside a tick travels as, when it rolled
/// something back (#0133).
pub const KIND_MUTATIONS_ROLLED_BACK: &str = "mutations.rolled_back";

/// What a mutation-queue drain that ran outside a sync tick rolled back, as the
/// `mutations.rolled_back` event carries it (#0133).
///
/// A kind of its own rather than a [`SyncCompleted`] with every sync counter at
/// zero: a `sync.completed` moves the daemon's `last_sync` ledger and a
/// client's sync-health mark, and a drain that ran no sync may not report an
/// account whose sync is failing as one that synced. Published only when
/// `failed` is above zero, because a drain whose ops all landed changed nothing
/// a client holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MutationsRolledBack {
    /// The account whose queue was drained.
    pub account: String,
    /// Queued mutations that failed and were rolled back locally, the number a
    /// tick reports as [`SyncCompleted::failed_mutations`].
    pub failed: u64,
}

/// The `kind` a completed configuration swap travels as.
pub const KIND_CONFIG_CHANGED: &str = "config.changed";

/// The `kind` a rejected configuration candidate travels as.
pub const KIND_CONFIG_INVALID: &str = "config.invalid";

/// What one configuration swap did, as the `config.changed` event carries it
/// and as `config.reload` returns it (P3b-U8).
///
/// The three lists are account names, sorted lexicographically so two daemons
/// reconciling the same edit report it identically. `config_revision` is the
/// counter `config.get` reports, which starts at 0 and moves by one per
/// successful swap: it is not the state revision, which moves on every event
/// from every source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ConfigChanged {
    /// Accounts the swap started a runtime for.
    pub added: Vec<String>,
    /// Accounts whose effective configuration changed.
    pub updated: Vec<String>,
    /// Accounts the swap stopped.
    pub removed: Vec<String>,
    /// The configuration revision the swap moved to.
    pub config_revision: u64,
}

/// The `kind` an armed undo-send hold travels as (`SND-04`, P6-U2).
pub const KIND_SEND_HOLD_STARTED: &str = "send.hold_started";

/// The `kind` one second of a running hold travels as.
pub const KIND_SEND_HOLD_TICK: &str = "send.hold_tick";

/// The `kind` a hold whose window elapsed travels as; the send is on its way.
pub const KIND_SEND_HOLD_FIRED: &str = "send.hold_fired";

/// The `kind` a cancelled hold travels as; the draft is untouched.
pub const KIND_SEND_HOLD_CANCELLED: &str = "send.hold_cancelled";

/// The `kind` a daemon that has accepted a `daemon.stop` travels as (P6-U4).
///
/// A `state.event` like any other, so no client needs a second code path to
/// receive it, and the last thing a bootstrapped connection is told before its
/// socket closes. The payload is `{grace_secs, pending}`: how long the daemon
/// will wait for what is still running, and which operations those are, each
/// the `operation.status` object the bootstrap snapshot already carries.
pub const KIND_DAEMON_SHUTTING_DOWN: &str = "daemon.shutting_down";

/// The `kind` a watched draft that parsed travels as.
pub const KIND_DRAFT_CHANGED: &str = "draft.changed";

/// The `kind` a watched draft that would not parse travels as.
pub const KIND_DRAFT_INVALID: &str = "draft.invalid";

/// The `kind` a watched signature file travels as.
pub const KIND_SIGNATURE_CHANGED: &str = "signature.changed";

/// The `kind` a watched signature file that is gone travels as (the daemon
/// leftovers, 2026-10-22).
pub const KIND_SIGNATURE_REMOVED: &str = "signature.removed";

/// The `kind` a change of the blocked senders travels as (PERSO-261): a
/// `sender.block` that added an entry or a `sender.unblock` that removed one.
/// The payload is [`crate::sender::BlockedSenders`], the whole list after the
/// change.
pub const KIND_SENDER_BLOCKLIST_CHANGED: &str = "sender.blocklist_changed";

/// The `kind` a change of the notes on mail travels as (PERSO-315): every
/// `note.*` call that wrote the notes file. The payload is
/// [`crate::note::NoteListing`], every note after the change, newest first.
pub const KIND_NOTE_CHANGED: &str = "note.changed";

/// The `kind` an account's contact index travels as once it was written (the
/// daemon leftovers, 2026-10-22).
pub const KIND_CONTACT_CHANGED: &str = "contact.changed";

/// The `kind` an account's calendars or events moved travels as (PERSO-200):
/// a sync that changed the cache, an answer to an invitation, a calendar shown
/// or hidden. The payload is [`crate::calendar::CalendarChanged`].
pub const KIND_CALENDAR_CHANGED: &str = "calendar.changed";

/// The `kind` new mail worth a notification travels as (PERSO-186), once per
/// tick that brought some and to every client. The payload is
/// [`MailArrived`].
pub const KIND_MAIL_ARRIVED: &str = "mail.arrived";

/// The `kind` a reminder that fell due travels as (PERSO-255), once per
/// firing and to every client. The payload is
/// [`crate::reminder::CalendarReminder`].
pub const KIND_CALENDAR_REMINDER: &str = "calendar.reminder";

/// The `kind` an account's reminders moved travels as (PERSO-255): a dismiss,
/// a snooze, or a fired reminder cleared because its event no longer reminds.
/// The payload is [`crate::reminder::CalendarRemindersChanged`].
pub const KIND_CALENDAR_REMINDERS_CHANGED: &str = "calendar.reminders_changed";

/// The `kind` the end of a body fetch travels as (PERSO-205), with a payload
/// of `{account, row_id}`: a `message.get` that answered `body_pending` for
/// that row asked the server for its evicted body, and the fetch is over,
/// stored or failed. A client showing the row reads `message.get` again,
/// which now answers at once with the body or with `body_unavailable`.
/// Lifecycle: no snapshot carries a fetch.
pub const KIND_MESSAGE_BODY_FETCHED: &str = "message.body_fetched";

/// The `kind` one progress report of an operation travels as, with a payload
/// carrying its `operation_id`.
pub const KIND_OPERATION_PROGRESS: &str = "operation.progress";

/// The `kind` an operation's terminal transition travels as, with a payload of
/// `{operation_id, state, result?, error?}`.
pub const KIND_OPERATION_FINISHED: &str = "operation.finished";

/// The `kind` a health check that moved travels as (P6-U8).
///
/// The payload is one check, `{name, status, detail}`, the same three keys
/// `diagnostic.health` and `snapshot.diagnostics` carry. Published when the
/// `status` changes, or when the `detail` changes under a `warn` or `fail`
/// (a second ignored key while `config_loaded` already warns), and never for a
/// check that did not move or for a new detail under `ok`: a daemon that
/// republished its whole check set on every evaluation would fill a client's
/// activity log with news that nothing happened.
pub const KIND_DIAGNOSTIC_CHECK_CHANGED: &str = "diagnostic.check_changed";

/// The `kind` a cached query that went stale travels as, with a payload of
/// `{resource, scope}` naming the query a client re-reads.
pub const KIND_INVALIDATE: &str = "state.invalidate";

/// The `kind` a resource that is gone travels as, with a payload of
/// `{resource}`.
pub const KIND_REMOVE: &str = "state.remove";

/// The `kind` the rows one user action changed in one mailbox travel as,
/// with a payload of [`crate::listing::ListPatch`].
pub const KIND_LIST_PATCH: &str = "list.patch";

/// The `kind` the conversations one change altered in one mailbox travel
/// as, with a payload of [`crate::listing::ConversationPatch`].
pub const KIND_CONVERSATION_PATCH: &str = "conversation.patch";

/// The kinds a domain event travels as: a change to the state a
/// `state.bootstrap` snapshot carries.
///
/// A connection queue that overflows drops exactly these and asks for a
/// resync, because the next snapshot brings back what they said. Every other
/// kind is a lifecycle event, which no snapshot carries, so it outlives the
/// overflow and the poison. The daemon pins its own events to this list: a
/// unit test maps one change of every variant it commits, and a debug build
/// checks every event it publishes otherwise, so a new domain kind missing
/// from it fails a test.
pub const DOMAIN_KINDS: [&str; 7] = [
    KIND_INVALIDATE,
    KIND_REMOVE,
    KIND_LIST_PATCH,
    KIND_CONVERSATION_PATCH,
    KIND_ACCOUNT_STATE_CHANGED,
    KIND_DRAFT_CHANGED,
    KIND_DRAFT_INVALID,
];

/// Whether `kind` is one of the [`DOMAIN_KINDS`].
pub fn is_domain_kind(kind: &str) -> bool {
    DOMAIN_KINDS.contains(&kind)
}

/// One thing wrong with a file, positioned when the parser gave a position.
///
/// `line` is 1-based and relative to the file rather than to the block the
/// parser read, and `null` for a refusal by value rather than by syntax:
/// inventing a position would point the user at an innocent line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct Diagnostic {
    /// The offending line, `null` when the refusal has no position.
    pub line: Option<u32>,
    /// One line a status bar can show.
    pub message: String,
}

/// One draft the daemon parsed, as `draft.changed` carries it (P3b-U10).
///
/// `valid` is "the file parsed", so it is `true` on every one of these;
/// `ready` is `draft::validate_draft`, the second axis, because a draft with no
/// subject parses perfectly and is not sendable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct DraftChanged {
    /// The account whose drafts directory holds the file.
    pub account: String,
    /// The `id:` field, or the file stem when there is none.
    pub id: String,
    /// The absolute path, which is what a GUI opens.
    pub path: String,
    /// The `to:` field, `null` for a draft with no recipient yet.
    pub to: Option<String>,
    /// The `subject:` field, empty when there is none.
    pub subject: String,
    /// The word the file spells: `draft`, `approved` or `sent`.
    pub status: String,
    /// Whether the file parsed, which is always `true` here.
    pub valid: bool,
    /// Whether the draft would send.
    pub ready: bool,
    /// Where the draft stands against its server copy (#0143), absent until
    /// the account's runtime has read its mirror state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub server: Option<crate::state::DraftServer>,
    /// The file's content version, the hex SHA-256 of its bytes as the
    /// watcher read them (PERSO-272): a change of `server` alone describes
    /// the draft again with the same version, so a client that shows the
    /// file reads it again only when the version moved. Absent from an older
    /// daemon, whose every `draft.changed` is a write to read again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub version: Option<String>,
}

/// One draft the daemon could not parse, as `draft.invalid` carries it and as
/// the `-32010` payload spells it.
///
/// It names its account, because two accounts may hold a draft with the same
/// id and the event keys the same `draft:<account>/<id>` resource
/// `draft.changed` does: fixing the file replaces the row rather than adding a
/// second one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct DraftInvalid {
    /// The account whose drafts directory holds the file.
    pub account: String,
    /// The file stem, since the `id:` field is inside what would not parse.
    pub id: String,
    /// The absolute path, which is what the user opens to fix it.
    pub path: String,
    /// Why it was refused, never empty.
    pub diagnostics: Vec<Diagnostic>,
}

/// One signature file that was written, as `signature.changed` carries it.
///
/// A lifecycle event: signatures are global rather than per-account, so no
/// snapshot section carries them and this is a "re-read the list" for a client
/// that caches signature bodies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SignatureChanged {
    /// The file stem, which is the key `signatures::read` takes.
    pub name: String,
    /// The absolute path of the file.
    pub path: String,
}

/// One signature file the watcher had announced and that is gone, as
/// `signature.removed` carries it: deleted, or renamed away, in which case a
/// `signature.changed` names the new file.
///
/// A lifecycle event, like [`SignatureChanged`], and the reason a client that
/// lists signatures never keeps a row for a file another client deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SignatureRemoved {
    /// The file stem the signature was listed under.
    pub name: String,
}

/// An account's contact index was written, as `contact.changed` carries it:
/// by a rebuild, by the build a search ran because there was no index, or by
/// the bump a sync or a send gives the addresses it saw.
///
/// A lifecycle event: a client that shows the index reads it again with
/// `contact.search`, since the payload says only that and how big it is now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ContactChanged {
    /// The account whose index it is.
    pub account: String,
    /// How many contacts the index holds now.
    pub contacts: u64,
}

/// Why a configuration candidate was refused, as the `config.invalid` event
/// carries it and as the `-32007` payload spells it.
///
/// One shape for both, so a client renders a diagnostic the same way whether it
/// asked for the reload or merely watched one. `line` is the 1-based line of
/// the offending token and `null` for a diagnostic with no position: a
/// semantic refusal has no span to point at, and inventing one would send a
/// user to an innocent line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ConfigInvalid {
    /// The file the daemon read, or would have read.
    pub path: String,
    /// The 1-based line of the offending token, `null` when there is none.
    pub line: Option<u32>,
    /// One line a user can act on.
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The committed `mail.arrived` fixture decodes whole, presenter and all.
    #[test]
    fn the_mail_arrived_fixture_decodes() {
        let frame: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/notification.mail_arrived.json"))
                .expect("JSON");
        assert_eq!(frame["params"]["kind"], KIND_MAIL_ARRIVED);
        let arrived: MailArrived =
            serde_json::from_value(frame["params"]["payload"].clone()).expect("mail.arrived");
        assert_eq!(arrived.account, "tum");
        assert_eq!(arrived.arrivals.len(), 1);
        assert_eq!(
            arrived.presenter.as_deref(),
            Some(crate::reminder::PRESENTER_GUI)
        );
        assert_eq!(arrived.presenter_connection, Some(7));
    }

    /// PERSO-334: a `sync.completed` from a daemon that predates `given_up`
    /// decodes with an empty list, an empty list goes out as no key at all,
    /// so an older client reads the payload it always read, and a list goes
    /// out typed.
    #[test]
    fn given_up_is_an_additive_member_of_sync_completed_and_sync_health() {
        let older = serde_json::json!({
            "account": "work", "severity": "ok", "saved": 0, "skipped": 0,
            "flags_updated": 0, "pruned": 0, "prunes_deferred": 0, "uid_rebound": 0,
            "uidvalidity_resets": 0, "bodies_truncated": 0, "non_converging": [],
            "failed_mutations": 0, "error": null,
        });
        let mut tick: SyncCompleted = serde_json::from_value(older.clone()).expect("decodes");
        assert!(tick.given_up.is_empty());
        assert_eq!(serde_json::to_value(&tick).unwrap(), older);

        tick.given_up.push(GivenUpMessage {
            mailbox: "inbox".to_string(),
            uid: Some(3),
            kind: GivenUpKind::Refused,
            reason: "the server answered NO: Some messages could not be FETCHed".to_string(),
            retry_at: Some("2026-11-21T10:00:00+01:00".to_string()),
        });
        let json = serde_json::to_value(&tick).unwrap();
        assert_eq!(json["given_up"][0]["kind"], "refused");
        assert_eq!(serde_json::from_value::<SyncCompleted>(json).unwrap(), tick);

        let health: crate::state::SyncHealth =
            serde_json::from_value(serde_json::json!({"state": "ok", "reason": null, "at": null}))
                .expect("an older snapshot's health decodes");
        assert!(health.given_up.is_empty());
    }
}
