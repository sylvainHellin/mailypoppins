//! Fixture mode: a daemon stand-in in this process, for the frontend and the
//! reader tests, with no daemon and no mail server.
//!
//! `MP_DESKTOP_FIXTURE=1` (or `--fixture`) swaps the session's door for this.
//! It answers the same wire methods with the same shapes the daemon does, from
//! `clients/desktop/fixtures/*.json` compiled in, so every command, the event
//! pump and the `mpmsg` scheme run their real code over it: a refusal is the
//! text `mp_client::session` produces for a daemon refusal, and an event is an
//! [`Incoming`] on the same channel type the session thread posts to.
//!
//! [`Fixture::simulate`] drives the connection states a real daemon produces
//! (disconnect, reconnect, restart, resync, new mail, shutdown) so the
//! frontend's connection and resync screens are testable, plus a rolled-back
//! drain (`rollback`) and a send hold another client armed (`hold`).
//!
//! `fixtures/calendar.json` holds each account's invitation rows, and
//! `message.ics` answers a row's `invite.ics` from the same file;
//! `invite_update` and `invite_cancel` change `work`'s steering
//! committee the way a new version or a cancellation of it arriving would.
//! `message.invite` answers a row's event from the same agenda (or, for the
//! emails those two deliver, from the version they carried);
//! `calendar.rsvp` refuses the Graph account `home` with the daemon's
//! sentence before anything else, then settles after [`RSVP_DELAY`] with
//! the agenda row's own reply changed and `state.invalidate` of the
//! account's Sent mailbox, or, after `rsvp_fail`, fails with an SMTP error
//! and parks a `failed` outbox row. `send.invite` refuses `home` with the
//! daemon's Graph sentence, then the CLI's refusals in the daemon's order,
//! and settles a `SendOutcome` after the send delay, the invitation filed
//! in Sent and added to the agenda as the user's own; `send_fail` fails it.
//!
//! The server calendar (PERSO-200) comes from `fixtures/calendar-server.json`:
//! `calendar.list` answers its calendars, `calendar.set_visibility` flips one
//! and publishes `calendar.changed`, and `calendar.view` answers the events of
//! the visible calendars that overlap the range, in start order;
//! `event.respond` refuses a word it does not take, an
//! unknown event, `send_response: false` on an `imip:` event and with a
//! comment with the daemon's sentence, then settles after [`RSVP_DELAY`] with the event's own
//! response changed and `calendar.changed`, or after `rsvp_fail` fails with
//! the SMTP error. `message.invite` names the server event of a `home`
//! invitation as `event_id`, as the daemon does on an account with a backend.
//! `event.create` (PERSO-255) resolves the event with the daemon's own
//! `mp_core::calendar_write::resolve_input`, refuses a calendar whose
//! backend does not write or which the user may not write to, puts the
//! event in the server calendar at once (or finds the one its transaction
//! id made) with `calendar.changed`, answers `{operation_id,
//! transaction_id}` and settles an `EventWriteResult` after [`RSVP_DELAY`].
//! `event.update`, `event.cancel` and `event.delete` refuse what the daemon
//! refuses in its words (an `imip:` event, an occurrence, a read-only
//! calendar, an attendee's change beyond reminder and show-as, a cancel by
//! an attendee or of an event without attendees, a delete of a live
//! meeting), read an update with the daemon's own `resolve_patch`, change
//! or remove the event at once with `calendar.changed`, and settle the
//! daemon's result after [`RSVP_DELAY`]. A cancel or delete that removed an
//! event is remembered, as the daemon's `calendar_removed_events`: a repeat
//! of the same method on that event settles with the first call's result,
//! while another method or an id never held is refused.
//!
//! `contact.search` answers each account's ranked contacts from
//! `fixtures/contacts.json`: a case-insensitive substring match over the
//! address and the display name, in the file's score order, capped at
//! `limit` (20 when absent). `contact.rebuild` reports its one progress,
//! phase `contacts` with the account as its message, and settles after
//! [`REBUILD_DELAY`] with `saved: written`; after `rebuild_refused` the next
//! one settles `refused_shrunk` with 3 contacts found and the index kept.
//!
//! `config.get` answers `<temp>/mp-desktop-fixture-<pid>/config.toml`, written
//! at load from the `config.toml` template (its accounts are
//! `accounts.json`'s), with state `ok` and `config.json` as the effective
//! configuration; `diagnostic.log_path` answers
//! `<root>/logs/mailypoppins-2026-09-30.log`, written at load with ten lines.
//! `config.reload` re-reads that file: it publishes `config.changed` with
//! nothing added, updated or removed and answers the same three empty lists,
//! or, once `config_invalid` appended [`CONFIG_INVALID_LINE`], publishes
//! `config.invalid` naming that line and refuses with `-32007`, the daemon's
//! configuration left as it was. `config.set_password` journals the account
//! and the kind with the value redacted ([`Fixture::password_writes`]) and
//! answers `stored: true` under the daemon's key, `<kind>-password-<account>`.
//! `config.add_account` appends the daemon's `[[accounts]]` block to
//! config.toml and serves the account at once, ready, with an empty Inbox,
//! Archive and Sent, in `account.list`, `mailbox.list`, the bootstrap and
//! `config.get`, then publishes `config.changed` naming it as `added`; a
//! taken name or a missing file is refused in the daemon's words.
//! `config.init` does the same with a whole file, and only where none
//! exists: `config_absent` removes config.toml and every account and
//! restarts the daemon, whose `config.get` then answers `absent`.
//! `config.oauth2_login` refuses as the daemon does (unknown account,
//! password account, no client or tenant), then reports its device code
//! ([`DEVICE_CODE_MESSAGE`]) as its one progress after [`DEVICE_CODE_DELAY`]
//! and waits: `oauth_approve` settles every waiting sign-in `stored`,
//! `oauth_deny` fails it with [`OAUTH_DENIED`]. With a `candidate` it signs
//! the wizard's draft in instead of a configured account, and an approved one
//! is staged until `config.add_account` or `config.init` writes the account.
//! `config.probe` refuses as the daemon does, then accepts every login but
//! one whose password is [`PROBE_WRONG_PASSWORD`] (answered `ok: false` with
//! [`probe_refused`]'s sentence) and one of a token account with no staged
//! sign-in; a `mailboxes` probe lists [`PROBE_IMAP_MAILBOXES`], or
//! [`PROBE_GRAPH_FOLDERS`] for a Graph candidate.
//!
//! The signatures are `signatures.json`'s, held in memory and mirrored to
//! `<temp>/mp-desktop-fixture-<pid>/signatures/<name>.md` so an Edit opens a
//! real file. The six `signature.*` methods answer as the daemon does, with
//! its sentences; a create and a rename publish the watcher's
//! `signature.changed` for the new file, a delete and a rename the watcher's
//! `signature.removed` for the file that went, and `signature_changed` edits
//! `work` as another window would.
//!
//! `send.draft` and `send.approved` arm a hold of the fixture's own
//! `email.send_hold_secs` when asked for one, count it down through the same
//! machinery, then "send": the draft file goes, a filed copy lands in Sent,
//! an in-memory outbox gets its row, and the operation settles with a
//! `SendOutcome` or an `ApprovedOutcome`. `send_fail`, `send_partial` and
//! `send_pending_append` decide what the next send comes to.
//! `send.outbox_retry` re-arms a `failed` or `sent_pending_append` row and
//! runs it through the same simulations (a retry with none delivers it and
//! the row goes); `send.outbox_discard` drops a row. Every outbox change
//! publishes `state.invalidate` of `outbox:<account>`.
//!
//! The five message mutations change the rows in memory and publish what the
//! daemon publishes for them: nothing with the answer, then, once the
//! account's mutations have been quiet for [`DRAIN_DELAY`], one
//! `state.invalidate` per mailbox whose counts moved (the drainer, #0133).
//! Every mutation is journaled, so `rollback` can put the rows back the way a
//! server refusal does.
//!
//! The HTML bodies get the daemon's CSP meta tag prepended like a rendition
//! does, but their `<meta http-equiv="refresh">` is deliberately **not**
//! stripped: the hostile fixture exercises the reader's own defences.
//!
//! Drafts are real Markdown-with-frontmatter files in a per-run directory,
//! `<temp>/mp-desktop-fixture-<pid>/drafts/<account>/`, written through the
//! same `mp_core::draft` builders the daemon uses; `drafts.json` (whose rows
//! the frontend's mock reads as they are) and `draft-bodies.json` seed them.
//! Every call rescans that directory, as the daemon's `draft.*` queries do,
//! so a file changed behind the fixture's back (a client-side recipient
//! rewrite, a simulated editor save) is what the next answer reads. The
//! fixture names every file it builds `<id>.md` (a created draft keeps its
//! given name), so a draft whose frontmatter breaks is still addressed by
//! its id, the file stem the daemon's watcher falls back to.
//!
//! `message.list_conversations` answers the whole collected listing in one
//! call, with no stream, and `message.thread` answers with its
//! `prefer_mailbox` and `include_drafts` (#0142): every message is its own
//! conversation but one canned thread (`fixture/conversations.rs`).

mod conversations;
mod notes;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use mp_client::events::Incoming;
use mp_core::draft::{DraftRecipientEdit, SourceMessage};
use mp_core::selector::{message_key, Selector};
use mp_protocol::calendar::{
    AgendaEvent, CalendarEvent, CalendarEventTime, CalendarInfo, CalendarRecurrence,
    CalendarSeries, EventFrontmatter, IMIP_EVENT_PREFIX,
};
use mp_protocol::draft::{
    DraftCreated, DraftEntry, DraftHtml, DraftKind, DraftListing, DraftLocation, DraftMessage,
    DraftPreview, DraftReport, DraftSkip, DraftSource, DraftValidation,
};
use mp_protocol::events::{
    Diagnostic, DraftInvalid, KIND_DRAFT_CHANGED, KIND_DRAFT_INVALID, KIND_MUTATIONS_ROLLED_BACK,
    KIND_NOTE_CHANGED, KIND_OPERATION_FINISHED, KIND_OPERATION_PROGRESS,
    KIND_SENDER_BLOCKLIST_CHANGED, KIND_SEND_HOLD_CANCELLED, KIND_SEND_HOLD_FIRED,
    KIND_SEND_HOLD_STARTED, KIND_SEND_HOLD_TICK, KIND_SIGNATURE_CHANGED, KIND_SIGNATURE_REMOVED,
    KIND_SYNC_COMPLETED,
};
use mp_protocol::reminder::{CalendarReminder, PRESENTER_GUI};
use mp_protocol::send::{
    ApprovedOutcome, HoldListing, HoldStatus, OutboxCounts, OutboxListing, OutboxRetryOutcome,
    OutboxRow, RecipientOutcome, SendOutcome, SentCopy,
};
use mp_protocol::state::Bootstrap;
use mp_protocol::EventEnvelope;

const BOOTSTRAP: &str = include_str!("../../fixtures/bootstrap.json");
const ACCOUNTS: &str = include_str!("../../fixtures/accounts.json");
const MESSAGES: &str = include_str!("../../fixtures/messages.json");
const DRAFTS: &str = include_str!("../../fixtures/drafts.json");
const HTML: &str = include_str!("../../fixtures/html.json");
const DRAFT_BODIES: &str = include_str!("../../fixtures/draft-bodies.json");
const SIGNATURES: &str = include_str!("../../fixtures/signatures.json");
const CALENDAR: &str = include_str!("../../fixtures/calendar.json");
const CALENDAR_SERVER: &str = include_str!("../../fixtures/calendar-server.json");
const CONTACTS: &str = include_str!("../../fixtures/contacts.json");
const CONFIG: &str = include_str!("../../fixtures/config.json");
const CONFIG_TOML: &str = include_str!("../../fixtures/config.toml");

/// The connection id the fixture's `state.bootstrap` names, and the
/// `presenter_connection` of the reminders it fires: this app presents them.
const CONNECTION: u64 = 1;

/// The daemon's dated log file the fixture writes and `diagnostic.log_path`
/// names, under `<root>/logs/`.
pub const FIXTURE_LOG_NAME: &str = "mailypoppins-2026-09-30.log";

/// How many lines that log holds.
pub const FIXTURE_LOG_LINES: usize = 10;

/// The agenda row `invite_update` and `invite_cancel` change: `work`'s
/// steering committee, the inbox invitation of `messages.json`.
pub const INVITE_ROW: i64 = 1008;

/// The address every fixture account sends from.
const FIXTURE_FROM: &str = "Me <me@example.com>";

/// The line `editor_save` appends.
pub const EDITOR_SAVE_LINE: &str = "A line the fixture's editor added.";

/// The default gap between two server-search hits.
const HIT_DELAY: Duration = Duration::from_millis(150);

/// How long an account's mutations stay quiet before the drain runs, the
/// daemon's `DRAIN_DEBOUNCE`.
pub const DRAIN_DELAY: Duration = Duration::from_millis(1500);

/// How long a sync pass runs before it completes.
const SYNC_DELAY: Duration = Duration::from_millis(800);

/// The window a `hold` simulation arms, in seconds, and the fixture's
/// `email.send_hold_secs` until `send_hold:<n>` changes it.
pub const SIMULATED_HOLD_SECS: u64 = 10;

/// How long a send takes once its hold is over, the SMTP round trip.
const SEND_DELAY: Duration = Duration::from_millis(400);

/// Why a `send_fail` send failed, as a transport would say it.
pub const SEND_FAIL_REASON: &str = "421 4.7.0 fixture: the server closed the connection";

/// How long an RSVP's submission takes.
pub const RSVP_DELAY: Duration = Duration::from_millis(500);

/// How long a contact index rebuild walks the store.
pub const REBUILD_DELAY: Duration = Duration::from_millis(600);

/// How many contacts a rebuild after `rebuild_refused` finds, too few for
/// the cache guard to let it replace the index.
pub const REFUSED_REBUILD_FOUND: u64 = 3;

/// `contact.search`'s `limit` when the call names none, the daemon's.
const CONTACT_SEARCH_LIMIT: usize = 20;

/// The daemon's `GRAPH_REFUSAL` for `send.invite` (`ANO-4`), word for word.
pub const GRAPH_INVITE_REFUSAL: &str =
    "Sending an invitation by mail is not supported for Graph accounts yet \
     (Graph calendar send is tracked by #0036, blocked on #0035). Use an SMTP-configured account.";

/// The daemon's `GRAPH_RSVP_REFUSAL` (`ANO-4`), word for word.
pub const GRAPH_RSVP_REFUSAL: &str =
    "RSVP is not supported for Graph accounts yet (#0036, blocked on #0035)";

/// The daemon's `IMIP_SILENT_REFUSAL`, word for word: `event.respond` with
/// `send_response: false` on an invitation mail's event.
pub const IMIP_SILENT_REFUSAL: &str =
    "send_response: false needs a calendar backend: an invitation mail is answered by the reply \
     mail itself, and without one nothing would record the answer";

/// The daemon's `PROPOSAL_WITH_ACCEPT_REFUSAL`, word for word.
pub const PROPOSAL_WITH_ACCEPT_REFUSAL: &str =
    "A new time is proposed with tentative or decline, not with accept";

/// The daemon's `SILENT_PROPOSAL_REFUSAL`, word for word.
pub const SILENT_PROPOSAL_REFUSAL: &str =
    "A proposed time goes to the organizer, so it needs send_response; drop the proposal to \
     answer without telling them";

/// The daemon's `SILENT_COMMENT_REFUSAL`, word for word.
pub const SILENT_COMMENT_REFUSAL: &str =
    "A comment goes to the organizer, so it needs send_response; drop the comment to answer \
     without telling them";

/// The daemon's `IMIP_PROPOSAL_REFUSAL`, word for word.
pub const IMIP_PROPOSAL_REFUSAL: &str =
    "mp cannot propose a new time by mail yet (no iCalendar COUNTER); answer tentative or \
     decline with a comment naming the time you suggest";

/// The window `calendar.view` reports the fixture's server cache holds.
const SERVER_WINDOW: (&str, &str) = ("2099-09-14T00:00:00Z", "2100-10-14T00:00:00Z");

/// Why a `send_partial` send's last recipient was refused.
pub const SEND_REFUSED_REASON: &str = "550 5.1.1 fixture: no such mailbox";

/// Why the server deferred an invitation mail's attendee on
/// `queued.example` ([`imip_reached`]).
pub const IMIP_DEFERRED_REASON: &str = "451 4.7.1 fixture: try again later";

/// Why an invitation mail's attendee on `parked.example` has no verdict
/// ([`imip_reached`]).
pub const IMIP_NO_VERDICT_REASON: &str = "fixture: connection reset before the 250";

/// What an invitation mail's change did for each recipient, as the daemon's
/// `EventUpdateResult` and `EventCancelResult` name them (PERSO-204).
#[derive(Debug, Default, PartialEq)]
struct ImipReached {
    told: Vec<String>,
    queued: Vec<RecipientOutcome>,
    parked: Vec<RecipientOutcome>,
    refused: Vec<RecipientOutcome>,
}

impl ImipReached {
    /// Writes `queued`, `parked` and `refused` into a settled change's
    /// `result`, each left out when empty, as the daemon writes them.
    fn fill(self, result: &mut Value) {
        for (key, list) in [
            ("queued", self.queued),
            ("parked", self.parked),
            ("refused", self.refused),
        ] {
            if !list.is_empty() {
                result[key] = serde_json::to_value(list).unwrap_or_default();
            }
        }
    }
}

/// What an invitation mail's change did for each of `recipients`, read off
/// its domain as the daemon reads the server's verdicts, the TypeScript
/// fixture's `imipReached`: `queued.example` deferred (it waits in the
/// outbox), `parked.example` with no verdict (parked there),
/// `refused.example` refused for good, any other told.
fn imip_reached(recipients: &[String]) -> ImipReached {
    let mut reached = ImipReached::default();
    let outcome = |address: &str, error: &str| RecipientOutcome {
        address: address.to_string(),
        role: "To".into(),
        delivered: false,
        error: Some(error.into()),
        nothing_sent: false,
    };
    for address in recipients {
        let domain = address
            .rsplit_once('@')
            .map_or("", |(_, domain)| domain)
            .to_ascii_lowercase();
        match domain.as_str() {
            "queued.example" => reached.queued.push(outcome(address, IMIP_DEFERRED_REASON)),
            "parked.example" => reached
                .parked
                .push(outcome(address, IMIP_NO_VERDICT_REASON)),
            "refused.example" => reached.refused.push(outcome(address, SEND_REFUSED_REASON)),
            _ => reached.told.push(address.clone()),
        }
    }
    reached
}

/// The recipient a `send_partial` send adds when its draft names only one,
/// so one recipient can be refused while another gets it.
pub const SEND_REFUSED_EXTRA: &str = "nobody@refused.example";

/// The mailbox `message.archive` moves into, the daemon's `ARCHIVE_MAILBOX`.
const ARCHIVE_MAILBOX: &str = "archive";

/// Keys a fixture row carries that a `message.list` row does not.
const FIXTURE_ONLY_KEYS: &[&str] = &["body", "attachments"];

/// The directory under the per-run root the signature files mirror into.
const SIGNATURES_DIR: &str = "signatures";

/// The line `signature_changed` appends to `work`, as an edit in another
/// window would.
pub const SIGNATURE_EDIT_LINE: &str = "Edited behind the fixture's back.";

/// The file `config.get` names, under the per-run root.
const CONFIG_FILE: &str = "config.toml";

/// The line `config_invalid` appends to `config.toml`: a bare key, which no
/// TOML parser takes.
pub const CONFIG_INVALID_LINE: &str = "this line is not toml";

/// Why `config.reload` refuses that line, the toml parser's words.
pub const CONFIG_INVALID_MESSAGE: &str = "key with no value, expected `=`";

/// The directory under the per-run root the daemon log lives in.
const LOGS_DIR: &str = "logs";

/// The verification URL and the user code a fixture sign-in reports, the
/// device-code progress's message.
pub const DEVICE_CODE_MESSAGE: &str = "https://microsoft.com/devicelogin FXTR-CODE";

/// How long a sign-in takes to report its device code.
pub const DEVICE_CODE_DELAY: Duration = Duration::from_millis(300);

/// Why an `oauth_deny` sign-in failed, the provider flow's sentence.
pub const OAUTH_DENIED: &str = "Authorization was declined by the user.";

/// The one password a fixture probe refuses.
pub const PROBE_WRONG_PASSWORD: &str = "wrong-password";

/// What the server says to [`PROBE_WRONG_PASSWORD`], per check.
pub fn probe_refused(check: &str) -> String {
    match check {
        "smtp" => "SMTP authentication failed: 535 5.7.8 Authentication credentials invalid".into(),
        _ => "IMAP login failed: [AUTHENTICATIONFAILED] Authentication failed.".into(),
    }
}

/// The mailboxes a fixture IMAP server lists, in its order.
pub const PROBE_IMAP_MAILBOXES: &[&str] = &[
    "INBOX",
    "Archive",
    "Drafts",
    "Sent",
    "Spam",
    "Trash",
    "Lists/rust",
];

/// The folders a fixture Graph account lists, in its order.
pub const PROBE_GRAPH_FOLDERS: &[&str] = &[
    "Inbox",
    "Archive",
    "Drafts",
    "Sent Items",
    "Deleted Items",
    "Junk Email",
];

/// The three mailboxes an added account starts with: role, slug, label.
const ADDED_MAILBOXES: [(&str, &str, &str); 3] = [
    ("inbox", "inbox", "Inbox"),
    ("archive", "archive", "Archive"),
    ("sent", "sent", "Sent"),
];

/// What [`Fixture::simulate`] can do.
pub const SIMULATIONS: &[&str] = &[
    "disconnect",
    "reconnect",
    "restart",
    "resync",
    "new_mail",
    "shutdown",
    "rollback",
    "hold",
    "editor_save",
    "editor_invalid",
    "send_fail",
    "send_partial",
    "send_pending_append",
    "send_hold:<secs>",
    "invite_update",
    "invite_cancel",
    "rsvp_fail",
    "rebuild_refused",
    "signature_changed",
    "config_invalid",
    "config_absent",
    "oauth_approve",
    "oauth_deny",
    "reminder",
];

/// `fixtures/calendar.json`: each account's agenda and the `invite.ics`
/// source of a row, by row id.
#[derive(serde::Deserialize)]
struct CalendarSeed {
    events: BTreeMap<String, Vec<AgendaEvent>>,
    ics: BTreeMap<String, String>,
}

/// An invitation the fixture is sending.
struct InviteSend {
    account: String,
    subject: String,
    start: String,
    end: Option<String>,
    location: Option<String>,
    recipients: Vec<RecipientOutcome>,
}

/// `fixtures/calendar-server.json`: the server calendar `calendar.list`,
/// `calendar.view` and `event.respond` answer from (PERSO-200),
/// and per account the server event each invitation row stands for, by row
/// id, which `message.invite` names as `event_id`.
#[derive(serde::Deserialize)]
struct ServerCalendarSeed {
    calendars: Vec<CalendarInfo>,
    events: Vec<CalendarEvent>,
    invites: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    series: Vec<SeriesSeed>,
}

/// A series the fixture's server holds: its master, which no view lists
/// and `event.get` answers, and its rule.
#[derive(Debug, Clone, serde::Deserialize)]
struct SeriesSeed {
    master: CalendarEvent,
    #[serde(default)]
    recurrence: Option<CalendarRecurrence>,
}

/// How many occurrences the fixture expands a rule without a count into.
const FIXTURE_OCCURRENCES: u32 = 3;

/// The occurrences of the series `master` repeats by `rule`: from its start
/// at the rule's step (every `interval` days, weeks, months or years; the
/// fixture leaves the weekdays and the week of the month to the daemon),
/// `count` of them or [`FIXTURE_OCCURRENCES`], none past `until`. Each is
/// named by the master's id and its date and carries the master's details.
fn expanded_occurrences(master: &CalendarEvent, rule: &CalendarRecurrence) -> Vec<CalendarEvent> {
    // A text starting with `YYYY-MM-DD` moved by the rule's `n`th step, the
    // rest (a time of day and its offset) kept: the fixture's times are UTC.
    let step = |text: &str, n: u32| -> Option<String> {
        let (date, rest) = (text.get(..10)?, text.get(10..)?);
        let part = |range: std::ops::Range<usize>| date.get(range)?.parse::<i64>().ok();
        let (year, month, day) = (part(0..4)?, part(5..7)?, part(8..10)?);
        let by = i64::from(rule.interval.max(1) * n);
        let (year, month, day) = match rule.frequency.as_str() {
            "daily" | "weekly" => {
                let days = if rule.frequency == "daily" {
                    by
                } else {
                    by * 7
                };
                civil_from_days(days_from_civil(year, month, day) + days)
            }
            frequency => {
                let months =
                    year * 12 + month - 1 + if frequency == "monthly" { by } else { by * 12 };
                let (year, month) = (months.div_euclid(12), months.rem_euclid(12) + 1);
                let last = civil_from_days(days_from_civil(year, month + 1, 1) - 1).2;
                (year, month, day.min(last))
            }
        };
        Some(format!("{year:04}-{month:02}-{day:02}{rest}"))
    };
    let until = rule.until.clone();
    (0..rule.count.unwrap_or(FIXTURE_OCCURRENCES))
        .filter_map(|n| {
            let mut occurrence = master.clone();
            occurrence.time = match &master.time {
                CalendarEventTime::Timed { start, end, zone } => CalendarEventTime::Timed {
                    start: step(start, n)?,
                    end: step(end, n)?,
                    zone: zone.clone(),
                },
                CalendarEventTime::AllDay { start, end } => CalendarEventTime::AllDay {
                    start: step(start, n)?,
                    end: step(end, n)?,
                },
            };
            let first = match &occurrence.time {
                CalendarEventTime::Timed { start, .. } => start.clone(),
                CalendarEventTime::AllDay { start, .. } => start.clone(),
            };
            if until
                .as_deref()
                .is_some_and(|until| first.get(..10) > Some(until))
            {
                return None;
            }
            occurrence.id = format!("{}-{}", master.id, first.get(..10)?.replace('-', ""));
            occurrence.kind = "occurrence".into();
            occurrence.series_master_id = Some(master.id.clone());
            occurrence.recurrence_id = Some(first);
            Some(occurrence)
        })
        .collect()
}

/// The days from 1970-01-01 to `year`-`month`-`day` of the proleptic
/// Gregorian calendar, a month past December rolling into the next year.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let (year, month) = (
        year + (month - 1).div_euclid(12),
        (month - 1).rem_euclid(12) + 1,
    );
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let of_era_days = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    era * 146_097 + of_era_days - 719_468
}

/// The date `days` after 1970-01-01, as `(year, month, day)`.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days - era * 146_097;
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * of_year + 2) / 153;
    let day = of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// The fixture accounts' own address, their `default_from`, which a
/// `calendar.freebusy` asks about first.
pub const FIXTURE_OWN_ADDRESS: &str = "me@example.com";

/// A colleague the fixture's `calendar.freebusy` knows: busy 10:00 to 11:00
/// and tentative 15:00 to 16:00 after the range's start, which is 10:00 and
/// 15:00 on a day asked as a date.
pub const FIXTURE_COLLEAGUE: &str = "robin@example.com";

/// What the fixture's `calendar.freebusy` says of an address it does not
/// know, Graph's words for one outside the tenant.
pub const FIXTURE_NO_FREE_BUSY: &str = "Proxy web request failed (5016)";

/// The settled `calendar.freebusy` of `query`: the account's own timed
/// events as its blocks, [`FIXTURE_COLLEAGUE`]'s two blocks, a room (an
/// address starting `room`) free, any other address without free/busy.
fn fixture_free_busy(
    account: &str,
    query: &mp_core::calendar_freebusy::FreeBusyQuery,
    own: &[CalendarEvent],
) -> Value {
    use mp_core::calendar_freebusy::{to_result, Schedule, ScheduleItem};
    use mp_core::calendar_model::ShowAs;
    let mine: Vec<ScheduleItem> = own
        .iter()
        .filter(|e| !e.cancelled && e.show_as != "free")
        .filter_map(|e| match &e.time {
            CalendarEventTime::Timed { start, end, .. } => serde_json::from_value(json!({
                "start": start,
                "end": end,
                "status": e.show_as,
                "subject": e.summary,
                "location": e.location,
            }))
            .ok(),
            CalendarEventTime::AllDay { .. } => None,
        })
        .collect();
    let hours = |n: u64| query.window.start + Duration::from_secs(n * 3600);
    let colleague: Vec<ScheduleItem> = [(10, 11, ShowAs::Busy), (15, 16, ShowAs::Tentative)]
        .into_iter()
        .map(|(from, to, status)| ScheduleItem {
            start: hours(from),
            end: hours(to),
            status,
            subject: None,
            location: None,
        })
        .collect();
    let schedules: Vec<Schedule> = query
        .addresses
        .iter()
        .map(|address| {
            let lower = address.to_ascii_lowercase();
            if lower == FIXTURE_OWN_ADDRESS {
                Schedule::from_items(address, mine.clone(), query)
            } else if lower == FIXTURE_COLLEAGUE {
                Schedule::from_items(address, colleague.clone(), query)
            } else if lower.starts_with("room") {
                Schedule::from_items(address, Vec::new(), query)
            } else {
                Schedule::unavailable(address, FIXTURE_NO_FREE_BUSY)
            }
        })
        .collect();
    serde_json::to_value(to_result(account, query, &schedules)).unwrap_or(Value::Null)
}

/// The server event a fixture `event.create` of `input` makes as `id` in
/// `calendar`, the user its organizer, as the daemon's cache answers it.
fn created_event(
    calendar: &CalendarInfo,
    id: &str,
    input: &mp_core::calendar_write::EventInput,
    transaction_id: &str,
) -> Result<CalendarEvent> {
    // The model's own serialisation is the wire's `CalendarEventTime`.
    let time = serde_json::to_value(&input.time)?;
    let attendees: Vec<Value> = input
        .attendees
        .iter()
        .map(
            |a| json!({"name": a.name, "email": a.email, "role": a.role, "status": "needs-action"}),
        )
        .collect();
    let mut event = json!({
        "account": calendar.account,
        "calendar": calendar.id,
        "id": id,
        "uid": format!("{id}@fixture.example.com"),
        "kind": "single",
        "summary": input.summary,
        "time": time,
        "location": input.location,
        "body": input.body,
        "attendees": attendees,
        "own_response": "organizer",
        "reminder": input.reminder.unwrap_or(Some(15)),
        "is_online_meeting": input.online_meeting,
        "sensitivity": "normal",
        "show_as": "busy",
        "is_organizer": true,
        "transaction_id": transaction_id,
    });
    if input.online_meeting {
        event["online_meeting_url"] = json!(format!("https://teams.example.com/join/{id}"));
        event["online_meeting_provider"] = json!("teams-for-business");
    }
    let object = event.as_object_mut().expect("an object");
    object.retain(|_, v| !v.is_null());
    Ok(serde_json::from_value(event)?)
}

/// The daemon's refusal of an attendee's change beyond the reminder and
/// the show-as.
pub const ORGANIZER_ONLY_REFUSAL: &str = "Only the organizer can change this event";

/// The slot a proposal on `event` names, after the daemon's refusals: the
/// user's own meeting, a cancelled one, one whose organizer accepts no
/// proposals, and a time that does not read, all `-32602`, the times read
/// in the event's zone or Europe/Berlin.
fn proposed_slot(
    method: &str,
    event: &CalendarEvent,
    proposal: &mp_protocol::calendar::EventProposedTime,
) -> Result<mp_protocol::calendar::CalendarTimeSlot> {
    let refusal = |message: &str| refused(method, -32602, message);
    let title = &event.summary;
    if event.cancelled {
        return Err(refusal(&format!(
            "{title} was cancelled by its organizer; there is no time to move"
        )));
    }
    if event.is_organizer || event.own_response == "organizer" {
        return Err(refusal(&format!(
            "You organize {title}; change its time with event.update instead of proposing one"
        )));
    }
    if !event.allow_new_time_proposals {
        return Err(refusal(&format!(
            "The organizer of {title} does not accept new time proposals"
        )));
    }
    let berlin = mp_core::calendar_model::parse_zone("Europe/Berlin")
        .ok_or_else(|| refused(method, -32603, "no Europe/Berlin zone"))?;
    let model = model_event(event).map_err(|e| refused(method, -32603, &format!("{e:#}")))?;
    let proposed = mp_core::calendar_write::resolve_proposal(proposal, &model, berlin)
        .map_err(|why| refusal(&why))?;
    // The model's instants serialise as the daemon's RFC 3339 UTC.
    serde_json::to_value(proposed.slot)
        .and_then(serde_json::from_value)
        .map_err(|e| refused(method, -32603, &format!("{e:#}")))
}

/// `event` in the neutral model's terms, as much of it as
/// `resolve_patch` reads: its time and its kind.
fn model_event(event: &CalendarEvent) -> Result<mp_core::calendar_model::Event> {
    Ok(serde_json::from_value(json!({
        "account": event.account,
        "calendar": event.calendar,
        "id": event.id,
        "uid": event.uid,
        "summary": event.summary,
        "time": event.time,
        "own_response": "none",
        "sensitivity": "normal",
        "show_as": "busy",
    }))?)
}

/// `event` with the fields `patch` names changed, as the daemon's cache
/// answers it after `event.update`: a re-invited attendee keeps their
/// answer, and a Teams link once on stays on.
fn patched_event(
    event: &CalendarEvent,
    patch: &mp_core::calendar_write::EventPatch,
) -> Result<CalendarEvent> {
    let mut value = serde_json::to_value(event)?;
    if let Some(summary) = &patch.summary {
        value["summary"] = json!(summary);
    }
    if let Some(time) = &patch.time {
        value["time"] = serde_json::to_value(time)?;
    }
    if let Some(location) = &patch.location {
        value["location"] = json!(location);
    }
    if let Some(body) = &patch.body {
        value["body"] = json!(body);
    }
    if let Some(attendees) = &patch.attendees {
        let status = |email: &str| {
            event
                .attendees
                .iter()
                .find(|a| a.email.eq_ignore_ascii_case(email))
                .map_or("needs-action".to_string(), |a| a.status.clone())
        };
        value["attendees"] = json!(attendees
            .iter()
            .map(|a| json!({"name": a.name, "email": a.email, "role": a.role,
                            "status": status(&a.email)}))
            .collect::<Vec<_>>());
    }
    if patch.online_meeting == Some(true) && !event.is_online_meeting {
        value["is_online_meeting"] = json!(true);
        value["online_meeting_provider"] = json!("teams-for-business");
        value["online_meeting_url"] = json!(format!("https://teams.example.com/join/{}", event.id));
    }
    if let Some(reminder) = patch.reminder {
        value["reminder"] = json!(reminder);
    }
    if let Some(show_as) = patch.show_as {
        value["show_as"] = serde_json::to_value(show_as)?;
    }
    if let Some(sensitivity) = patch.sensitivity {
        value["sensitivity"] = serde_json::to_value(sensitivity)?;
    }
    if let Some(rule) = &patch.recurrence {
        value["recurrence"] = json!(rule.describe());
    }
    if let Some(object) = value.as_object_mut() {
        object.retain(|_, v| !v.is_null());
    }
    Ok(serde_json::from_value(value)?)
}

/// An `event.respond` the fixture is answering.
struct EventAnswer {
    account: String,
    event: String,
    response: String,
    /// The answer as an attendee status: `accepted`, `tentative`, `declined`.
    status: &'static str,
    comment: Option<String>,
    send_response: bool,
    /// The time the answer proposed, as UTC instants.
    proposed_time: Option<mp_protocol::calendar::CalendarTimeSlot>,
}

/// An RSVP the fixture is submitting.
struct RsvpReply {
    account: String,
    row_id: i64,
    selector: String,
    response: String,
    /// The reply as an attendee status: `accepted`, `tentative`, `declined`.
    status: &'static str,
    event: EventFrontmatter,
}

/// One `editor_open` the fixture stubbed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorOpen {
    pub path: String,
    /// The argument vector the editor would have run with.
    pub command: Vec<String>,
}

/// One row as it was before a mutation changed it.
struct Journaled {
    account: String,
    mailbox: String,
    index: usize,
    row: Value,
}

/// What the next send comes to, once (`send_fail`, `send_partial`,
/// `send_pending_append`); a send with none is delivered and filed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SendSimulation {
    /// The transport fails: the operation fails and the outbox row is `failed`.
    Fail,
    /// The last recipient is refused: `partial` (SND-08).
    Partial,
    /// Delivered, and the Sent copy is still owed: `sent_pending_append`.
    PendingAppend,
}

/// What a send operation does once its hold is over.
#[derive(Clone, Debug)]
enum SendWork {
    Draft { account: String, id: String },
    Approved { account: String },
}

/// One account's outbox, in memory: every row a send left, and whether the
/// account has ever sent.
#[derive(Default)]
struct FixtureOutbox {
    ever_used: bool,
    rows: Vec<OutboxRow>,
}

impl FixtureOutbox {
    /// The rows `send.outbox_list` lists: everything not `done`, and a `done`
    /// row that kept a partial-delivery note.
    fn unfinished(&self) -> Vec<OutboxRow> {
        self.rows
            .iter()
            .filter(|r| r.state != "done" || r.partial)
            .cloned()
            .collect()
    }

    fn counts(&self) -> OutboxCounts {
        let rows = self.unfinished();
        OutboxCounts {
            open: rows
                .iter()
                .filter(|r| r.state == "pending_send" || r.state == "sent_pending_append")
                .count(),
            failed: rows.iter().filter(|r| r.state == "failed").count(),
            partial: rows.iter().filter(|r| r.partial).count(),
        }
    }
}

/// One armed send hold.
struct Hold {
    status: HoldStatus,
    deadline: Instant,
}

struct State {
    bootstrap: Value,
    accounts: Value,
    /// account -> mailbox slug -> rows, newest first.
    messages: BTreeMap<String, BTreeMap<String, Vec<Value>>>,
    /// account -> the listing of the last rescan of its drafts directory.
    drafts: BTreeMap<String, DraftListing>,
    /// The per-run directory the draft files live under.
    root: PathBuf,
    signatures: Value,
    /// The blocked senders, lowercase and sorted (PERSO-261).
    blocked: Vec<String>,
    /// The notes on mail (PERSO-315).
    notes: notes::NoteBook,
    /// Every stubbed `editor_open`, oldest first.
    editor_opens: Vec<EditorOpen>,
    /// Every file the system opener was asked to open, oldest first.
    opened: Vec<String>,
    /// What `~` means to `draft.attach*`, the daemon's `$HOME`.
    home: Option<PathBuf>,
    next_draft: u64,
    html: BTreeMap<i64, String>,
    instance: u32,
    revision: u64,
    down: bool,
    next_op: u64,
    next_row: i64,
    operations: BTreeMap<String, Value>,
    /// The gap before each server-search hit, so a user sees them stream.
    hit_delay: Duration,
    /// Every row change a mutation made, oldest first.
    journal: Vec<Journaled>,
    /// account -> mailbox -> the `(total, unread)` clients were last told.
    published: BTreeMap<String, BTreeMap<String, (u64, u64)>>,
    /// account -> the number of the latest drain request.
    drain_requests: BTreeMap<String, u64>,
    drain_delay: Duration,
    sync_delay: Duration,
    /// The armed holds, in arm order.
    holds: Vec<Hold>,
    /// How long one second of a hold lasts; a test shortens it.
    hold_second: Duration,
    /// account -> its outbox.
    outbox: BTreeMap<String, FixtureOutbox>,
    /// The next outbox row id, across accounts, as one store sequence would.
    next_outbox_row: i64,
    /// What the next send comes to.
    send_next: Option<SendSimulation>,
    /// The fixture's `email.send_hold_secs`; 0 arms no hold.
    send_hold_secs: u64,
    /// The sends waiting out their hold, by operation id.
    held_sends: BTreeMap<String, SendWork>,
    send_delay: Duration,
    /// account -> its invitation rows, unsorted.
    calendar: BTreeMap<String, Vec<AgendaEvent>>,
    /// row id -> the `invite.ics` `message.ics` answers for it.
    ics: BTreeMap<i64, String>,
    /// row id -> the event of an email no agenda row stands for (the
    /// versions `invite_update` and `invite_cancel` deliver).
    invites: BTreeMap<i64, EventFrontmatter>,
    /// The server calendars `calendar.list` answers, visibility included.
    server_calendars: Vec<CalendarInfo>,
    /// The events `calendar.view` answers, in start order.
    server_events: Vec<CalendarEvent>,
    /// The series the server holds, each master with its rule.
    server_series: Vec<SeriesSeed>,
    /// (account, event id) -> the method and the result of the cancel or
    /// delete that took the event off the server, as the daemon's
    /// `calendar_removed_events`: a repeat of that call settles with it.
    removed_events: BTreeMap<(String, String), (String, Value)>,
    /// The reminders `calendar.reminders` answers (`reminder` fires one).
    reminders: Vec<CalendarReminder>,
    /// (account, row id) -> the server event `message.invite` names.
    invite_events: BTreeMap<(String, i64), String>,
    /// The next RSVP or `event.respond` fails (`rsvp_fail`).
    rsvp_fail: bool,
    rsvp_delay: Duration,
    /// account -> its contact index, ranked, each row as `contact.search`
    /// carries it.
    contacts: BTreeMap<String, Vec<Value>>,
    /// The next rebuild is refused by the cache guard (`rebuild_refused`).
    rebuild_refused: bool,
    rebuild_delay: Duration,
    /// The effective configuration `config.get` answers (`config.json`).
    config: Value,
    /// `config.get`'s `state`: `ok`, `absent` or `invalid`.
    config_state: String,
    /// `config.get`'s `revision`, which every accepted reload moves.
    config_revision: u64,
    /// Every `config.set_password`, its value redacted, oldest first.
    password_writes: Vec<Value>,
    /// The sign-ins waiting for `oauth_approve` or `oauth_deny`, by
    /// operation id: the account, and whether it is a candidate's, whose
    /// token is staged.
    oauth_logins: BTreeMap<String, (String, bool)>,
    /// The candidates whose approved sign-in is staged, until the write
    /// that promotes it.
    staged_sign_ins: BTreeSet<String>,
    /// How long a sign-in takes to report its device code.
    device_code_delay: Duration,
}

impl State {
    fn instance_id(&self) -> String {
        format!("fixture-instance-{}", self.instance)
    }

    fn row(&self, account: &str, row_id: i64) -> Option<(&str, &Value)> {
        self.messages
            .get(account)?
            .iter()
            .find_map(|(mailbox, rows)| {
                rows.iter()
                    .find(|r| r["id"].as_i64() == Some(row_id))
                    .map(|r| (mailbox.as_str(), r))
            })
    }

    /// The drafts that join a conversation, from the last rescan: the
    /// canned thread's draft while it is there and not sent.
    fn conversation_drafts(&self, account: &str) -> Vec<conversations::DraftMember> {
        let (canned_account, canned_id) = conversations::CANNED_DRAFT;
        if account != canned_account {
            return Vec::new();
        }
        self.drafts
            .get(account)
            .into_iter()
            .flat_map(|l| l.drafts.iter())
            .filter(|d| d.id == canned_id && d.status != "sent")
            .map(|d| conversations::DraftMember {
                id: d.id.clone(),
                date: d.date.clone().unwrap_or_default(),
                thread_id: conversations::CANNED_THREAD.to_string(),
                path: d.path.clone(),
            })
            .collect()
    }

    fn mailbox_rows(&self, account: &str) -> Vec<Value> {
        let seeds = self.bootstrap["snapshot"]["mailboxes"][account]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let drafts = self
            .drafts
            .get(account)
            .map_or(0, |d| d.drafts.len() as u64);
        seeds
            .into_iter()
            .map(|mut seed| {
                let slug = seed["slug"].as_str().unwrap_or_default().to_string();
                let (total, unread) = if slug == "drafts" {
                    (drafts, 0)
                } else {
                    let rows = self
                        .messages
                        .get(account)
                        .and_then(|m| m.get(&slug))
                        .map_or(&[][..], Vec::as_slice);
                    let unread = rows.iter().filter(|r| r["flags"]["seen"] != true).count();
                    (rows.len() as u64, unread as u64)
                };
                seed["total"] = json!(total);
                seed["unread"] = json!(unread);
                seed["badge"] = json!(total);
                seed
            })
            .collect()
    }

    fn bootstrap(&self) -> Value {
        let mut b = self.bootstrap.clone();
        b["instance_id"] = json!(self.instance_id());
        b["revision"] = json!(self.revision);
        b["connection"] = json!(CONNECTION);
        let accounts: Vec<String> = self.messages.keys().cloned().collect();
        for account in accounts {
            b["snapshot"]["mailboxes"][&account] = Value::Array(self.mailbox_rows(&account));
        }
        b["snapshot"]["holds"] = json!(self.hold_listing(None).holds);
        for (account, outbox) in &self.outbox {
            let counts = outbox.counts();
            b["snapshot"]["outbox"][account] =
                json!({"queued": counts.open, "failed": counts.failed});
        }
        for (account, listing) in &self.drafts {
            let mut rows: Vec<Value> = listing.drafts.iter().map(snapshot_row).collect();
            rows.extend(listing.skipped.iter().map(|skip| {
                json!({
                    "id": stem_of(&skip.path), "path": skip.path, "to": null, "subject": "",
                    "status": "invalid", "valid": false, "ready": false
                })
            }));
            b["snapshot"]["drafts"][account] = Value::Array(rows);
        }
        b
    }

    /// The store counts of every mailbox of `account`, Drafts aside.
    fn counts(&self, account: &str) -> BTreeMap<String, (u64, u64)> {
        self.messages
            .get(account)
            .map(|boxes| {
                boxes
                    .iter()
                    .map(|(mailbox, rows)| {
                        let unread = rows.iter().filter(|r| r["flags"]["seen"] != true).count();
                        (mailbox.clone(), (rows.len() as u64, unread as u64))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Where `row_id` sits in `account`: its mailbox and its index there.
    fn locate(&self, account: &str, row_id: i64) -> Option<(String, usize)> {
        self.messages
            .get(account)?
            .iter()
            .find_map(|(mailbox, rows)| {
                rows.iter()
                    .position(|r| r["id"].as_i64() == Some(row_id))
                    .map(|i| (mailbox.clone(), i))
            })
    }

    /// A hold as a client reads it now.
    fn hold_at(&self, hold: &Hold, now: Instant) -> HoldStatus {
        HoldStatus {
            remaining_secs: remaining(hold.deadline, now, self.hold_second),
            ..hold.status.clone()
        }
    }

    fn hold_listing(&self, account: Option<&str>) -> HoldListing {
        let now = Instant::now();
        HoldListing {
            holds: self
                .holds
                .iter()
                .filter(|h| account.is_none_or(|a| h.status.account == a))
                .map(|h| self.hold_at(h, now))
                .collect(),
        }
    }

    /// Take the hold `id` names out of the table, its window emptied.
    fn take_hold(&mut self, id: &str) -> Option<HoldStatus> {
        let at = self
            .holds
            .iter()
            .position(|h| h.status.operation_id == id)?;
        let hold = self.holds.remove(at);
        Some(HoldStatus {
            remaining_secs: 0,
            ..hold.status
        })
    }

    /// Arm one hold `secs` long and answer its status.
    fn arm_hold(&mut self, mut status: HoldStatus, secs: u64) -> HoldStatus {
        let second = self.hold_second;
        status.hold_secs = status.hold_secs.max(secs);
        status.remaining_secs = secs;
        status.fires_at = rfc3339_in(Duration::from_secs(secs));
        self.holds.push(Hold {
            status: status.clone(),
            deadline: Instant::now() + second * secs as u32,
        });
        status
    }

    fn next_operation_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_op);
        self.next_op += 1;
        id
    }

    /// `account` known and its store ready, the daemon's `ready_account`:
    /// unknown is `-32005`, a `blocked` store `-32006`.
    fn account_ready(&self, method: &str, account: &str) -> Result<()> {
        self.account_known(method, account)?;
        let state = self.accounts["accounts"]
            .as_array()
            .and_then(|all| all.iter().find(|a| a["name"] == account))
            .and_then(|a| a["state"].as_str())
            .unwrap_or("ready");
        if state == "ready" {
            return Ok(());
        }
        Err(refused(
            method,
            -32006,
            &format!(
                "{account} has no local store to read yet; run `{}`",
                mp_core::mp_command::here(&["sync", "-A", account])
            ),
        ))
    }

    /// `event.update`, `event.cancel` or `event.delete` of `account`'s server
    /// event `id` in the call's `scope`, refused in the daemon's words, else
    /// made on the server calendar at once; the result the operation settles
    /// with. An occurrence's id needs its scope: `occurrence` writes to it
    /// alone (an update making it an exception), `series` to its master,
    /// whose update reaches the occurrences not changed apart and whose
    /// cancel or delete takes every occurrence.
    fn change_server_event(
        &mut self,
        method: &str,
        account: &str,
        id: &str,
        params: &Value,
    ) -> Result<Value> {
        use mp_core::calendar_write::EventScope;
        let refusal = |message: String| refused(method, -32602, &message);
        let scope = params["scope"]
            .as_str()
            .map(EventScope::from_word)
            .transpose()
            .map_err(refusal)?;
        let held = self.server_event(method, account, id).ok();
        let named = match held {
            Some(event) => event,
            None => self
                .series_master(account, id)
                .ok_or_else(|| refusal(format!("{account} has no event {id}")))?,
        };
        let instance = matches!(named.kind.as_str(), "occurrence" | "exception")
            || named.series_master_id.is_some();
        let (event, scope) = if named.kind == "series-master" {
            if scope == Some(EventScope::Occurrence) {
                return Err(refusal(format!(
                    "{} is a whole series; the occurrence scope names one of its occurrences",
                    named.summary
                )));
            }
            (named, Some(EventScope::Series))
        } else if instance {
            match scope {
                None => {
                    return Err(refusal(format!(
                        "{} is one occurrence of a series: name the scope, occurrence or series",
                        named.summary
                    )))
                }
                Some(EventScope::Occurrence) => (named, scope),
                Some(EventScope::Series) => {
                    let master = named
                        .series_master_id
                        .as_deref()
                        .and_then(|master| self.series_master(account, master))
                        .ok_or_else(|| {
                            refusal(format!(
                                "mp has not read the series of {} yet; try again after the \
                                 next sync",
                                named.summary
                            ))
                        })?;
                    (master, scope)
                }
            }
        } else {
            match scope {
                None => (named, None),
                Some(EventScope::Occurrence) => {
                    return Err(refusal(format!(
                        "{} is not an occurrence of a series",
                        named.summary
                    )))
                }
                Some(EventScope::Series) => {
                    return Err(refusal(format!(
                        "{} is not part of a series",
                        named.summary
                    )))
                }
            }
        };
        let series = scope == Some(EventScope::Series);
        let master_id = event.id.clone();
        // An invitation mail's change goes out by mail, whatever its
        // calendar allows.
        let imip = id.starts_with(IMIP_EVENT_PREFIX);
        let calendar = self
            .server_calendars
            .iter()
            .find(|c| c.account == account && c.id == event.calendar)
            .cloned()
            .ok_or_else(|| refusal(format!("{account} has no calendar for {id}")))?;
        if !calendar.can_edit && !imip {
            return Err(refusal(format!(
                "The calendar {} of {account} is read-only",
                calendar.name
            )));
        }
        let mut result = match method {
            "event.update" => {
                let fields: mp_protocol::calendar::EventPatchParams =
                    serde_json::from_value(params["fields"].clone())
                        .map_err(|e| refusal(format!("event.update: {e}")))?;
                let carried = [
                    "summary",
                    "start",
                    "end",
                    "duration",
                    "zone",
                    "all_day",
                    "location",
                    "body",
                    "attendees",
                ];
                let unsent: Vec<&str> = params["fields"]
                    .as_object()
                    .map(|f| f.keys().map(String::as_str).collect())
                    .unwrap_or_default();
                let unsent: Vec<&str> = unsent
                    .into_iter()
                    .filter(|key| imip && !carried.contains(key))
                    .collect();
                if !unsent.is_empty() {
                    return Err(refusal(format!(
                        "{}: an invitation mail carries its summary, time, location, \
                         description and attendees, not {}",
                        event.summary,
                        unsent.join(", ")
                    )));
                }
                if fields.recurrence.is_some() && !series {
                    return Err(refusal(match scope {
                        Some(_) => "An occurrence repeats by its series' rule; change the rule \
                                    in the series scope"
                            .to_string(),
                        None => format!(
                            "{} does not repeat, and mp cannot turn it into a series; create \
                             a recurring event instead",
                            event.summary
                        ),
                    }));
                }
                let berlin = mp_core::calendar_model::parse_zone("Europe/Berlin")
                    .ok_or_else(|| refused(method, -32603, "no Europe/Berlin zone"))?;
                let model =
                    model_event(&event).map_err(|e| refused(method, -32603, &format!("{e:#}")))?;
                let patch = mp_core::calendar_write::resolve_patch(&fields, &model, berlin)
                    .map_err(refusal)?;
                if patch.is_empty() {
                    return Err(refusal(
                        "Nothing to change: name at least one field of the event".into(),
                    ));
                }
                let own = mp_core::calendar_write::EventPatch {
                    reminder: patch.reminder,
                    show_as: patch.show_as,
                    ..Default::default()
                };
                if !event.is_organizer && own != patch {
                    return Err(refusal(ORGANIZER_ONLY_REFUSAL.into()));
                }
                if patch.online_meeting == Some(false) && event.is_online_meeting {
                    return Err(refusal(format!(
                        "{} stays a Teams meeting: the server keeps its link once it \
                         exists",
                        event.summary
                    )));
                }
                if patch.body.is_some() && event.is_online_meeting {
                    return Err(refusal(format!(
                        "The description of {} cannot be changed from mp yet: the \
                         server would drop its Teams join details; change it in Outlook",
                        event.summary
                    )));
                }
                let mut changed = patched_event(&event, &patch)
                    .map_err(|e| refused(method, -32603, &format!("{e:#}")))?;
                if series {
                    // The fixture keeps the occurrences' times: only the
                    // details reach the ones not changed apart.
                    let reach = mp_core::calendar_write::EventPatch {
                        time: None,
                        zone: None,
                        recurrence: None,
                        ..patch.clone()
                    };
                    for occurrence in self.server_events.iter_mut().filter(|e| {
                        e.account == account
                            && e.series_master_id.as_deref() == Some(master_id.as_str())
                            && e.kind == "occurrence"
                    }) {
                        if let Ok(reached) = patched_event(occurrence, &reach) {
                            *occurrence = reached;
                        }
                    }
                    if let Some(seed) = self
                        .server_series
                        .iter_mut()
                        .find(|seed| seed.master.account == account && seed.master.id == master_id)
                    {
                        seed.master = changed.clone();
                        if let Some(rule) = &fields.recurrence {
                            seed.recurrence = Some(rule.clone());
                        }
                    }
                } else {
                    if changed.kind == "occurrence" {
                        changed.kind = "exception".into();
                    }
                    if let Some(slot) = self
                        .server_events
                        .iter_mut()
                        .find(|e| e.account == account && e.id == event.id)
                    {
                        *slot = changed.clone();
                    }
                }
                let mut result = json!({"account": account, "event": changed});
                if imip {
                    let recipients: Vec<String> =
                        changed.attendees.iter().map(|a| a.email.clone()).collect();
                    imip_reached(&recipients).fill(&mut result);
                }
                result
            }
            "event.cancel" => {
                if !event.is_organizer {
                    return Err(refusal(format!(
                        "Only the organizer can cancel {}; decline it instead",
                        event.summary
                    )));
                }
                if event.attendees.is_empty() {
                    return Err(refusal(format!(
                        "{} invites nobody, so there is nobody to tell; delete it \
                         instead",
                        event.summary
                    )));
                }
                if imip {
                    // An invitation mail stays on the agenda, tombstoned.
                    if let Some(mail) = self
                        .server_events
                        .iter_mut()
                        .find(|e| e.account == account && e.id == event.id)
                    {
                        mail.cancelled = true;
                    }
                } else {
                    self.take_off(account, &event.id, series);
                }
                let recipients: Vec<String> =
                    event.attendees.iter().map(|a| a.email.clone()).collect();
                if imip {
                    let reached = imip_reached(&recipients);
                    let mut result =
                        json!({"account": account, "event": id, "notified": reached.told});
                    reached.fill(&mut result);
                    result
                } else {
                    json!({"account": account, "event": id, "notified": recipients})
                }
            }
            _ => {
                let meeting = !event.attendees.is_empty();
                if !event.cancelled && event.is_organizer && meeting {
                    return Err(refusal(format!(
                        "{} is a meeting with attendees; cancel it to tell them",
                        event.summary
                    )));
                }
                if !event.cancelled && !event.is_organizer && (event.organizer.is_some() || meeting)
                {
                    return Err(refusal(format!(
                        "{} is a meeting you were invited to; decline it to tell the \
                         organizer",
                        event.summary
                    )));
                }
                self.take_off(account, &event.id, series);
                json!({"account": account, "event": id})
            }
        };
        if let Some(scope) = scope {
            result["scope"] = json!(scope.as_str());
        }
        Ok(result)
    }

    /// Take `account`'s event `id` off the server: with `series`, the
    /// master `id` and every occurrence of it.
    fn take_off(&mut self, account: &str, id: &str, series: bool) {
        if series {
            self.server_series
                .retain(|seed| !(seed.master.account == account && seed.master.id == id));
            self.server_events
                .retain(|e| !(e.account == account && e.series_master_id.as_deref() == Some(id)));
        } else {
            self.server_events
                .retain(|e| !(e.account == account && e.id == id));
        }
    }

    /// The master of `account`'s series `id`, when the server holds it.
    fn series_master(&self, account: &str, id: &str) -> Option<CalendarEvent> {
        self.server_series
            .iter()
            .find(|seed| seed.master.account == account && seed.master.id == id)
            .map(|seed| seed.master.clone())
    }

    /// `event.get`: a server event or a series master, with the series of
    /// an occurrence and of a master.
    fn event_get(&self, method: &str, account: &str, id: &str) -> Result<Value> {
        let event = match self.server_event(method, account, id) {
            Ok(event) => event,
            Err(refusal) => self.series_master(account, id).ok_or(refusal)?,
        };
        let master_id = match (&event.series_master_id, event.kind.as_str()) {
            (Some(master), _) => Some(master.clone()),
            (None, "series-master") => Some(event.id.clone()),
            _ => None,
        };
        let series = master_id.map(|master_id| {
            let seed = self
                .server_series
                .iter()
                .find(|seed| seed.master.account == account && seed.master.id == master_id);
            CalendarSeries {
                master_id,
                summary: seed.map(|seed| seed.master.summary.clone()),
                recurrence: seed.and_then(|seed| seed.recurrence.clone()),
            }
        });
        let mut answer = json!({"account": account, "event": event});
        if let Some(series) = series {
            answer["series"] = serde_json::to_value(series)?;
        }
        Ok(answer)
    }

    /// The server event `id` of `account`, what `event.respond` answers; an
    /// unknown one is refused as the daemon does, `-32602`.
    fn server_event(&self, method: &str, account: &str, id: &str) -> Result<CalendarEvent> {
        self.server_events
            .iter()
            .find(|e| e.account == account && e.id == id)
            .cloned()
            .ok_or_else(|| refused(method, -32602, &format!("{account} has no event {id}")))
    }

    /// `account.list`'s `backend` of `account`: `imap` or `graph`.
    fn backend(&self, account: &str) -> &str {
        self.accounts["accounts"]
            .as_array()
            .and_then(|all| all.iter().find(|a| a["name"] == account))
            .and_then(|a| a["backend"].as_str())
            .unwrap_or("imap")
    }

    /// Whether `account` holds row `row_id`: a stored email, or an agenda
    /// row whose email the fixture does not list.
    fn holds_row(&self, account: &str, row_id: i64) -> bool {
        self.row(account, row_id).is_some()
            || self
                .calendar
                .get(account)
                .is_some_and(|events| events.iter().any(|e| e.row_id == row_id))
    }

    /// The event row `row_id` of `account` carries, what `message.invite`
    /// answers: its agenda row's, else the version an email delivered.
    fn invite_event(&self, account: &str, row_id: i64) -> Option<EventFrontmatter> {
        self.calendar
            .get(account)
            .and_then(|events| events.iter().find(|e| e.row_id == row_id))
            .map(|e| e.event.clone())
            .or_else(|| {
                self.row(account, row_id)
                    .and_then(|_| self.invites.get(&row_id).cloned())
            })
    }

    fn account_known(&self, method: &str, account: &str) -> Result<()> {
        if self.messages.contains_key(account) {
            Ok(())
        } else {
            Err(refused(
                method,
                -32005,
                &format!("account_unknown: {account}"),
            ))
        }
    }

    /// A mailbox a move may land in, by slug or label, the way the daemon's
    /// `resolve_mailbox` resolves one: never Drafts.
    fn destination(&self, method: &str, account: &str, wanted: &str) -> Result<String> {
        let rows = self.mailbox_rows(account);
        let candidates: Vec<(&str, &str)> = rows
            .iter()
            .filter_map(|r| Some((r["slug"].as_str()?, r["label"].as_str()?)))
            .filter(|(slug, _)| *slug != "drafts")
            .collect();
        if let Some((slug, _)) = candidates.iter().find(|(slug, label)| {
            wanted.eq_ignore_ascii_case(slug) || wanted.eq_ignore_ascii_case(label)
        }) {
            return Ok((*slug).to_string());
        }
        let known: Vec<&str> = candidates.iter().map(|(slug, _)| *slug).collect();
        Err(refused(
            method,
            -32602,
            &format!(
                "'{wanted}' is not a mailbox of {account} (known: {})",
                known.join(", ")
            ),
        ))
    }

    /// One of the five message mutations: the row change, journaled, and the
    /// answer the daemon's `mutate` gives.
    fn mutate(&mut self, method: &str, params: &Value) -> Result<Value> {
        let account = param_str(method, params, "account")?.to_string();
        self.account_known(method, &account)?;
        let destination = match method {
            "message.archive" => Some(ARCHIVE_MAILBOX.to_string()),
            "message.move" => {
                let wanted = param_str(method, params, "destination")?;
                Some(self.destination(method, &account, wanted)?)
            }
            _ => None,
        };
        let state_param = match method {
            "message.set_read" => Some("read"),
            "message.set_flag" => Some("flagged"),
            _ => None,
        };
        let new_state = match state_param {
            Some(name) => Some(params[name].as_bool().ok_or_else(|| {
                refused(
                    method,
                    -32602,
                    &format!(
                        "{name} is a required boolean: the state to set, not the state to toggle"
                    ),
                )
            })?),
            None => None,
        };
        if !matches!(
            params.get("settle"),
            None | Some(Value::Null | Value::Bool(_))
        ) {
            return Err(refused(method, -32602, "settle is a boolean"));
        }
        let row_id = match params.get("row_id") {
            None | Some(Value::Null) => {
                return Err(refused(
                    method,
                    -32602,
                    "a message is addressed by id, by row_id or by selector; send exactly one",
                ))
            }
            Some(v) => v.as_i64().ok_or_else(|| {
                refused(
                    method,
                    -32602,
                    "row_id is a messages.id, which is an integer",
                )
            })?,
        };
        let Some((mailbox, index)) = self.locate(&account, row_id) else {
            return Err(refused(
                method,
                -32602,
                &format!("{account} holds no message with row id {row_id}"),
            ));
        };
        // The daemon refuses a move into the mailbox the row is already in
        // (PERSO-235), which the picker over search results can offer.
        if method == "message.move" && destination.as_deref() == Some(mailbox.as_str()) {
            let selector = self.messages[&account][&mailbox][index]["selector"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            return Err(refused(
                method,
                -32602,
                &format!("{selector} is already in {mailbox}"),
            ));
        }
        let boxes = self
            .messages
            .get_mut(&account)
            .expect("the account was checked");
        let rows = boxes.get_mut(&mailbox).expect("the row was located");
        let before = rows[index].clone();
        let message_id = before["message_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let mut answer = json!({
            "account": account,
            "id": format!("{mailbox}/{}", before["uid"]),
            "selector": before["selector"],
            "mailbox": mailbox,
        });
        match (method, destination, new_state) {
            (_, Some(destination), _) => {
                let mut row = rows.remove(index);
                // The row's own selector and `moved_to`'s are one, the bare
                // Message-ID, as the daemon answers (PERSO-210).
                let selector =
                    Selector::new(&account, &destination, message_key(&message_id)).to_string();
                row["selector"] = json!(selector);
                let target = boxes.entry(destination.clone()).or_default();
                let at = target
                    .iter()
                    .position(|r| r["date_sort"].as_str() < row["date_sort"].as_str())
                    .unwrap_or(target.len());
                target.insert(at, row);
                answer["moved_to"] = json!({"mailbox": destination, "selector": selector});
            }
            ("message.delete", None, _) => {
                rows.remove(index);
            }
            (_, None, Some(value)) => {
                let (flag, key) = if method == "message.set_read" {
                    ("seen", "read")
                } else {
                    ("flagged", "flagged")
                };
                rows[index]["flags"][flag] = json!(value);
                answer[key] = json!(value);
            }
            _ => return Err(refused(method, -32601, "method not found")),
        }
        self.journal.push(Journaled {
            account,
            mailbox,
            index,
            row: before,
        });
        Ok(answer)
    }

    /// Put the last `n` journaled rows back, newest first, and answer how
    /// many each account got back.
    fn roll_back(&mut self, n: usize) -> BTreeMap<String, u64> {
        let from = self.journal.len().saturating_sub(n);
        let undone: Vec<Journaled> = self.journal.drain(from..).rev().collect();
        let mut failed = BTreeMap::new();
        for entry in undone {
            let id = entry.row["id"].as_i64();
            if let Some(boxes) = self.messages.get_mut(&entry.account) {
                for rows in boxes.values_mut() {
                    rows.retain(|r| r["id"].as_i64() != id);
                }
                let rows = boxes.entry(entry.mailbox).or_default();
                let at = entry.index.min(rows.len());
                rows.insert(at, entry.row);
            }
            *failed.entry(entry.account).or_insert(0) += 1;
        }
        failed
    }

    /// The counts invalidations a drain of `account` owes: one per mailbox
    /// whose counts differ from what clients were last told.
    fn moved_counts(&mut self, account: &str) -> Vec<Value> {
        let fresh = self.counts(account);
        let told = self.published.entry(account.to_string()).or_default();
        let mut out = Vec::new();
        for (mailbox, pair) in fresh {
            if told.get(&mailbox) == Some(&pair) {
                continue;
            }
            told.insert(mailbox.clone(), pair);
            out.push(json!({
                "resource": format!("mailbox:{account}/{mailbox}"),
                "scope": {"query": "counts"}
            }));
        }
        out
    }
}

/// What a draft method answers and the watcher events it owes.
type Answered = (Value, Vec<(&'static str, Value)>);

/// The signatures: `signature.list` and the pseudo-methods the Rust layer
/// answers itself over a daemon, from `mp_core::signatures`. The contents
/// live in memory (`signatures.json`'s shape) and every change is mirrored
/// to `<root>/signatures/<name>.md`, so an Edit opens a real file; the
/// refusals are `mp_core::signatures`' sentences, as `-32602`.
impl State {
    fn signature_path(&self, name: &str) -> PathBuf {
        self.root.join(SIGNATURES_DIR).join(format!("{name}.md"))
    }

    fn signature_exists(&self, name: &str) -> bool {
        self.signatures["signatures"].get(name).is_some()
    }

    /// `signature.list`'s answer for `account`: every name, sorted, and the
    /// account's default.
    fn signature_listing(&self, account: &str) -> Value {
        let mut names: Vec<&String> = self.signatures["signatures"]
            .as_object()
            .map(|o| o.keys().collect())
            .unwrap_or_default();
        names.sort();
        json!({
            "account": account, "names": names,
            "default": self.signatures["defaults"][account]
        })
    }

    /// The name under `key`, or `mp_core::signatures::validate_name`'s refusal.
    fn signature_name<'a>(method: &str, params: &'a Value, key: &str) -> Result<&'a str> {
        let name = param_str(method, params, key)?;
        mp_core::signatures::validate_name(name)
            .map_err(|e| refused(method, -32602, &format!("{e:#}")))?;
        Ok(name)
    }

    /// `mp_core::signatures`' refusal of a name that names no signature.
    fn signature_known(&self, method: &str, name: &str) -> Result<()> {
        if self.signature_exists(name) {
            Ok(())
        } else {
            Err(refused(
                method,
                -32602,
                &format!("no signature named '{name}'"),
            ))
        }
    }

    /// Write `name`'s content to its file.
    fn mirror_signature(&self, name: &str) -> Result<PathBuf> {
        let path = self.signature_path(name);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let content = self.signatures["signatures"][name]
            .as_str()
            .unwrap_or_default();
        fs::write(&path, content).with_context(|| format!("writing {}", path.display()))?;
        Ok(path)
    }

    /// The watcher's `signature.changed` for the file of `name`.
    fn signature_changed(&self, name: &str) -> (&'static str, Value) {
        (
            KIND_SIGNATURE_CHANGED,
            json!({"name": name, "path": self.signature_path(name).display().to_string()}),
        )
    }

    /// The watcher's `signature.removed` for the file of `name`.
    fn signature_removed(name: &str) -> (&'static str, Value) {
        (KIND_SIGNATURE_REMOVED, json!({"name": name}))
    }

    /// Point every account default that named `old` at `new`, or clear it,
    /// as `mp_core::signatures`' rename and delete do.
    fn retarget_signature_defaults(&mut self, old: &str, new: Option<&str>) {
        let Some(defaults) = self.signatures["defaults"].as_object_mut() else {
            return;
        };
        let accounts: Vec<String> = defaults
            .iter()
            .filter(|(_, v)| v.as_str() == Some(old))
            .map(|(k, _)| k.clone())
            .collect();
        for account in accounts {
            match new {
                Some(new) => defaults.insert(account, json!(new)),
                None => defaults.remove(&account),
            };
        }
    }

    fn signature_method(&mut self, method: &str, params: &Value) -> Result<Answered> {
        match method {
            "signature.list" => {
                let account = param_str(method, params, "account")?;
                self.account_known(method, account)?;
                Ok((self.signature_listing(account), Vec::new()))
            }
            "signature.read" => {
                let name = Self::signature_name(method, params, "name")?;
                self.signature_known(method, name)?;
                let answer = json!({
                    "name": name,
                    "path": self.signature_path(name).display().to_string(),
                    "content": self.signatures["signatures"][name],
                });
                Ok((answer, Vec::new()))
            }
            "signature.create" => {
                let name = Self::signature_name(method, params, "name")?;
                if self.signature_exists(name) {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("a signature named '{name}' already exists"),
                    ));
                }
                if !self.signatures["signatures"].is_object() {
                    self.signatures["signatures"] = json!({});
                }
                self.signatures["signatures"][name] = json!("");
                let path = self.mirror_signature(name)?;
                let answer =
                    json!({"name": name, "path": path.display().to_string(), "content": ""});
                Ok((answer, vec![self.signature_changed(name)]))
            }
            "signature.rename" => {
                let account = param_str(method, params, "account")?;
                self.account_known(method, account)?;
                let old = Self::signature_name(method, params, "old")?;
                let new = Self::signature_name(method, params, "new")?;
                if old == new {
                    return Ok((self.signature_listing(account), Vec::new()));
                }
                self.signature_known(method, old)?;
                if self.signature_exists(new) {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("a signature named '{new}' already exists"),
                    ));
                }
                let content = self.signatures["signatures"]
                    .as_object_mut()
                    .and_then(|o| o.remove(old))
                    .unwrap_or_default();
                self.signatures["signatures"][new] = content;
                fs::rename(self.signature_path(old), self.signature_path(new))
                    .or_else(|_| self.mirror_signature(new).map(|_| ()))?;
                self.retarget_signature_defaults(old, Some(new));
                Ok((
                    self.signature_listing(account),
                    vec![Self::signature_removed(old), self.signature_changed(new)],
                ))
            }
            "signature.delete" => {
                let account = param_str(method, params, "account")?;
                self.account_known(method, account)?;
                let name = Self::signature_name(method, params, "name")?;
                self.signature_known(method, name)?;
                if let Some(o) = self.signatures["signatures"].as_object_mut() {
                    o.remove(name);
                }
                let _ = fs::remove_file(self.signature_path(name));
                self.retarget_signature_defaults(name, None);
                Ok((
                    self.signature_listing(account),
                    vec![Self::signature_removed(name)],
                ))
            }
            "signature.set_default" => {
                let account = param_str(method, params, "account")?;
                self.account_known(method, account)?;
                match &params["name"] {
                    Value::Null => {
                        if let Some(d) = self.signatures["defaults"].as_object_mut() {
                            d.remove(account);
                        }
                    }
                    _ => {
                        let name = Self::signature_name(method, params, "name")?;
                        self.signature_known(method, name)?;
                        if !self.signatures["defaults"].is_object() {
                            self.signatures["defaults"] = json!({});
                        }
                        self.signatures["defaults"][account] = json!(name);
                    }
                }
                Ok((self.signature_listing(account), Vec::new()))
            }
            other => Err(refused(other, -32601, &format!("unknown method {other}"))),
        }
    }
}

/// The blocked senders (PERSO-261): the daemon's one list for every account,
/// kept in memory. No mailbox of `bootstrap.json` has the `junk` role, so
/// no fixture account has a Junk folder: a block moves nothing and names
/// each account in `skipped` with the daemon's sentence, in the snapshot's
/// account order, as `src/daemon/senders.rs` answers an account whose
/// catalogue resolves none. An entry is checked as the daemon checks it
/// ([`mp_core::blocklist::checked`]), against the configuration's own
/// addresses, so `@example.com` is refused for `me@example.com`.
impl State {
    /// The configuration's own addresses, each account's `default_from`.
    fn own_addresses(&self) -> Vec<String> {
        let accounts: Vec<mp_core::config::AccountConfig> = self.config["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["default_from"].as_str())
            .map(|from| mp_core::config::AccountConfig {
                default_from: from.to_string(),
                ..Default::default()
            })
            .collect();
        mp_core::blocklist::own_addresses(&accounts)
    }

    fn sender_method(&mut self, method: &str, params: &Value) -> Result<Answered> {
        let changed =
            |entries: &[String]| (KIND_SENDER_BLOCKLIST_CHANGED, json!({"entries": entries}));
        match method {
            "sender.list" => {
                only(method, params, &[])?;
                Ok((json!({"entries": self.blocked}), Vec::new()))
            }
            "sender.block" => {
                only(method, params, &["address", "move_existing"])?;
                let own = self.own_addresses();
                let entry =
                    mp_core::blocklist::checked(param_str(method, params, "address")?, &own)
                        .map_err(|why| refused(method, -32602, &why))?;
                let added = !self.blocked.contains(&entry);
                if added {
                    self.blocked.push(entry.clone());
                    self.blocked.sort();
                }
                let skipped: Vec<Value> = self.bootstrap["snapshot"]["accounts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|a| a["name"].as_str())
                    .map(|account| {
                        json!({
                            "account": account,
                            "reason": format!("{account} has no Junk folder; its Inbox keeps the sender's mail"),
                        })
                    })
                    .collect();
                let answer = json!({
                    "entry": entry, "added": added, "entries": self.blocked,
                    "moved": [], "skipped": skipped,
                });
                let events = if added {
                    vec![changed(&self.blocked)]
                } else {
                    Vec::new()
                };
                Ok((answer, events))
            }
            "sender.unblock" => {
                only(method, params, &["address"])?;
                let entry = param_str(method, params, "address")?.trim().to_lowercase();
                let removed = self.blocked.contains(&entry);
                self.blocked.retain(|e| *e != entry);
                let answer = json!({"entry": entry, "removed": removed, "entries": self.blocked});
                let events = if removed {
                    vec![changed(&self.blocked)]
                } else {
                    Vec::new()
                };
                Ok((answer, events))
            }
            other => Err(refused(other, -32601, &format!("unknown method {other}"))),
        }
    }
}

/// The rows and drafts the notes are on (PERSO-315): a selector names the
/// row of its account whose Message-ID is its key, preferring the copy in its
/// mailbox, or the draft of its account with that id.
struct NoteWorld<'a> {
    messages: &'a BTreeMap<String, BTreeMap<String, Vec<Value>>>,
    drafts: &'a BTreeMap<String, DraftListing>,
}

impl NoteWorld<'_> {
    /// The row of `account` whose Message-ID is `key`, the copy in
    /// `mailbox` first.
    fn message(&self, account: &str, mailbox: Option<&str>, key: &str) -> Option<&Value> {
        let boxes = self.messages.get(account)?;
        let bare = |r: &&Value| {
            r["message_id"]
                .as_str()
                .is_some_and(|m| m.trim_start_matches('<').trim_end_matches('>') == key)
        };
        mailbox
            .and_then(|m| boxes.get(m))
            .and_then(|rows| rows.iter().find(bare))
            .or_else(|| boxes.values().flat_map(|rows| rows.iter()).find(bare))
    }

    fn draft(&self, account: &str, id: &str) -> Option<&DraftEntry> {
        self.drafts.get(account)?.drafts.iter().find(|d| d.id == id)
    }
}

impl notes::World for NoteWorld<'_> {
    fn target(
        &self,
        account: Option<&str>,
        selector: &str,
    ) -> Result<notes::Target, notes::Refusal> {
        let mailbox = selector
            .strip_prefix("mp://")
            .unwrap_or(selector)
            .split('/')
            .nth(if selector.starts_with("mp://") { 1 } else { 0 });
        match notes::key_of(selector, account)? {
            notes::Key::Message {
                account,
                message_id,
            } => {
                let row = self
                    .message(&account, mailbox, &message_id)
                    .ok_or_else(|| (-32602, format!("no message matches {selector}")))?;
                let field = |k: &str| row[k].as_str().unwrap_or_default().to_string();
                Ok(notes::Target {
                    selector: field("selector"),
                    account,
                    message_id: Some(message_id),
                    draft_id: None,
                    from: field("from"),
                    to: field("to"),
                    subject: field("subject"),
                })
            }
            notes::Key::Draft { account, id } => {
                let d = self
                    .draft(&account, &id)
                    .ok_or_else(|| (-32602, format!("no draft matches {selector}")))?;
                Ok(notes::Target {
                    selector: d.selector.clone(),
                    message_id: None,
                    draft_id: Some(id),
                    from: FIXTURE_FROM.to_string(),
                    to: d.to.clone().unwrap_or_default(),
                    subject: d.subject.clone().unwrap_or_default(),
                    account,
                })
            }
        }
    }

    fn locate(&self, note: &mp_protocol::note::Note) -> Option<String> {
        let hinted = note.selector.as_deref().and_then(|s| {
            s.strip_prefix("mp://")
                .and_then(|rest| rest.split('/').nth(1))
        });
        match (&note.message_id, &note.draft_id) {
            (Some(m), _) => self
                .message(&note.account, hinted, m)
                .and_then(|r| r["selector"].as_str())
                .map(str::to_string),
            (None, Some(id)) => self.draft(&note.account, id).map(|d| d.selector.clone()),
            (None, None) => None,
        }
    }

    fn knows(&self, account: &str) -> bool {
        self.messages.contains_key(account)
    }
}

/// The notes on mail (PERSO-315), kept in memory: every write publishes
/// `note.changed` with the whole list, and a listing row carries the state of
/// the note on its message or draft.
impl State {
    fn note_method(&mut self, method: &str, params: &Value) -> Result<Answered> {
        let world = NoteWorld {
            messages: &self.messages,
            drafts: &self.drafts,
        };
        let (answer, changed) = self
            .notes
            .call(method, params, &world)
            .map_err(|(code, why)| refused(method, code, &why))?;
        let events = if changed {
            vec![(
                KIND_NOTE_CHANGED,
                json!({"notes": self.notes.listing(&world)}),
            )]
        } else {
            Vec::new()
        };
        Ok((answer, events))
    }

    /// `boxes` with each row's `note`, the state of the note on its message.
    fn noted(
        &self,
        account: &str,
        boxes: &BTreeMap<String, Vec<Value>>,
    ) -> BTreeMap<String, Vec<Value>> {
        boxes
            .iter()
            .map(|(mailbox, rows)| {
                let rows = rows
                    .iter()
                    .map(|row| {
                        let mut row = row.clone();
                        let id = row["message_id"].as_str();
                        if let Some(state) = self.notes.state_of(account, id, None) {
                            row["note"] = json!(state);
                        }
                        row
                    })
                    .collect();
                (mailbox.clone(), rows)
            })
            .collect()
    }
}

/// The configuration's accounts: what `config.add_account` and
/// `config.init` add, and what `config_absent` takes away.
impl State {
    /// Whether `config.toml`'s effective configuration names `account`.
    fn configured(&self, account: &str) -> Option<&Value> {
        self.config["accounts"]
            .as_array()
            .and_then(|all| all.iter().find(|a| a["name"] == account))
    }

    /// Start serving the wizard's `account`, as the daemon's swap does: a
    /// ready account with Inbox, Archive and Sent, empty, in every answer
    /// that lists accounts; answers its name.
    fn configure_account(&mut self, account: &Value) -> String {
        let name = account["name"].as_str().unwrap_or_default().to_string();
        let auth = account["auth_method"].as_str().unwrap_or("password");
        let first = self.accounts["accounts"]
            .as_array()
            .is_none_or(Vec::is_empty);
        let backend = if auth == "graph" { "graph" } else { "imap" };
        let row = json!({
            "name": name,
            "default": first,
            "backend": backend,
            "state": "ready",
            "calendar_only": false,
        });
        if let Some(list) = self.accounts["accounts"].as_array_mut() {
            list.push(row);
        } else {
            self.accounts = json!({"accounts": [row]});
        }
        let snapshot = &mut self.bootstrap["snapshot"];
        if let Some(list) = snapshot["accounts"].as_array_mut() {
            list.push(json!({
                "name": name,
                "state": "ready",
                "sync_health": {"state": "ok", "reason": null, "at": "2026-07-02T09:14:03+02:00"},
            }));
        }
        snapshot["mailboxes"][&name] = ADDED_MAILBOXES
            .iter()
            .map(|(role, slug, label)| {
                json!({"role": role, "slug": slug, "label": label, "total": 0, "unread": 0, "badge": 0})
            })
            .collect();
        let boxes: BTreeMap<String, Vec<Value>> = ADDED_MAILBOXES
            .iter()
            .map(|(_, slug, _)| (slug.to_string(), Vec::new()))
            .collect();
        self.messages.insert(name.clone(), boxes);
        let counts = self.counts(&name);
        self.published.insert(name.clone(), counts);
        let effective = effective_account(account);
        if let Some(list) = self.config["accounts"].as_array_mut() {
            list.push(effective);
        } else {
            self.config["accounts"] = json!([effective]);
        }
        name
    }

    /// A daemon on an empty configuration directory: no account anywhere.
    fn forget_accounts(&mut self) {
        self.accounts = json!({"accounts": []});
        self.messages.clear();
        self.drafts.clear();
        self.outbox.clear();
        self.holds.clear();
        self.held_sends.clear();
        self.published.clear();
        self.oauth_logins.clear();
        self.staged_sign_ins.clear();
        self.config["accounts"] = json!([]);
        let snapshot = &mut self.bootstrap["snapshot"];
        snapshot["accounts"] = json!([]);
        snapshot["mailboxes"] = json!({});
        snapshot["drafts"] = json!({});
        snapshot["outbox"] = json!({});
        snapshot["holds"] = json!([]);
        snapshot["diagnostics"] = json!([]);
    }

    /// One swap that added `name`: the revision moves and `config.changed`
    /// says so; answers the swap.
    fn announce_added(&mut self, fixture: &Fixture, name: &str) -> Value {
        self.config_state = "ok".to_string();
        self.config_revision += 1;
        let swap = json!({"added": [name], "updated": [], "removed": []});
        let mut changed = swap.clone();
        changed["config_revision"] = json!(self.config_revision);
        fixture.emit_locked(self, "config.changed", changed);
        swap
    }
}

/// The account's `[[accounts]]` block, key for key what the daemon's
/// `account_block` writes from the same object (src/daemon/methods/config.rs).
/// A JSON string literal is a TOML basic string, so names with a quote or a
/// backslash in them still parse.
fn account_toml(account: &Value) -> String {
    let quote = |v: &str| serde_json::to_string(v).unwrap_or_else(|_| "\"\"".into());
    let strings = |object: &Value, fields: &[&str]| -> String {
        fields
            .iter()
            .filter_map(|f| object[*f].as_str().map(|v| format!("{f} = {}\n", quote(v))))
            .collect()
    };
    let mut out = format!(
        "\n[[accounts]]\nname = {}\n",
        quote(account["name"].as_str().unwrap_or_default())
    );
    out.push_str(&strings(
        account,
        &["default_from", "auth_method", "save_to_sent"],
    ));
    if account["oauth2"].is_object() {
        out.push_str("\n[accounts.oauth2]\n");
        out.push_str(&strings(&account["oauth2"], &["client_id", "tenant_id"]));
    }
    for table in ["smtp", "imap"] {
        let settings = &account[table];
        if !settings.is_object() {
            continue;
        }
        out.push_str(&format!("\n[accounts.{table}]\n"));
        out.push_str(&strings(settings, &["host", "username"]));
        for field in [
            "port",
            "fetch_concurrency",
            "body_fetch_deadline_secs",
            "sync_interval_secs",
        ] {
            if let Some(n) = settings[field].as_u64() {
                out.push_str(&format!("{field} = {n}\n"));
            }
        }
        if let Some(flag) = settings["accept_invalid_certs"].as_bool() {
            out.push_str(&format!("accept_invalid_certs = {flag}\n"));
        }
    }
    let mailboxes = &account["mailboxes"];
    if mailboxes.is_object() {
        let server = |v: &Value| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v["server"].as_str().map(str::to_string))
        };
        for role in ["inbox", "archive", "sent", "drafts", "trash", "junk"] {
            if let Some(name) = server(&mailboxes[role]) {
                out.push_str(&format!(
                    "\n[accounts.mailboxes.{role}]\nserver = {}\n",
                    quote(&name)
                ));
            }
        }
        for extra in mailboxes["extra"].as_array().into_iter().flatten() {
            if let Some(name) = server(extra) {
                out.push_str(&format!(
                    "\n[[accounts.mailboxes.extra]]\nserver = {}\n",
                    quote(&name)
                ));
            }
        }
        for rule in mailboxes["overrides"].as_array().into_iter().flatten() {
            if let (Some(pattern), Some(policy)) = (rule["match"].as_str(), rule["policy"].as_str())
            {
                out.push_str(&format!(
                    "\n[[accounts.mailboxes.override]]\nmatch = {}\npolicy = {}\n",
                    quote(pattern),
                    quote(policy)
                ));
            }
        }
    }
    out
}

/// The account as `config.get` serves it once the daemon loaded the block:
/// every key present, the daemon's defaults where the block said nothing,
/// the passwords redacted.
fn effective_account(account: &Value) -> Value {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let smtp = &account["smtp"];
    let imap = &account["imap"];
    let mailbox = |role: &str| match &account["mailboxes"][role] {
        Value::String(s) => json!({"server": s}),
        Value::Object(_) => account["mailboxes"][role].clone(),
        _ => Value::Null,
    };
    json!({
        "name": text(&account["name"]),
        "default_from": text(&account["default_from"]),
        "auth_method": account["auth_method"].as_str().unwrap_or("password"),
        "oauth2": if account["oauth2"].is_object() {
            json!({
                "client_id": text(&account["oauth2"]["client_id"]),
                "tenant_id": text(&account["oauth2"]["tenant_id"]),
            })
        } else {
            Value::Null
        },
        // A wizard block names no calendar backend: the auth method decides.
        "calendar_backend": Value::Null,
        "ews": Value::Null,
        "caldav": Value::Null,
        "smtp": {
            "host": text(&smtp["host"]),
            "port": smtp["port"].as_u64().unwrap_or(465),
            "username": text(&smtp["username"]),
            "accept_invalid_certs": smtp["accept_invalid_certs"].as_bool().unwrap_or(false),
            "password": crate::configuration::REDACTED,
        },
        "imap": {
            "host": text(&imap["host"]),
            "port": imap["port"].as_u64().unwrap_or(993),
            "username": text(&imap["username"]),
            "accept_invalid_certs": imap["accept_invalid_certs"].as_bool().unwrap_or(false),
            "fetch_concurrency": 4,
            "body_fetch_deadline_secs": 30,
            "sync_interval_secs": 900,
            "password": crate::configuration::REDACTED,
        },
        "mailboxes": {
            "inbox": mailbox("inbox"),
            "archive": mailbox("archive"),
            "sent": mailbox("sent"),
            "drafts": mailbox("drafts"),
            "trash": mailbox("trash"),
            "junk": mailbox("junk"),
            "extra": account["mailboxes"]["extra"].as_array().cloned().unwrap_or_default(),
            "override": account["mailboxes"]["overrides"].as_array().cloned().unwrap_or_default(),
        },
        "save_to_sent": account["save_to_sent"].as_str().unwrap_or("auto"),
        "hooks": [],
    })
}

/// The draft files: the `draft.*` family.
impl State {
    fn drafts_dir(&self, account: &str) -> PathBuf {
        self.root.join("drafts").join(account)
    }

    /// Re-read every account's drafts directory into [`State::drafts`].
    fn rescan(&mut self) {
        let accounts: Vec<String> = self.messages.keys().cloned().collect();
        for account in accounts {
            let (drafts, skipped) = scan_drafts(&account, &self.drafts_dir(&account));
            let listing = DraftListing {
                account: account.clone(),
                drafts,
                skipped,
                collisions: Vec::new(),
            };
            self.drafts.insert(account, listing);
        }
    }

    /// The listed draft `id` names, or the daemon's `-32602`.
    fn draft(&self, method: &str, account: &str, id: &str) -> Result<&DraftEntry> {
        self.drafts
            .get(account)
            .and_then(|l| l.drafts.iter().find(|d| d.id == id))
            .ok_or_else(|| {
                refused(
                    method,
                    -32602,
                    &format!("no draft matches {}", Selector::for_draft(account, id)),
                )
            })
    }

    /// The draft `id` names, or, for a file that will not parse, the
    /// `-32010` refusal the daemon answers when the id is the file's stem.
    fn parseable(&self, method: &str, account: &str, id: &str) -> Result<DraftEntry> {
        if let Some(skip) = self
            .drafts
            .get(account)
            .and_then(|l| l.skipped.iter().find(|s| stem_of(&s.path) == id))
        {
            // The daemon's `draft.invalid` payload, as `draft_invalid` carries it.
            let payload = DraftInvalid {
                account: account.to_string(),
                id: id.to_string(),
                path: skip.path.clone(),
                diagnostics: vec![Diagnostic {
                    line: None,
                    message: skip.error.clone(),
                }],
            };
            return Err(refused_with(
                method,
                -32010,
                &skip.error,
                serde_json::to_value(payload).ok(),
            ));
        }
        self.draft(method, account, id).cloned()
    }

    /// The watcher's event for the file at `path`, after a rescan.
    fn watch_events(&self, path: &Path) -> Vec<(&'static str, Value)> {
        let shown = path.display().to_string();
        let account = path
            .parent()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(listing) = self.drafts.get(&account) else {
            return Vec::new();
        };
        if let Some(entry) = listing.drafts.iter().find(|d| d.path == shown) {
            let mut payload = snapshot_row(entry);
            payload["account"] = json!(account);
            return vec![(KIND_DRAFT_CHANGED, payload)];
        }
        if let Some(skip) = listing.skipped.iter().find(|s| s.path == shown) {
            let payload = DraftInvalid {
                account,
                id: stem_of(&skip.path),
                path: skip.path.clone(),
                diagnostics: vec![Diagnostic {
                    line: None,
                    message: skip.error.clone(),
                }],
            };
            return vec![(
                KIND_DRAFT_INVALID,
                serde_json::to_value(payload).unwrap_or_default(),
            )];
        }
        Vec::new()
    }

    fn mint_id(&mut self) -> String {
        self.next_draft += 1;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        format!("{:016x}", nanos ^ (self.next_draft << 56))
    }

    /// The signature a written draft carries: the one named, none, or the
    /// account's default.
    fn signature_for(&self, account: &str, params: &Value) -> Option<String> {
        if params["no_signature"] == true {
            return None;
        }
        let name = params["signature"]
            .as_str()
            .or_else(|| self.signatures["defaults"][account].as_str())?;
        self.signatures["signatures"][name]
            .as_str()
            .map(str::to_string)
    }

    /// `message.materialise_attachment`, `message.materialise_html`,
    /// `message.materialise_markdown` or `message.materialise_eml`: the part
    /// (a small file naming it), the browser rendition, the Markdown one
    /// (frontmatter and body, named after the subject) or the RFC 822
    /// message ([`fixture_eml`]), written under `<root>/handles/<handle>/`, as
    /// the daemon writes under its runtime directory. A message with no HTML
    /// part is `-32602`.
    fn materialise(&mut self, method: &str, params: &Value) -> Result<Value> {
        let account = param_str(method, params, "account")?.to_string();
        let hit_row;
        let (row_id, row) = if !params["hit"].is_null() {
            // A server-search hit: the held row, or the server's copy
            // (PERSO-174, PERSO-155); its markup is the hit's own.
            if method == "message.materialise_html" {
                return Err(refused(
                    method,
                    -32602,
                    "hit is not an address of this method",
                ));
            }
            hit_row = self.hit_row(method, &account, &params["hit"])?.1;
            (hit_row["id"].as_i64().unwrap_or_default(), &hit_row)
        } else {
            let row_id = param_row_id(method, params)?;
            let (_, row) = self.row(&account, row_id).ok_or_else(|| {
                refused(method, -32602, &format!("no message has row_id {row_id}"))
            })?;
            (row_id, row)
        };
        let (name, bytes) = if method == "message.materialise_markdown" {
            markdown_rendition(row_id, row)
        } else if method == "message.materialise_eml" {
            fixture_eml(row)
        } else if method == "message.materialise_html" {
            let body = self
                .html
                .get(&row_id)
                .ok_or_else(|| refused(method, -32602, "the message has no HTML part"))?;
            ("message.html".to_string(), rendition(body).into_bytes())
        } else {
            let part = params["part"]
                .as_u64()
                .ok_or_else(|| refused(method, -32602, "part is a zero-based attachment index"))?
                as usize;
            let parts = row["attachments"].as_array().cloned().unwrap_or_default();
            let entry = parts.get(part).ok_or_else(|| {
                refused(
                    method,
                    -32602,
                    &format!(
                        "row {row_id} has {} attachments, no part {part}",
                        parts.len()
                    ),
                )
            })?;
            let name = entry["name"].as_str().unwrap_or("part").to_string();
            let bytes = format!("fixture attachment {name}\n").into_bytes();
            (name, bytes)
        };
        self.write_handle(&name, &bytes)
    }

    /// One materialised file under `<root>/handles/<handle>/`, answered as
    /// the handle family answers it.
    fn write_handle(&mut self, name: &str, bytes: &[u8]) -> Result<Value> {
        let handle = self.next_operation_id("fixture-handle");
        let dir = self.root.join("handles").join(&handle);
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        let path = dir.join(name);
        fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))?;
        Ok(json!({
            "handle": handle, "path": path.display().to_string(), "name": name,
            "bytes": bytes.len(), "expires_at": rfc3339_in(Duration::from_secs(600)),
        }))
    }

    /// `message.fetch`: a message the store holds answers `already_present`;
    /// the fixture's one server-only message is ingested into the mailbox
    /// the hit named (by label or slug), which owes that mailbox's counts an
    /// invalidation; anything else is not on the server, and the operation
    /// fails. The operation is registered as running; the caller settles it.
    fn fetch(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<(String, std::result::Result<Value, String>, Option<String>)> {
        only(method, params, &["account", "mailbox", "message_id"])?;
        let account = param_str(method, params, "account")?.to_string();
        let mailbox = param_str(method, params, "mailbox")?.to_string();
        let message_id = param_str(method, params, "message_id")?.to_string();
        self.account_known(method, &account)?;
        let slug = self
            .mailbox_rows(&account)
            .into_iter()
            .find(|m| {
                m["label"]
                    .as_str()
                    .is_some_and(|l| l.eq_ignore_ascii_case(&mailbox))
                    || m["slug"]
                        .as_str()
                        .is_some_and(|l| l.eq_ignore_ascii_case(&mailbox))
            })
            .and_then(|m| m["slug"].as_str().map(str::to_string))
            .filter(|slug| slug != "drafts")
            .ok_or_else(|| refused(method, -32602, &format!("no mailbox `{mailbox}`")))?;
        let id = self.next_operation_id("fixture-op");
        self.operations.insert(
            id.clone(),
            json!({
                "operation_id": id, "method": method, "state": "running",
                "scope": "durable", "progress": null, "result": null, "error": null
            }),
        );
        let held = self.messages.get(&account).and_then(|boxes| {
            boxes.iter().find_map(|(slug, rows)| {
                rows.iter()
                    .find(|r| r["message_id"] == message_id.as_str())
                    .map(|r| (slug.clone(), r.clone()))
            })
        });
        if let Some((slug, row)) = held {
            let result = json!({
                "account": account, "mailbox": slug, "uid": row["uid"], "row_id": row["id"],
                "selector": row["selector"], "already_present": true,
            });
            return Ok((id, Ok(result), None));
        }
        let hit = server_only_hit(&account, "");
        if hit["message_id"] != message_id.as_str() {
            let why = format!("no message {message_id} in {mailbox} on the server");
            return Ok((id, Err(why), None));
        }
        let row_id = self.next_row;
        self.next_row += 1;
        let bare = message_id.trim_start_matches('<').trim_end_matches('>');
        let selector = format!("mp://{account}/{slug}/{bare}");
        let row = json!({
            "id": row_id, "uid": row_id, "message_id": message_id,
            "from": hit["from"], "to": hit["to"], "cc": null, "reply_to": null, "bcc": null,
            "subject": "Server-only match",
            "date_sort": hit["date_sort"], "date_display": hit["date_display"],
            "flags": hit["flags"], "has_attachments": false, "is_invite": false,
            "selector": selector, "body": hit["body_text"], "attachments": []
        });
        self.messages
            .entry(account.clone())
            .or_default()
            .entry(slug.clone())
            .or_default()
            .insert(0, row);
        let result = json!({
            "account": account, "mailbox": slug, "uid": row_id, "row_id": row_id,
            "selector": selector, "already_present": false,
        });
        Ok((id, Ok(result), Some(format!("mailbox:{account}/{slug}"))))
    }

    /// The row a server-search hit `{message_id, mailbox}` names, as the
    /// daemon reads one (PERSO-174): the stored row once the store has caught
    /// up, else the fixture's one server-only message as `message.fetch`
    /// would land it; any other `Message-ID` is the server not having it.
    fn hit_row(&self, method: &str, account: &str, hit: &Value) -> Result<(String, Value)> {
        let message_id = hit["message_id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| refused(method, -32602, "hit is {message_id, mailbox}"))?;
        hit["mailbox"]
            .as_str()
            .ok_or_else(|| refused(method, -32602, "hit is {message_id, mailbox}"))?;
        let held = self.messages.get(account).and_then(|boxes| {
            boxes.iter().find_map(|(slug, rows)| {
                rows.iter()
                    .find(|row| row["message_id"] == message_id)
                    .map(|row| (slug.clone(), row.clone()))
            })
        });
        if let Some(held) = held {
            return Ok(held);
        }
        let server = server_only_hit(account, "");
        if server["message_id"] != message_id {
            return Err(refused(
                method,
                -32603,
                &format!("the server no longer has {message_id}"),
            ));
        }
        // The server's copy, as the daemon parses it (PERSO-155): one part,
        // under the selector a fetch would land it as.
        let bare = message_id.trim_matches(['<', '>']);
        Ok((
            "archive".to_string(),
            json!({
                "id": 0, "message_id": message_id, "from": server["from"], "to": server["to"],
                "cc": null, "reply_to": null, "subject": "Server-only match",
                "date_display": server["date_display"], "body": server["body_text"],
                "flags": server["flags"], "is_invite": false,
                "selector": format!("mp://{account}/archive/{bare}"),
                "attachments": [{"name": "server-only-notes.txt", "size": 31}],
            }),
        ))
    }

    /// The daemon's forward of a server-search hit: as attachment, the `.eml`
    /// of [`Self::hit_row`], and the forward built from that row; inline
    /// (PERSO-155), that row's forward carrying its parts.
    fn forward_hit(
        &mut self,
        method: &str,
        account: &str,
        params: &Value,
        dir: &Path,
    ) -> Result<Answered> {
        let (_, row) = self.hit_row(method, account, &params["source"]["hit"])?;
        if params["as_attachment"] != true {
            let bare = row["message_id"]
                .as_str()
                .unwrap_or_default()
                .trim_matches(['<', '>'])
                .to_string();
            let parts_dir = self.root.join("attachments").join(account).join(&bare);
            let mut attachments = Vec::new();
            for part in row["attachments"].as_array().into_iter().flatten() {
                let name = part["name"].as_str().unwrap_or("part");
                fs::create_dir_all(&parts_dir)?;
                let file = parts_dir.join(name);
                fs::write(&file, format!("fixture attachment {name}\n"))?;
                attachments.push(file);
            }
            let message = row_message(&row, attachments, None);
            let signature = self.signature_for(account, params);
            fs::create_dir_all(dir)?;
            let built = mp_core::draft::create_forward_draft_from(
                &message,
                FIXTURE_FROM,
                Some(dir),
                signature.as_deref(),
            )?;
            let headers = recipient_headers(method, params)?;
            let (id, path) = self.finish_built(&built, headers.as_ref())?;
            return self.created(account, &id, &path, None);
        }
        let (name, bytes) = fixture_eml(&row);
        let bare = row["message_id"]
            .as_str()
            .unwrap_or_default()
            .trim_matches(['<', '>']);
        let eml_dir = self.root.join("attachments").join(account).join(bare);
        fs::create_dir_all(&eml_dir)?;
        let eml = eml_dir.join(name);
        fs::write(&eml, bytes)?;
        let message = row_message(&row, vec![eml], None);
        let signature = self.signature_for(account, params);
        fs::create_dir_all(dir)?;
        let built = mp_core::draft::create_forward_draft_with(
            &message,
            mp_core::draft::ATTACHED_FORWARD_BODY,
            FIXTURE_FROM,
            Some(dir),
            signature.as_deref(),
        )?;
        let headers = recipient_headers(method, params)?;
        let (id, path) = self.finish_built(&built, headers.as_ref())?;
        self.created(account, &id, &path, None)
    }

    /// The received message `source` addresses, as a reply or a forward reads
    /// it. A forward carries the attachments, written as small files.
    fn source_of(
        &self,
        method: &str,
        account: &str,
        source: &Value,
        forward: bool,
    ) -> Result<(SourceMessage, DraftSource)> {
        let row_id = source["row_id"].as_i64().ok_or_else(|| {
            refused(
                method,
                -32602,
                "the fixture addresses a source by row_id only",
            )
        })?;
        let (mailbox, row) = self.row(account, row_id).ok_or_else(|| {
            refused(
                method,
                -32602,
                &format!("{account} holds no message with row id {row_id}"),
            )
        })?;
        let text = |key: &str| row[key].as_str().unwrap_or_default().to_string();
        let mut attachments = Vec::new();
        if forward {
            let dir = self
                .root
                .join("attachments")
                .join(account)
                .join(row_id.to_string());
            for part in row["attachments"].as_array().into_iter().flatten() {
                let name = part["name"].as_str().unwrap_or("part");
                fs::create_dir_all(&dir)?;
                let file = dir.join(name);
                fs::write(&file, format!("fixture attachment {name}\n"))?;
                attachments.push(file);
            }
        }
        let message = row_message(row, attachments, self.html.get(&row_id).cloned());
        let source = DraftSource {
            id: format!("{mailbox}/{}", row["uid"]),
            selector: text("selector"),
        };
        Ok((message, source))
    }

    /// A built file renamed to `<id>.md` with its id minted, and the headers
    /// override applied.
    fn finish_built(
        &mut self,
        built: &Path,
        headers: Option<&DraftRecipientEdit>,
    ) -> Result<(String, PathBuf)> {
        let id = self.mint_id();
        mp_core::draft::set_draft_id(built, &id)?;
        let path = built.with_file_name(format!("{id}.md"));
        fs::rename(built, &path)?;
        let html = built.with_extension("html");
        if html.exists() {
            fs::rename(&html, path.with_extension("html"))?;
        }
        if let Some(headers) = headers {
            mp_core::draft::rewrite_draft_recipients(&path, headers)?;
        }
        Ok((id, path))
    }

    /// The answer of the four methods that write a draft, and its watcher
    /// event.
    fn created(
        &mut self,
        account: &str,
        id: &str,
        path: &Path,
        source: Option<DraftSource>,
    ) -> Result<Answered> {
        self.rescan();
        let answer = DraftCreated {
            account: account.to_string(),
            id: id.to_string(),
            selector: Selector::for_draft(account, id).to_string(),
            path: path.display().to_string(),
            source,
            subject: mp_core::draft::parse_email_draft(path)
                .map(|draft| draft.frontmatter.subject)
                .unwrap_or_default(),
        };
        Ok((serde_json::to_value(answer)?, self.watch_events(path)))
    }

    fn draft_method(&mut self, method: &str, params: &Value) -> Result<Answered> {
        let account = param_str(method, params, "account")?.to_string();
        self.account_known(method, &account)?;
        let dir = self.drafts_dir(&account);
        match method {
            "draft.create" => {
                let name = param_str(method, params, "name")?;
                let headers = recipient_headers(method, params)?;
                let body = params["body"].as_str().unwrap_or_default();
                let file_name = match Path::new(name).extension() {
                    Some(_) => name.to_string(),
                    None => format!("{name}.md"),
                };
                fs::create_dir_all(&dir)?;
                let path = dir.join(file_name);
                if path.exists() {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("A draft already exists at {}", path.display()),
                    ));
                }
                let id = self.mint_id();
                let skeleton = mp_core::draft::new_draft_with_body(
                    FIXTURE_FROM,
                    &rfc3339_in(Duration::ZERO),
                    &id,
                    body,
                    self.signature_for(&account, params).as_deref(),
                );
                fs::write(&path, skeleton)?;
                if let Some(headers) = headers {
                    mp_core::draft::rewrite_draft_recipients(&path, &headers)?;
                }
                // The daemon records a signature the caller named, never the
                // account default, in the draft's `signature:` frontmatter.
                let named = params["signature"]
                    .as_str()
                    .filter(|name| params["no_signature"] != true && !name.trim().is_empty());
                if let Some(name) = named {
                    mp_core::draft::set_draft_signature_name(&path, name)?;
                }
                self.created(&account, &id, &path, None)
            }
            "draft.forward" if !params["source"]["hit"].is_null() => {
                self.forward_hit(method, &account, params, &dir)
            }
            "draft.reply" | "draft.forward" => {
                let reply = method == "draft.reply";
                let as_attachment = !reply && params["as_attachment"] == true;
                let headers = recipient_headers(method, params)?;
                let (mut message, source) = self.source_of(
                    method,
                    &account,
                    &params["source"],
                    !reply && !as_attachment,
                )?;
                let signature = self.signature_for(&account, params);
                fs::create_dir_all(&dir)?;
                let built = if as_attachment {
                    // The daemon's forward as attachment: the message's own
                    // `.eml` instead of its parts, over the shared body rule.
                    let row_id = params["source"]["row_id"].as_i64().unwrap_or_default();
                    let (name, bytes) = self
                        .row(&account, row_id)
                        .map(|(_, row)| fixture_eml(row))
                        .ok_or_else(|| anyhow!("{account} lost row {row_id}"))?;
                    let eml_dir = self
                        .root
                        .join("attachments")
                        .join(&account)
                        .join(row_id.to_string());
                    fs::create_dir_all(&eml_dir)?;
                    let eml = eml_dir.join(name);
                    fs::write(&eml, bytes)?;
                    message.attachments = vec![eml];
                    mp_core::draft::create_forward_draft_with(
                        &message,
                        mp_core::draft::ATTACHED_FORWARD_BODY,
                        FIXTURE_FROM,
                        Some(&dir),
                        signature.as_deref(),
                    )?
                } else if reply {
                    mp_core::draft::create_reply_draft_from(
                        &message,
                        params["all"] == true,
                        FIXTURE_FROM,
                        Some(&dir),
                        signature.as_deref(),
                    )?
                } else {
                    mp_core::draft::create_forward_draft_from(
                        &message,
                        FIXTURE_FROM,
                        Some(&dir),
                        signature.as_deref(),
                    )?
                };
                let (id, path) = self.finish_built(&built, headers.as_ref())?;
                self.created(&account, &id, &path, Some(source))
            }
            "draft.create_from_message" => {
                let kind: DraftKind =
                    serde_json::from_value(params["kind"].clone()).map_err(|_| {
                        refused(method, -32602, "kind is one of reply, reply_all or forward")
                    })?;
                let message: DraftMessage = match &params["message"] {
                    value @ Value::Object(_) => {
                        serde_json::from_value(value.clone()).map_err(|e| {
                            refused(
                                method,
                                -32602,
                                &format!("message is not a quotable message: {e}"),
                            )
                        })?
                    }
                    _ => {
                        return Err(refused(
                            method,
                            -32602,
                            "message is the object a reply quotes",
                        ))
                    }
                };
                let source = SourceMessage {
                    from: message.from,
                    to: message.to,
                    cc: message.cc,
                    subject: message.subject,
                    message_id: message.message_id,
                    date: Some(message.date_display),
                    body: message.body_text.trim().to_string(),
                    attachments: Vec::new(),
                    html: message.html_body,
                    reply_to: message.reply_to,
                };
                let signature = self.signature_for(&account, params);
                fs::create_dir_all(&dir)?;
                let built = match kind {
                    DraftKind::Reply | DraftKind::ReplyAll => {
                        mp_core::draft::create_reply_draft_from(
                            &source,
                            kind == DraftKind::ReplyAll,
                            FIXTURE_FROM,
                            Some(&dir),
                            signature.as_deref(),
                        )?
                    }
                    DraftKind::Forward => mp_core::draft::create_forward_draft_from(
                        &source,
                        FIXTURE_FROM,
                        Some(&dir),
                        signature.as_deref(),
                    )?,
                };
                let (id, path) = self.finish_built(&built, None)?;
                self.created(&account, &id, &path, None)
            }
            "draft.attachments" | "draft.attach" | "draft.detach" => {
                let id = param_str(method, params, "id")?;
                let path = PathBuf::from(self.parseable(method, &account, id)?.path);
                let home = self.home.clone();
                let mut events = Vec::new();
                if method != "draft.attachments" {
                    let changed = if method == "draft.attach" {
                        let input = param_str(method, params, "path")?;
                        mp_core::draft::attach_checked(&path, input, home.as_deref())
                    } else {
                        let index = params["index"].as_u64().ok_or_else(|| {
                            refused(method, -32602, "index is the entry's zero-based position")
                        })?;
                        mp_core::draft::remove_draft_attachment(&path, index as usize)
                    };
                    changed.map_err(|e| refused(method, -32602, &format!("{e:#}")))?;
                    self.rescan();
                    events = self.watch_events(&path);
                }
                let draft = mp_core::draft::parse_email_draft(&path)
                    .map_err(|e| refused(method, -32010, &one_line(&e)))?;
                let dir = path.parent().unwrap_or(Path::new("/"));
                let attachments: Vec<Value> = draft
                    .frontmatter
                    .attachments
                    .unwrap_or_default()
                    .into_iter()
                    .enumerate()
                    .map(|(index, entry)| {
                        // The daemon's reading of the entry: an entry empty
                        // after trimming resolves to no path, listed with an
                        // empty one, as missing; a folder lists its files.
                        let listed =
                            mp_core::draft::list_attachment_entry(&entry, dir, home.as_deref());
                        json!({
                            "index": index,
                            "entry": entry,
                            "path": listed
                                .path
                                .map(|p| p.display().to_string())
                                .unwrap_or_default(),
                            "exists": listed.exists,
                            "folder": listed.folder,
                            "files": listed
                                .files
                                .iter()
                                .map(|p| p.display().to_string())
                                .collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                let answer = json!({
                    "account": account,
                    "id": id,
                    "path": path.display().to_string(),
                    "attachments": attachments,
                });
                Ok((answer, events))
            }
            "draft.set_headers" => {
                // The daemon's header edit: the fields `headers` names, the
                // rest as the file has them, and the signature re-spliced
                // only when asked.
                let id = param_str(method, params, "id")?;
                let entry = self.parseable(method, &account, id)?;
                if entry.status == "sent" {
                    return Err(refused(
                        method,
                        -32602,
                        "Cannot edit the headers of an already sent email",
                    ));
                }
                let path = PathBuf::from(&entry.path);
                let fm = mp_core::draft::parse_email_draft(&path)?.frontmatter;
                let headers = &params["headers"];
                let field = |key: &str, current: Option<String>| {
                    headers[key]
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| current.unwrap_or_default())
                };
                let edit = DraftRecipientEdit {
                    to: field("to", fm.to),
                    cc: field("cc", fm.cc),
                    bcc: field("bcc", fm.bcc),
                    subject: field("subject", Some(fm.subject)),
                };
                mp_core::draft::rewrite_draft_recipients(&path, &edit)?;
                if params["splice_signature"] == true {
                    let name = params["signature"]
                        .as_str()
                        .filter(|_| params["no_signature"] != true);
                    mp_core::draft::rewrite_draft_signature(
                        &path,
                        self.signature_for(&account, params).as_deref(),
                        name,
                    )?;
                }
                self.rescan();
                let answer = DraftLocation {
                    account: account.clone(),
                    id: entry.id.clone(),
                    selector: entry.selector.clone(),
                    path: entry.path.clone(),
                    status: entry.status.clone(),
                };
                Ok((serde_json::to_value(answer)?, self.watch_events(&path)))
            }
            "draft.resolve" => {
                // The daemon's hand settlement of a drafts-mirror conflict
                // (PERSO-395), on the files alone: `server` retires the
                // copy, `local` retires its draft and moves the copy, under
                // its own id, to the draft's name.
                let id = param_str(method, params, "id")?.to_string();
                let keep = param_str(method, params, "keep")?.to_string();
                if keep != "local" && keep != "server" {
                    return Err(refused(
                        method,
                        -32602,
                        &format!(
                            "keep is local or server, the side of the conflict that stays; \
                             got {keep:?}"
                        ),
                    ));
                }
                let conflict_of = |entry: &DraftEntry| {
                    mp_core::draft::parse_email_draft(Path::new(&entry.path))
                        .ok()
                        .and_then(|d| d.frontmatter.conflict_of)
                };
                let named = self.draft(method, &account, &id)?.clone();
                let listed: Vec<DraftEntry> = self
                    .drafts
                    .get(&account)
                    .map(|l| l.drafts.clone())
                    .unwrap_or_default();
                let copy = match conflict_of(&named) {
                    Some(_) => named,
                    None => {
                        let copies: Vec<&DraftEntry> = listed
                            .iter()
                            .filter(|d| conflict_of(d).as_deref() == Some(id.as_str()))
                            .collect();
                        match copies.as_slice() {
                            [one] => (*one).clone(),
                            [] => {
                                return Err(refused(
                                    method,
                                    -32602,
                                    &format!("{} is not in conflict", named.selector),
                                ))
                            }
                            many => {
                                return Err(refused(
                                    method,
                                    -32602,
                                    &format!(
                                    "{} has {} conflict copies; resolve each of them on its own",
                                    named.selector,
                                    many.len()
                                ),
                                ))
                            }
                        }
                    }
                };
                let original_id = conflict_of(&copy).unwrap_or_default();
                let original = listed
                    .iter()
                    .find(|d| d.id == original_id && conflict_of(d).is_none())
                    .cloned();
                let (stays, dropped, path) = match (keep.as_str(), original) {
                    ("server", Some(original)) => {
                        mp_core::draft::retire_draft_files(Path::new(&copy.path))?;
                        (original.id, Some(copy.id), PathBuf::from(original.path))
                    }
                    ("server", None) => {
                        return Err(refused(
                            method,
                            -32602,
                            &format!(
                                "{} is the conflict copy of a draft no longer in the drafts \
                                 directory: there is no server text to keep, only --keep local",
                                copy.selector
                            ),
                        ))
                    }
                    (_, Some(original)) => {
                        let path = PathBuf::from(&original.path);
                        mp_core::draft::retire_draft_files(&path)?;
                        fs::rename(&copy.path, &path)?;
                        mp_core::draft::promote_conflict_copy(&path, &original.id)?;
                        (copy.id, Some(original.id), path)
                    }
                    (_, None) => {
                        let path = PathBuf::from(&copy.path);
                        mp_core::draft::promote_conflict_copy(&path, &original_id)?;
                        (copy.id, None, path)
                    }
                };
                self.rescan();
                let answer = json!({
                    "account": account,
                    "selector": Selector::for_draft(&account, &stays).to_string(),
                    "id": stays,
                    "path": path.display().to_string(),
                    "kept": keep,
                    "dropped": dropped,
                });
                Ok((answer, self.watch_events(&path)))
            }
            "draft.path" => {
                let id = param_str(method, params, "id")?;
                let entry = self.draft(method, &account, id)?;
                let answer = DraftLocation {
                    account: account.clone(),
                    id: entry.id.clone(),
                    selector: entry.selector.clone(),
                    path: entry.path.clone(),
                    status: entry.status.clone(),
                };
                Ok((serde_json::to_value(answer)?, Vec::new()))
            }
            "draft.approve" | "draft.demote" => {
                let approve = method == "draft.approve";
                let id = param_str(method, params, "id")?;
                let entry = self.parseable(method, &account, id)?;
                if entry.status == "sent" {
                    return Err(refused(
                        method,
                        -32602,
                        if approve {
                            "Cannot approve an already sent email"
                        } else {
                            "Cannot revert a sent email back to draft"
                        },
                    ));
                }
                let path = PathBuf::from(&entry.path);
                if approve {
                    mp_core::draft::mark_as_approved(&path)?;
                } else {
                    mp_core::draft::mark_as_draft(&path)?;
                }
                self.rescan();
                let answer = json!({
                    "account": account, "id": id,
                    "status": if approve { "approved" } else { "draft" },
                    "path": entry.path,
                });
                Ok((answer, self.watch_events(&path)))
            }
            "draft.validate" => {
                // The daemon's: a whole account's validation also names the
                // files that do not parse (PERSO-298), one draft's does not.
                let (rows, skipped): (Vec<DraftEntry>, Vec<DraftSkip>) = match params["id"].as_str()
                {
                    Some(id) => (vec![self.draft(method, &account, id)?.clone()], Vec::new()),
                    None => self
                        .drafts
                        .get(&account)
                        .map(|l| (l.drafts.clone(), l.skipped.clone()))
                        .unwrap_or_default(),
                };
                let answer = DraftValidation {
                    account: account.clone(),
                    reports: rows.iter().map(|row| report(&account, row)).collect(),
                    skipped,
                };
                Ok((serde_json::to_value(answer)?, Vec::new()))
            }
            "draft.preview" => {
                let id = param_str(method, params, "id")?;
                // The daemon's `full`: the whole body and no `...` line.
                let full = params.get("full").and_then(Value::as_bool).unwrap_or(false);
                let entry = self.parseable(method, &account, id)?;
                let draft = mp_core::draft::parse_email_draft(Path::new(&entry.path))
                    .map_err(|e| refused(method, -32010, &one_line(&e)))?;
                let outcome = mp_core::draft::validate_draft(&draft);
                let fm = &draft.frontmatter;
                let answer = DraftPreview {
                    account: account.clone(),
                    id: entry.id.clone(),
                    selector: entry.selector.clone(),
                    path: entry.path.clone(),
                    from: fm.from.clone().unwrap_or_else(|| FIXTURE_FROM.to_string()),
                    to: fm.to.clone(),
                    cc: fm.cc.clone(),
                    bcc: fm.bcc.clone(),
                    subject: fm.subject.clone(),
                    body: if full {
                        draft.body_markdown.clone()
                    } else {
                        draft.body_markdown.chars().take(500).collect()
                    },
                    body_truncated: !full && draft.body_markdown.len() > 500,
                    status: fm.status.to_string(),
                    valid: outcome.is_ok(),
                    error: outcome.as_ref().err().map(|e| e.to_string()),
                    warnings: outcome.unwrap_or_default(),
                    font_family: "Calibri".into(),
                    font_size: "11pt".into(),
                    signature: None,
                };
                Ok((serde_json::to_value(answer)?, Vec::new()))
            }
            "draft.html" => {
                // The daemon renders the body with the send path's own
                // Markdown renderer, which lives in the engine; the fixture
                // writes each line as a paragraph in the configured font,
                // and appends the companion `.html` quote a reply keeps,
                // then hardens it as the daemon does, under the strict
                // policy fixture mode keeps.
                let id = param_str(method, params, "id")?;
                let entry = self.parseable(method, &account, id)?;
                let path = PathBuf::from(&entry.path);
                let draft = mp_core::draft::parse_email_draft(&path)
                    .map_err(|e| refused(method, -32010, &one_line(&e)))?;
                let mut body = String::from(
                    "<!DOCTYPE html>\n<html>\n<head>\n</head>\n<body>\n\
                     <div style=\"font-family: Calibri, sans-serif; font-size: 11pt;\">\n",
                );
                for line in draft.body_markdown.lines().filter(|l| !l.trim().is_empty()) {
                    body.push_str(&format!("<p>{}</p>\n", escape_html(line)));
                }
                if let Ok(quote) = fs::read_to_string(path.with_extension("html")) {
                    body.push_str(&quote);
                }
                body.push_str("</div>\n</body>\n</html>\n");
                let html = mp_core::parse::inject_csp_meta(
                    &mp_core::parse::ensure_utf8_charset(&body),
                    false,
                );
                let answer = DraftHtml {
                    account: account.clone(),
                    id: entry.id.clone(),
                    selector: entry.selector.clone(),
                    bytes: html.len() as u64,
                    html,
                    remote_images: false,
                };
                Ok((serde_json::to_value(answer)?, Vec::new()))
            }
            other => Err(refused(other, -32601, "method not found")),
        }
    }
}

/// Events a send owes, in order.
type Owed = Vec<(&'static str, Value)>;

/// The bare address of one recipient as a draft writes it
/// (`Robin <robin@example.com>` or `robin@example.com`).
fn bare_address(recipient: &str) -> String {
    let r = recipient.trim();
    match (r.rfind('<'), r.rfind('>')) {
        (Some(open), Some(close)) if open < close => r[open + 1..close].trim().to_string(),
        _ => r.to_string(),
    }
}

/// Every recipient of a field, in the order written, with its role.
fn recipients_of(field: Option<&str>, role: &str) -> Vec<RecipientOutcome> {
    field
        .unwrap_or_default()
        .split([',', ';'])
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(|r| RecipientOutcome {
            address: bare_address(r),
            role: role.to_string(),
            delivered: true,
            error: None,
            nothing_sent: false,
        })
        .collect()
}

/// The send path: `send.draft`, `send.approved` and the outbox.
impl State {
    /// The bootstrap's outbox counts become rows: `home` has one message
    /// queued and never submitted, which the next sync would send.
    fn seed_outbox(&mut self) {
        let seeds: Vec<(String, u64)> = self.bootstrap["snapshot"]["outbox"]
            .as_object()
            .map(|o| {
                o.iter()
                    .map(|(a, c)| (a.clone(), c["queued"].as_u64().unwrap_or(0)))
                    .collect()
            })
            .unwrap_or_default();
        for (account, queued) in seeds {
            for n in 0..queued {
                let id = self.next_outbox_row;
                self.next_outbox_row += 1;
                let outbox = self.outbox.entry(account.clone()).or_default();
                outbox.ever_used = true;
                outbox.rows.push(OutboxRow {
                    id,
                    state: "pending_send".into(),
                    partial: false,
                    never_submitted: true,
                    message_id: format!("<queued-{n}@{account}.fixture.example>"),
                    target_mailbox: None,
                    updated: 1_790_000_000,
                    last_error: None,
                    rejected: Vec::new(),
                    outstanding: vec!["friend@example.com".into()],
                    may_be_delivered: false,
                    discarded: false,
                    discard_keeps_version: false,
                    retry_at: None,
                    retry_until: None,
                    retry_stopped: false,
                    draft_note: None,
                    withdrawn: false,
                });
            }
        }
    }

    /// The row `row_id` of `account`'s outbox, listed or not, as the
    /// daemon's `existing_row` finds it.
    fn outbox_row_mut(&mut self, account: &str, row_id: i64) -> Option<&mut OutboxRow> {
        self.outbox
            .get_mut(account)?
            .rows
            .iter_mut()
            .find(|r| r.id == row_id)
    }

    /// Admit a retry of `row_id` the daemon's way and re-arm a `failed` row
    /// to `pending_send`; the `state.invalidate` it owes is the caller's.
    fn rearm(&mut self, method: &str, account: &str, row_id: i64) -> Result<()> {
        let Some(row) = self.outbox_row_mut(account, row_id) else {
            return Err(refused(method, -32602, &format!("no outbox row {row_id}")));
        };
        match row.state.as_str() {
            "failed" => {
                row.state = "pending_send".into();
                row.updated = unix_now();
                Ok(())
            }
            // The APPEND is re-driven; the row keeps its state until it lands.
            "sent_pending_append" => Ok(()),
            state => Err(refused(
                method,
                -32602,
                &format!("outbox row {row_id} is {state}, and only a failed row can be retried"),
            )),
        }
    }

    /// Run a re-armed row through what the next send comes to, and answer
    /// the retry's `OutboxRetryOutcome`: with no simulation it is delivered,
    /// its copy filed, and the row goes.
    fn finish_retry(&mut self, account: &str, row_id: i64) -> OutboxRetryOutcome {
        let simulation = self.send_next.take();
        let now = unix_now();
        let Some(row) = self.outbox_row_mut(account, row_id) else {
            // Discarded meanwhile: nothing left to send.
            return OutboxRetryOutcome {
                row_id,
                state: None,
                completed: 0,
                deduped: 0,
                partial: false,
            };
        };
        row.updated = now;
        let owes_copy = row.target_mailbox.is_some();
        match simulation {
            Some(SendSimulation::Fail) => {
                if row.state == "pending_send" {
                    row.state = "failed".into();
                }
                row.last_error = Some(SEND_FAIL_REASON.into());
                return OutboxRetryOutcome {
                    row_id,
                    state: Some(row.state.clone()),
                    completed: 0,
                    deduped: 0,
                    partial: false,
                };
            }
            Some(SendSimulation::Partial) => {
                let refused = row
                    .outstanding
                    .pop()
                    .unwrap_or_else(|| SEND_REFUSED_EXTRA.to_string());
                row.state = "done".into();
                row.partial = true;
                row.outstanding.clear();
                row.rejected = vec![(refused.clone(), SEND_REFUSED_REASON.into())];
                row.last_error = Some(format!(
                    "partly delivered: {refused} refused ({SEND_REFUSED_REASON})"
                ));
                return OutboxRetryOutcome {
                    row_id,
                    state: Some("done".into()),
                    completed: usize::from(owes_copy),
                    deduped: 0,
                    partial: true,
                };
            }
            Some(SendSimulation::PendingAppend) => {
                row.state = "sent_pending_append".into();
                row.outstanding.clear();
                row.last_error = None;
                return OutboxRetryOutcome {
                    row_id,
                    state: Some(row.state.clone()),
                    completed: 0,
                    deduped: 0,
                    partial: false,
                };
            }
            None => {}
        }
        if let Some(outbox) = self.outbox.get_mut(account) {
            outbox.rows.retain(|r| r.id != row_id);
        }
        OutboxRetryOutcome {
            row_id,
            state: None,
            completed: usize::from(owes_copy),
            deduped: 0,
            partial: false,
        }
    }

    /// Drop `row_id` from `account`'s outbox, answering its `Message-ID`.
    fn discard_outbox_row(&mut self, method: &str, account: &str, row_id: i64) -> Result<String> {
        let outbox = self.outbox.get_mut(account);
        let at = outbox
            .as_ref()
            .and_then(|o| o.rows.iter().position(|r| r.id == row_id));
        match (outbox, at) {
            (Some(outbox), Some(at)) => Ok(outbox.rows.remove(at).message_id),
            _ => Err(refused(method, -32602, &format!("no outbox row {row_id}"))),
        }
    }

    fn outbox_listing(&self, account: &str) -> OutboxListing {
        let outbox = self.outbox.get(account);
        OutboxListing {
            account: account.to_string(),
            ever_used: outbox.is_some_and(|o| o.ever_used),
            rows: outbox.map(FixtureOutbox::unfinished).unwrap_or_default(),
            counts: outbox.map(FixtureOutbox::counts).unwrap_or_default(),
        }
    }

    /// A send's `hold` parameter, the daemon's `hold_plan`: absent or null
    /// is no hold, anything but a boolean is refused.
    fn hold_asked(method: &str, params: &Value) -> Result<bool> {
        match params.get("hold") {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(refused(
                method,
                -32602,
                "hold is a boolean; the window is the daemon's",
            )),
        }
    }

    /// Register a send operation and, when a hold is asked for and the
    /// window is not 0, arm it; the answer is the daemon's.
    fn start_send(
        &mut self,
        method: &str,
        hold: Option<(String, String)>,
        account: &str,
        work: SendWork,
    ) -> (String, Option<HoldStatus>) {
        let id = self.next_operation_id("fixture-send");
        let held = hold
            .filter(|_| self.send_hold_secs > 0)
            .map(|(draft_id, subject)| {
                let status = HoldStatus {
                    operation_id: id.clone(),
                    account: account.to_string(),
                    draft_id,
                    subject,
                    hold_secs: self.send_hold_secs,
                    remaining_secs: self.send_hold_secs,
                    fires_at: String::new(),
                    origin: "gui".into(),
                };
                let secs = self.send_hold_secs;
                self.arm_hold(status, secs)
            });
        self.operations.insert(
            id.clone(),
            json!({
                "operation_id": id, "method": method,
                "state": if held.is_some() { "queued" } else { "running" },
                "scope": "durable", "progress": null, "result": null, "error": null
            }),
        );
        if held.is_some() {
            self.held_sends.insert(id.clone(), work);
        }
        (id, held)
    }

    /// Send the approved draft `id` of `account` now: what the simulation
    /// asks for, the outbox row, the draft file retired and the copy filed
    /// when it went out, and the events a daemon publishes for each. `Err`
    /// is the transport's failure, which the operation fails with.
    fn deliver(&mut self, account: &str, id: &str) -> (Result<SendOutcome, String>, Owed) {
        let mut owed: Owed = Vec::new();
        self.rescan();
        let entry = match self.draft("send.draft", account, id) {
            Ok(entry) => entry.clone(),
            Err(e) => return (Err(one_line(&e)), owed),
        };
        if entry.status != "approved" {
            return (Err("Email not approved for sending".into()), owed);
        }
        let draft = match mp_core::draft::parse_email_draft(Path::new(&entry.path))
            .and_then(|d| mp_core::draft::validate_draft(&d).map(|_| d))
        {
            Ok(draft) => draft,
            Err(e) => return (Err(one_line(&e)), owed),
        };
        let fm = &draft.frontmatter;
        let mut recipients = recipients_of(fm.to.as_deref(), "To");
        recipients.extend(recipients_of(fm.cc.as_deref(), "Cc"));
        recipients.extend(recipients_of(fm.bcc.as_deref(), "Bcc"));
        let simulation = self.send_next.take();
        let row_id = self.next_outbox_row;
        self.next_outbox_row += 1;
        let message_id = format!("<fixture-sent-{row_id}@fixture.example>");
        let outbox_changed = ("state.invalidate", outbox_invalidate(account));
        let now = unix_now();
        let mut row = OutboxRow {
            id: row_id,
            state: "done".into(),
            partial: false,
            never_submitted: false,
            message_id: message_id.clone(),
            target_mailbox: Some("Sent".into()),
            updated: now,
            last_error: None,
            rejected: Vec::new(),
            outstanding: Vec::new(),
            may_be_delivered: false,
            discarded: false,
            discard_keeps_version: false,
            retry_at: None,
            retry_until: None,
            retry_stopped: false,
            draft_note: None,
            withdrawn: false,
        };
        let mut sent_copy = SentCopy::Filed;
        match simulation {
            Some(SendSimulation::Fail) => {
                row.state = "failed".into();
                row.last_error = Some(SEND_FAIL_REASON.into());
                row.outstanding = recipients.iter().map(|r| r.address.clone()).collect();
                let outbox = self.outbox.entry(account.to_string()).or_default();
                outbox.ever_used = true;
                outbox.rows.push(row);
                owed.push(outbox_changed);
                return (Err(SEND_FAIL_REASON.into()), owed);
            }
            Some(SendSimulation::Partial) => {
                if recipients.len() < 2 {
                    recipients.push(RecipientOutcome {
                        address: SEND_REFUSED_EXTRA.into(),
                        role: "Cc".into(),
                        delivered: true,
                        error: None,
                        nothing_sent: false,
                    });
                }
                if let Some(last) = recipients.last_mut() {
                    last.delivered = false;
                    last.error = Some(SEND_REFUSED_REASON.into());
                    row.rejected = vec![(last.address.clone(), SEND_REFUSED_REASON.into())];
                    row.last_error = Some(format!(
                        "partly delivered: {} refused ({SEND_REFUSED_REASON})",
                        last.address
                    ));
                }
                row.partial = true;
            }
            Some(SendSimulation::PendingAppend) => {
                row.state = "sent_pending_append".into();
                sent_copy = SentCopy::Pending;
            }
            None => {}
        }
        let outbox = self.outbox.entry(account.to_string()).or_default();
        outbox.ever_used = true;
        outbox.rows.push(row);

        // It went out: the draft file is retired and the copy filed.
        let status_line = if simulation == Some(SendSimulation::Partial) {
            "partly delivered, see `mp outbox list`"
        } else if sent_copy == SentCopy::Pending {
            "sent + append pending"
        } else {
            "sent + saved"
        };
        let settle_error = mp_core::draft::retire_draft_files(Path::new(&entry.path))
            .err()
            .map(|e| format!("{e:#}"));
        self.rescan();
        owed.push((
            "state.remove",
            json!({"resource": format!("draft:{account}/{id}")}),
        ));
        owed.push(outbox_changed);
        if sent_copy == SentCopy::Filed {
            self.file_sent_copy(account, &message_id, &draft);
            for payload in self.moved_counts(account) {
                owed.push(("state.invalidate", payload));
            }
        }
        let outcome = SendOutcome {
            account: account.to_string(),
            selector: Some(entry.selector.clone()),
            message_id,
            status_line: status_line.into(),
            recipients,
            sent_copy,
            settle_error,
            retry_until: None,
        };
        (Ok(outcome), owed)
    }

    /// The copy of a sent draft, at the top of the account's Sent mailbox.
    fn file_sent_copy(
        &mut self,
        account: &str,
        message_id: &str,
        draft: &mp_core::types::EmailDraft,
    ) {
        let Some(sent) = self.messages.get(account).and_then(|m| m.get("sent")) else {
            return;
        };
        let uid = sent.len() as i64 + 1;
        let id = self.next_row;
        self.next_row += 1;
        let fm = &draft.frontmatter;
        let bare = message_id.trim_matches(|c| c == '<' || c == '>');
        let row = json!({
            "id": id, "uid": uid, "message_id": message_id,
            "from": FIXTURE_FROM, "to": fm.to.clone().unwrap_or_default(),
            "cc": fm.cc, "reply_to": null, "bcc": fm.bcc,
            "subject": fm.subject,
            "date_sort": "2026-09-30T12:00:00", "date_display": "Wed, 30 Sep 2026 12:00:00 +0200",
            "flags": {"seen": true, "answered": false, "forwarded": false, "flagged": false},
            "has_attachments": false, "is_invite": false,
            "selector": format!("mp://{account}/sent/{bare}"),
            "body": draft.body_markdown, "attachments": []
        });
        if let Some(sent) = self
            .messages
            .get_mut(account)
            .and_then(|m| m.get_mut("sent"))
        {
            sent.insert(0, row);
        }
    }

    /// The approved drafts of `account`, in listing order.
    fn approved_drafts(&mut self, account: &str) -> Vec<DraftEntry> {
        self.rescan();
        self.drafts
            .get(account)
            .map(|l| {
                l.drafts
                    .iter()
                    .filter(|d| d.status == "approved")
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The daemon stand-in.
pub struct Fixture {
    state: Mutex<State>,
    events: Mutex<Sender<Incoming>>,
    /// Every call, method and params, for a test to read what went out.
    #[cfg(test)]
    calls: Mutex<Vec<(String, Value)>>,
}

/// A daemon refusal as the session answers it: the same text, and the typed
/// error `mp_client::session::refusal` reads back.
fn refused(method: &str, code: i32, message: &str) -> anyhow::Error {
    refused_with(method, code, message, None)
}

/// [`refused`] with the refusal's `data`.
fn refused_with(method: &str, code: i32, message: &str, data: Option<Value>) -> anyhow::Error {
    anyhow::Error::new(mp_client::session::Refused {
        method: method.to_string(),
        error: mp_protocol::RpcError {
            code,
            message: message.to_string(),
            data,
        },
    })
}

/// The `order` param of `message.search` and `message.search_server`
/// (PERSO-273): newest when absent, and an unknown one refused as the daemon
/// refuses it.
fn param_order(method: &str, params: &Value) -> Result<mp_protocol::listing::SearchOrder> {
    match params.get("order") {
        None | Some(Value::Null) => Ok(Default::default()),
        Some(order) => serde_json::from_value(order.clone()).map_err(|_| {
            refused(
                method,
                -32602,
                &format!("order is one of newest, oldest, relevance, not {order}"),
            )
        }),
    }
}

/// `hits` by their `date_sort` in `order`; the fixture has no rank, so
/// `relevance` leaves them in the fixture's own order.
fn sort_by_date(order: mp_protocol::listing::SearchOrder, hits: &mut [Value]) {
    if order == mp_protocol::listing::SearchOrder::Relevance {
        return;
    }
    hits.sort_by(|a, b| order.by_date(a["date_sort"].as_str(), b["date_sort"].as_str()));
}

fn param_str<'a>(method: &str, params: &'a Value, key: &str) -> Result<&'a str> {
    params[key]
        .as_str()
        .ok_or_else(|| refused(method, -32602, &format!("missing string param `{key}`")))
}

/// Refuse a parameter outside `allowed`, as the daemon's `only` does.
/// The outbox methods' `row_id`, an integer.
fn param_row_id(method: &str, params: &Value) -> Result<i64> {
    params["row_id"]
        .as_i64()
        .ok_or_else(|| refused(method, -32602, "missing integer param `row_id`"))
}

fn only(method: &str, params: &Value, allowed: &[&str]) -> Result<()> {
    if let Some(extra) = params
        .as_object()
        .and_then(|o| o.keys().find(|k| !allowed.contains(&k.as_str())))
    {
        return Err(refused(
            method,
            -32602,
            &format!("{method} has no {extra} parameter"),
        ));
    }
    Ok(())
}

/// Now, as the unix timestamp an outbox row's `updated` carries.
/// One end of a `calendar.view` range: the instant, its UTC spelling, and
/// the date it falls on in its own offset, which bounds the all-day events.
struct ViewInstant {
    at: time::OffsetDateTime,
    utc: String,
    date: String,
}

fn view_instant(method: &str, raw: &str) -> Result<ViewInstant> {
    use time::format_description::well_known::Rfc3339;
    let at = time::OffsetDateTime::parse(raw, &Rfc3339).map_err(|_| {
        refused(
            method,
            -32602,
            &format!("{raw:?} is not an RFC 3339 instant with an offset"),
        )
    })?;
    let utc = at
        .to_offset(time::UtcOffset::UTC)
        .format(&Rfc3339)
        .map_err(|e| anyhow!("{e}"))?;
    Ok(ViewInstant {
        at,
        utc,
        date: at.date().to_string(),
    })
}

/// Whether `event` overlaps the half-open range `from` to `to`: a timed one
/// by its instants, an all-day one by its dates, the end exclusive.
fn overlaps(event: &CalendarEvent, from: &ViewInstant, to: &ViewInstant) -> bool {
    use time::format_description::well_known::Rfc3339;
    match &event.time {
        CalendarEventTime::Timed { start, end, .. } => {
            let parse = |raw: &str| time::OffsetDateTime::parse(raw, &Rfc3339).ok();
            match (parse(start), parse(end)) {
                (Some(start), Some(end)) => start < to.at && end > from.at,
                _ => false,
            }
        }
        CalendarEventTime::AllDay { start, end } => {
            start.as_str() < to.date.as_str() && end.as_str() > from.date.as_str()
        }
    }
}

/// What `calendar.view` sorts by: the start, a date before any instant of
/// its day.
fn start_key(event: &CalendarEvent) -> &str {
    match &event.time {
        CalendarEventTime::Timed { start, .. } | CalendarEventTime::AllDay { start, .. } => start,
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The `state.invalidate` every change to `account`'s outbox publishes.
fn outbox_invalidate(account: &str) -> Value {
    json!({"resource": format!("outbox:{account}"), "scope": {"query": "counts"}})
}

/// Whole hold seconds left before `deadline`, rounded up like the daemon's.
fn remaining(deadline: Instant, now: Instant, second: Duration) -> u64 {
    let left = deadline.saturating_duration_since(now);
    let nanos = second.as_nanos().max(1);
    left.as_nanos().div_ceil(nanos) as u64
}

/// The RFC3339 UTC instant `after` from now, to the second.
fn rfc3339_in(after: Duration) -> String {
    let secs = (SystemTime::now() + after)
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

impl Fixture {
    /// Load the compiled-in fixtures; events go to `events`.
    pub fn load(events: Sender<Incoming>) -> Result<Fixture> {
        let bootstrap: Value =
            serde_json::from_str(BOOTSTRAP).context("fixtures/bootstrap.json")?;
        // Refuse a fixture the real decoder would refuse.
        serde_json::from_value::<Bootstrap>(bootstrap.clone())
            .context("fixtures/bootstrap.json does not decode as a Bootstrap")?;
        let accounts: Value = serde_json::from_str(ACCOUNTS).context("fixtures/accounts.json")?;
        let messages: BTreeMap<String, BTreeMap<String, Vec<Value>>> =
            serde_json::from_str(MESSAGES).context("fixtures/messages.json")?;
        let seeds: BTreeMap<String, DraftListing> =
            serde_json::from_str(DRAFTS).context("fixtures/drafts.json")?;
        let bodies: BTreeMap<String, String> =
            serde_json::from_str(DRAFT_BODIES).context("fixtures/draft-bodies.json")?;
        let signatures: Value =
            serde_json::from_str(SIGNATURES).context("fixtures/signatures.json")?;
        let calendar: CalendarSeed =
            serde_json::from_str(CALENDAR).context("fixtures/calendar.json")?;
        let server: ServerCalendarSeed =
            serde_json::from_str(CALENDAR_SERVER).context("fixtures/calendar-server.json")?;
        let mut invite_events = BTreeMap::new();
        for (account, rows) in &server.invites {
            for (row, event) in rows {
                let row: i64 = row
                    .parse()
                    .context("fixtures/calendar-server.json's invites keys are row ids")?;
                invite_events.insert((account.clone(), row), event.clone());
            }
        }
        let contacts: BTreeMap<String, Vec<Value>> =
            serde_json::from_str(CONTACTS).context("fixtures/contacts.json")?;
        let config: Value = serde_json::from_str(CONFIG).context("fixtures/config.json")?;
        let mut ics = BTreeMap::new();
        for (key, text) in &calendar.ics {
            let id: i64 = key
                .parse()
                .context("fixtures/calendar.json's ics keys are row ids")?;
            ics.insert(id, text.clone());
        }
        let root = fixture_root();
        seed_drafts(&root, &seeds, &bodies).context("writing the fixture drafts")?;
        seed_signatures(&root, &signatures).context("writing the fixture signatures")?;
        seed_daemon_files(&root).context("writing the fixture's config.toml and log")?;
        let html_by_key: BTreeMap<String, String> =
            serde_json::from_str(HTML).context("fixtures/html.json")?;
        let mut html = BTreeMap::new();
        for (key, body) in html_by_key {
            let id: i64 = key.parse().context("fixtures/html.json keys are row ids")?;
            html.insert(id, body);
        }
        let revision = bootstrap["revision"].as_u64().unwrap_or(1);
        let next_row = messages
            .values()
            .flat_map(|m| m.values().flatten())
            .filter_map(|r| r["id"].as_i64())
            .max()
            .unwrap_or(1000)
            + 1;
        let seeds: Vec<HoldStatus> = serde_json::from_value(bootstrap["snapshot"]["holds"].clone())
            .context("fixtures/bootstrap.json's holds")?;
        let mut state = State {
            bootstrap,
            accounts,
            messages,
            drafts: BTreeMap::new(),
            root,
            signatures,
            blocked: Vec::new(),
            notes: notes::NoteBook::default(),
            editor_opens: Vec::new(),
            opened: Vec::new(),
            home: crate::attachments::home_dir(),
            next_draft: 0,
            html,
            instance: 1,
            revision,
            down: false,
            next_op: 1,
            next_row,
            operations: BTreeMap::new(),
            hit_delay: HIT_DELAY,
            journal: Vec::new(),
            published: BTreeMap::new(),
            drain_requests: BTreeMap::new(),
            drain_delay: DRAIN_DELAY,
            sync_delay: SYNC_DELAY,
            holds: Vec::new(),
            hold_second: Duration::from_secs(1),
            outbox: BTreeMap::new(),
            next_outbox_row: 1,
            send_next: None,
            send_hold_secs: SIMULATED_HOLD_SECS,
            held_sends: BTreeMap::new(),
            send_delay: SEND_DELAY,
            calendar: calendar.events,
            ics,
            invites: BTreeMap::new(),
            server_calendars: server.calendars,
            server_events: server.events,
            server_series: server.series,
            removed_events: BTreeMap::new(),
            reminders: Vec::new(),
            invite_events,
            rsvp_fail: false,
            rsvp_delay: RSVP_DELAY,
            contacts,
            rebuild_refused: false,
            rebuild_delay: REBUILD_DELAY,
            config,
            config_state: "ok".to_string(),
            config_revision: 0,
            password_writes: Vec::new(),
            oauth_logins: BTreeMap::new(),
            staged_sign_ins: BTreeSet::new(),
            device_code_delay: DEVICE_CODE_DELAY,
        };
        state.rescan();
        state.seed_outbox();
        let names: Vec<String> = state.messages.keys().cloned().collect();
        for name in names {
            let counts = state.counts(&name);
            state.published.insert(name, counts);
        }
        // The seeded holds are armed now with the remainder the file gives
        // them; their countdown starts with [`Fixture::start_clock`].
        for seed in seeds {
            let secs = seed.remaining_secs;
            state.arm_hold(seed, secs);
        }
        Ok(Fixture {
            state: Mutex::new(state),
            events: Mutex::new(events),
            #[cfg(test)]
            calls: Mutex::new(Vec::new()),
        })
    }

    /// Start the countdown of the holds the bootstrap fixture seeds.
    ///
    /// Apart from [`Fixture::load`] so a test's event stream carries no tick
    /// it did not ask for; the app calls it once the fixture door is up.
    pub fn start_clock(self: &Arc<Self>) {
        let ids: Vec<String> = self
            .state()
            .holds
            .iter()
            .map(|h| h.status.operation_id.clone())
            .collect();
        for id in ids {
            self.spawn_hold(id);
        }
    }

    /// Drain after `delay` of quiet; a test sets zero.
    #[cfg(test)]
    pub fn set_drain_delay(&self, delay: Duration) {
        self.state().drain_delay = delay;
    }

    /// Complete a sync pass after `delay`; a test sets zero.
    #[cfg(test)]
    pub fn set_sync_delay(&self, delay: Duration) {
        self.state().sync_delay = delay;
    }

    /// Every call so far, method and params.
    #[cfg(test)]
    pub fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    /// How long a send takes once its hold is over; a test sets zero.
    #[cfg(test)]
    pub fn set_send_delay(&self, delay: Duration) {
        self.state().send_delay = delay;
    }

    /// How long an RSVP's submission takes; a test shortens it.
    #[cfg(test)]
    pub fn set_rsvp_delay(&self, delay: Duration) {
        self.state().rsvp_delay = delay;
    }

    /// How long a contact index rebuild takes; a test shortens it.
    #[cfg(test)]
    pub fn set_rebuild_delay(&self, delay: Duration) {
        self.state().rebuild_delay = delay;
    }

    /// How many operations the fixture has started and still knows.
    #[cfg(test)]
    pub fn operation_count(&self) -> usize {
        self.state().operations.len()
    }

    /// `account`'s outbox rows, every state.
    #[cfg(test)]
    pub fn outbox_rows(&self, account: &str) -> Vec<OutboxRow> {
        self.state()
            .outbox
            .get(account)
            .map(|o| o.rows.clone())
            .unwrap_or_default()
    }

    /// Drop the stored plain-text body of one row, as a message the store
    /// holds no readable text for.
    #[cfg(test)]
    pub fn clear_body(&self, account: &str, row_id: i64) {
        let mut s = self.state();
        if let Some((mailbox, i)) = s.locate(account, row_id) {
            if let Some(rows) = s
                .messages
                .get_mut(account)
                .and_then(|b| b.get_mut(&mailbox))
            {
                rows[i]["body"] = Value::Null;
            }
        }
    }

    /// How long one second of a hold lasts; a test shortens it.
    #[cfg(test)]
    pub fn set_hold_second(&self, second: Duration) {
        self.state().hold_second = second;
    }

    fn state(&self) -> MutexGuard<'_, State> {
        match self.state.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Stream server-search hits `delay` apart; a test sets zero.
    #[cfg(test)]
    pub fn set_hit_delay(&self, delay: Duration) {
        self.state().hit_delay = delay;
    }

    /// The instance id the fixture answers as.
    pub fn instance_id(&self) -> String {
        self.state().instance_id()
    }

    fn post(&self, incoming: Incoming) {
        if let Ok(tx) = self.events.lock() {
            let _ = tx.send(incoming);
        }
    }

    /// Commit one event at the next revision and post it.
    fn emit(&self, kind: &str, payload: Value) {
        let mut s = self.state();
        self.emit_locked(&mut s, kind, payload);
    }

    /// [`Fixture::emit`] under a lock the caller holds, so what it decided
    /// under that lock and the event it posts are one step: posting under the
    /// state lock keeps the channel in revision order.
    fn emit_locked(&self, s: &mut State, kind: &str, payload: Value) {
        s.revision += 1;
        let envelope = EventEnvelope {
            instance_id: s.instance_id(),
            revision: s.revision,
            kind: kind.to_string(),
            payload,
        };
        self.post(Incoming::Event(envelope));
    }

    /// Answer one wire method.
    pub fn call(self: &Arc<Self>, method: &str, params: Value) -> Result<Value> {
        #[cfg(test)]
        if let Ok(mut calls) = self.calls.lock() {
            // A password is recorded as the daemon logs it: not at all.
            let mut recorded = params.clone();
            if method == "config.set_password" && recorded.get("value").is_some() {
                recorded["value"] = json!(crate::configuration::REDACTED);
            }
            if method == "config.probe" && recorded.get("password").is_some() {
                recorded["password"] = json!(crate::configuration::REDACTED);
            }
            calls.push((method.to_string(), recorded));
        }
        // Fixture mode skips the handshake, so under test every call is
        // held against the list a real daemon is asked for there, less the
        // fixture's own methods.
        #[cfg(test)]
        assert!(
            crate::connector::REQUIRED_CAPABILITIES.contains(&method),
            "{method} is called but missing from REQUIRED_CAPABILITIES"
        );
        let mut s = self.state();
        if s.down {
            return Err(anyhow!("{method}: the daemon is not reachable"));
        }
        // The daemon's draft queries answer from a fresh directory scan.
        s.rescan();
        match method {
            "state.bootstrap" => Ok(s.bootstrap()),
            "account.list" => Ok(s.accounts.clone()),
            // The daemon's `config.get`: the file it reads, whether it
            // loaded, and the effective configuration, passwords redacted.
            "config.get" => {
                only(method, &params, &[])?;
                Ok(json!({
                    "revision": s.config_revision,
                    "path": s.root.join(CONFIG_FILE).display().to_string(),
                    "state": s.config_state,
                    "config": s.config,
                }))
            }
            // The daemon's `account.credentials`: presence only. A password is
            // there once this fixture stored it, a Graph account's token is
            // taken to be cached and valid, and an account naming the retired
            // `oauth2` mode reports nothing. A kind-less write stored both
            // passwords, and the two are one password (`shared_password`,
            // PERSO-297) unless one is missing or a write of one kind came
            // after it.
            "account.credentials" => {
                only(method, &params, &["account"])?;
                let stored = |account: &str, kind: &str| {
                    s.password_writes.iter().any(|w| {
                        w["account"] == account && (w["kind"] == kind || w["kind"].is_null())
                    })
                };
                let shared = |account: &str| {
                    !(stored(account, "imap") && stored(account, "smtp"))
                        || s.password_writes
                            .iter()
                            .rev()
                            .find(|w| w["account"] == account)
                            .is_some_and(|w| w["kind"].is_null())
                };
                let accounts: Vec<Value> = s.config["accounts"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .filter(|a| params.get("account").is_none_or(|n| a["name"] == *n))
                    .map(|a| {
                        let name = a["name"].as_str().unwrap_or_default();
                        let auth = a["auth_method"].as_str().unwrap_or("password");
                        let auth = if auth.is_empty() { "password" } else { auth };
                        let password = auth == "password";
                        json!({
                            "account": name,
                            "auth_method": auth,
                            "smtp_password": password.then(|| stored(name, "smtp")),
                            "imap_password": password.then(|| stored(name, "imap")),
                            "shared_password": password.then(|| shared(name)),
                            "token": (auth == "graph").then_some("valid"),
                            "missing_scopes": [],
                            "rejected_logins": [],
                        })
                    })
                    .collect();
                Ok(json!({ "accounts": accounts }))
            }
            // The daemon's `config.reload`: the file read again, and either a
            // swap (here always an empty one) or `config.invalid` then
            // `-32007`, with what it served left as it was.
            "config.reload" => {
                only(method, &params, &[])?;
                let path = s.root.join(CONFIG_FILE);
                let text = fs::read_to_string(&path).map_err(|e| {
                    refused(method, -32603, &format!("reading {}: {e}", path.display()))
                })?;
                if let Some(at) = text.lines().position(|l| l.trim() == CONFIG_INVALID_LINE) {
                    let payload = json!({
                        "path": path.display().to_string(),
                        "line": at + 1,
                        "message": CONFIG_INVALID_MESSAGE,
                    });
                    self.emit_locked(&mut s, "config.invalid", payload);
                    return Err(refused(method, -32007, CONFIG_INVALID_MESSAGE));
                }
                s.config_revision += 1;
                let revision = s.config_revision;
                let swap = json!({"added": [], "updated": [], "removed": []});
                let mut changed = swap.clone();
                changed["config_revision"] = json!(revision);
                self.emit_locked(&mut s, "config.changed", changed);
                Ok(swap)
            }
            // The daemon's `config.set_password`, its refusals in its order
            // and words; the value is journaled redacted and goes nowhere. No
            // kind is one password stored as both, the IMAP one first
            // (PERSO-297), journaled once with a null kind.
            "config.set_password" => {
                only(method, &params, &["account", "kind", "value"])?;
                let account = param_str(method, &params, "account")?;
                let kind = match &params["kind"] {
                    Value::Null => None,
                    Value::String(kind) if kind == "smtp" || kind == "imap" => Some(kind.clone()),
                    _ => {
                        return Err(refused(
                            method,
                            -32602,
                            "kind is one of \"smtp\", \"imap\", or absent",
                        ))
                    }
                };
                if !params["value"].is_string() {
                    return Err(refused(
                        method,
                        -32602,
                        "value is a required string parameter",
                    ));
                }
                let known = s.config["accounts"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|c| c["name"] == account));
                if !known {
                    return Err(refused(
                        method,
                        -32005,
                        &format!("no account named {account} is configured"),
                    ));
                }
                if s.config["accounts"].as_array().is_some_and(|a| {
                    a.iter()
                        .any(|c| c["name"] == account && c["auth_method"] == "graph")
                }) {
                    return Err(refused(
                        method,
                        -32602,
                        &format!(
                            "account {account} signs in with Microsoft (auth_method = \"graph\") \
                             and has no password; sign it in with mp config oauth2-login -A {account}"
                        ),
                    ));
                }
                s.password_writes.push(json!({
                    "account": account,
                    "kind": kind,
                    "value": crate::configuration::REDACTED,
                }));
                let kinds: Vec<String> = match &kind {
                    Some(kind) => vec![kind.clone()],
                    None => vec!["imap".into(), "smtp".into()],
                };
                let keys: Vec<String> = kinds
                    .iter()
                    .map(|kind| format!("{kind}-password-{account}"))
                    .collect();
                let mut answer = json!({
                    "stored": true,
                    "account": account,
                    "kinds": kinds,
                    "keys": keys,
                });
                if let Some(kind) = kind {
                    answer["kind"] = json!(kind);
                    answer["key"] = json!(format!("{kind}-password-{account}"));
                }
                Ok(answer)
            }
            // The daemon's `config.add_account`: its refusals in its order
            // and words, then the block appended to config.toml and a swap
            // that starts the account.
            "config.add_account" => {
                only(method, &params, &["account"])?;
                let path = s.root.join(CONFIG_FILE);
                if !path.exists() {
                    return Err(refused(
                        method,
                        -32602,
                        &format!(
                            "there is no configuration at {}; write one with config.init first",
                            path.display()
                        ),
                    ));
                }
                let account = &params["account"];
                if !account.is_object() {
                    return Err(refused(
                        method,
                        -32602,
                        "account is a required object parameter",
                    ));
                }
                let name = param_str(method, account, "name")?;
                if s.configured(name).is_some() {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("an account named {name} is already configured"),
                    ));
                }
                let mut text = fs::read_to_string(&path).map_err(|e| {
                    refused(method, -32603, &format!("reading {}: {e}", path.display()))
                })?;
                text.push('\n');
                text.push_str(&account_toml(account));
                fs::write(&path, text).map_err(|e| {
                    refused(method, -32603, &format!("writing {}: {e}", path.display()))
                })?;
                let name = s.configure_account(account);
                s.staged_sign_ins.remove(&name);
                Ok(s.announce_added(self, &name))
            }
            // The daemon's `config.init`: only where no config.toml exists,
            // which here is after `config_absent`.
            "config.init" => {
                only(
                    method,
                    &params,
                    &["account", "secrets_backend", "theme", "notifications"],
                )?;
                let path = s.root.join(CONFIG_FILE);
                if path.exists() {
                    return Err(refused(
                        method,
                        -32602,
                        &format!(
                            "a configuration already exists at {}; edit it and call config.reload",
                            path.display()
                        ),
                    ));
                }
                let account = &params["account"];
                if !account.is_object() {
                    return Err(refused(
                        method,
                        -32602,
                        "account is a required object parameter",
                    ));
                }
                param_str(method, account, "name")?;
                let mut text = String::new();
                if let Some(theme) = params["theme"].as_str() {
                    text.push_str(&format!("theme = {}\n", json!(theme)));
                }
                if let Some(on) = params["notifications"].as_bool() {
                    text.push_str(&format!("notifications = {on}\n"));
                }
                if let Some(backend) = params["secrets_backend"].as_str() {
                    text.push_str(&format!("secrets_backend = {}\n", json!(backend)));
                }
                text.push_str(&account_toml(account));
                fs::write(&path, text).map_err(|e| {
                    refused(method, -32603, &format!("writing {}: {e}", path.display()))
                })?;
                let name = s.configure_account(account);
                s.staged_sign_ins.remove(&name);
                let mut answer = s.announce_added(self, &name);
                answer["path"] = json!(path.display().to_string());
                Ok(answer)
            }
            // The daemon's `config.oauth2_login`: its three refusals, then an
            // operation whose one progress is the device code and which
            // waits for `oauth_approve` or `oauth_deny`.
            "config.oauth2_login" => {
                only(method, &params, &["account", "candidate"])?;
                let name = param_str(method, &params, "account")?.to_string();
                let candidate = match &params["candidate"] {
                    Value::Null => None,
                    block if block.is_object() => {
                        let named = block["name"].as_str().unwrap_or_default();
                        if named != name {
                            return Err(refused(
                                method,
                                -32602,
                                &format!("the candidate is named {named}, not {name}"),
                            ));
                        }
                        Some(block.clone())
                    }
                    _ => return Err(refused(method, -32602, "candidate is an object parameter")),
                };
                let staged = candidate.is_some();
                let configured = s.configured(&name).cloned();
                let Some(account) = candidate.or(configured) else {
                    return Err(refused(
                        method,
                        -32005,
                        &format!("Account '{name}' not found in config"),
                    ));
                };
                let account = &account;
                match account["auth_method"].as_str() {
                    Some("graph") => {}
                    Some("oauth2") => {
                        return Err(refused(
                            method,
                            -32602,
                            &mp_core::config::retired_oauth2_message(&name),
                        ))
                    }
                    _ => {
                        return Err(refused(
                            method,
                            -32602,
                            &format!(
                                "Account '{name}' uses auth_method = \"password\", not \"graph\". \
                                 Set auth_method = \"graph\" in config.toml to sign in to Microsoft 365."
                            ),
                        ))
                    }
                }
                let oauth2 = &account["oauth2"];
                if !oauth2.is_object() {
                    return Err(refused(
                        method,
                        -32602,
                        &format!(
                            "Account '{name}' requires an [accounts.oauth2] section with client_id and tenant_id."
                        ),
                    ));
                }
                let blank = |k: &str| oauth2[k].as_str().is_none_or(str::is_empty);
                if blank("client_id") || blank("tenant_id") {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("OAuth2 client_id and tenant_id must be set for account '{name}'"),
                    ));
                }
                let id = s.next_operation_id("fixture-oauth");
                s.operations.insert(
                    id.clone(),
                    json!({
                        "operation_id": id, "method": method, "state": "running",
                        "scope": "durable", "progress": null, "result": null, "error": null
                    }),
                );
                s.oauth_logins.insert(id.clone(), (name, staged));
                let delay = s.device_code_delay;
                drop(s);
                let fixture = Arc::clone(self);
                let op = id.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    fixture.report_device_code(&op);
                });
                Ok(json!({"operation_id": id}))
            }
            // The daemon's `config.probe`: its refusals in its order and
            // words, then a verdict on the candidate, never a refusal of
            // the call for what the server said.
            "config.probe" => {
                only(method, &params, &["account", "check", "password"])?;
                let account = &params["account"];
                if !account.is_object() {
                    return Err(refused(
                        method,
                        -32602,
                        "account is a required object parameter",
                    ));
                }
                let name = param_str(method, account, "name")?.to_string();
                if account["auth_method"] == "oauth2" {
                    return Err(refused(
                        method,
                        -32602,
                        &mp_core::config::retired_oauth2_message(&name),
                    ));
                }
                let check = match params["check"].as_str() {
                    Some(c @ ("smtp" | "imap" | "graph" | "mailboxes")) => c,
                    _ => {
                        return Err(refused(
                            method,
                            -32602,
                            "check is one of \"smtp\", \"imap\", \"graph\", \"mailboxes\"",
                        ))
                    }
                };
                let password = match &params["password"] {
                    Value::Null => None,
                    Value::String(p) => Some(p.clone()),
                    _ => return Err(refused(method, -32602, "password is a string parameter")),
                };
                let auth = account["auth_method"].as_str().unwrap_or("password");
                let graph = auth == "graph";
                if graph && matches!(check, "smtp" | "imap") {
                    return Err(refused(
                        method,
                        -32602,
                        &format!(
                            "{name} has auth_method = \"graph\" and no SMTP or IMAP server to test"
                        ),
                    ));
                }
                if !graph && check == "graph" {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("{name} does not use auth_method = \"graph\""),
                    ));
                }
                if auth == "password" && check != "graph" && password.is_none() {
                    return Err(refused(
                        method,
                        -32602,
                        "a password account is probed with its password",
                    ));
                }
                let staged = s.staged_sign_ins.contains(&name);
                if graph && s.configured(&name).is_some() && !staged {
                    return Err(refused(
                        method,
                        -32602,
                        &format!(
                            "{name} is a configured account: a candidate of that name is probed only with \
                             the token its own sign-in staged, never with the configured account's; sign \
                             the candidate in first (config.oauth2_login with candidate), or probe the \
                             configured account through its configured settings"
                        ),
                    ));
                }
                if graph && !staged {
                    return Ok(json!({
                        "ok": false,
                        "error": format!(
                            "no OAuth2 sign-in is staged for the candidate {name}; sign in first"
                        ),
                    }));
                }
                if password.as_deref() == Some(PROBE_WRONG_PASSWORD) {
                    return Ok(json!({"ok": false, "error": probe_refused(check)}));
                }
                if check == "mailboxes" {
                    let names = if graph {
                        PROBE_GRAPH_FOLDERS
                    } else {
                        PROBE_IMAP_MAILBOXES
                    };
                    return Ok(json!({"ok": true, "mailboxes": names}));
                }
                Ok(json!({"ok": true}))
            }
            "diagnostic.log_path" => {
                only(method, &params, &[])?;
                let path = s.root.join(LOGS_DIR).join(FIXTURE_LOG_NAME);
                Ok(json!({"path": path.display().to_string()}))
            }
            "mailbox.list" => {
                let account = param_str(method, &params, "account")?;
                if !s.messages.contains_key(account) {
                    return Err(refused(
                        method,
                        -32005,
                        &format!("account_unknown: {account}"),
                    ));
                }
                Ok(json!({"account": account, "mailboxes": s.mailbox_rows(account)}))
            }
            "message.list" => {
                let account = param_str(method, &params, "account")?;
                let mailbox = param_str(method, &params, "mailbox")?;
                let Some(boxes) = s.messages.get(account) else {
                    return Err(refused(
                        method,
                        -32005,
                        &format!("account_unknown: {account}"),
                    ));
                };
                if mailbox.eq_ignore_ascii_case("drafts") {
                    return Err(refused(method, -32602, "drafts are listed by draft.list"));
                }
                let known = s.mailbox_rows(account).iter().any(|r| r["slug"] == mailbox);
                if !known {
                    return Err(refused(method, -32602, &format!("no mailbox `{mailbox}`")));
                }
                let rows: Vec<Value> = s
                    .noted(account, boxes)
                    .get(mailbox)
                    .map(|rows| rows.iter().map(wire_row).collect())
                    .unwrap_or_default();
                Ok(
                    json!({"account": account, "mailbox": mailbox, "total": rows.len(), "messages": rows}),
                )
            }
            // The daemon streams it; the fixture answers the collected
            // `ConversationListing` at once, which is what the session thread
            // hands the door after the stream.
            "message.list_conversations" => {
                only(method, &params, &["account", "mailbox"])?;
                let account = param_str(method, &params, "account")?;
                let mailbox = param_str(method, &params, "mailbox")?;
                let Some(boxes) = s.messages.get(account) else {
                    return Err(refused(
                        method,
                        -32005,
                        &format!("account_unknown: {account}"),
                    ));
                };
                if mailbox.eq_ignore_ascii_case("drafts") {
                    return Err(refused(method, -32602, "drafts are listed by draft.list"));
                }
                let known = s.mailbox_rows(account).iter().any(|r| r["slug"] == mailbox);
                if !known {
                    return Err(refused(method, -32602, &format!("no mailbox `{mailbox}`")));
                }
                let drafts = s.conversation_drafts(account);
                let boxes = s.noted(account, boxes);
                let listing = conversations::list(account, mailbox, &boxes, &drafts);
                Ok(serde_json::to_value(listing)?)
            }
            "message.thread" => {
                let account = param_str(method, &params, "account")?;
                let row_id = params["row_id"].as_i64().unwrap_or(-1);
                let Some(boxes) = s.messages.get(account) else {
                    return Err(refused(
                        method,
                        -32005,
                        &format!("account_unknown: {account}"),
                    ));
                };
                let drafts = if params["include_drafts"] == true {
                    s.conversation_drafts(account)
                } else {
                    Vec::new()
                };
                let prefer = params["prefer_mailbox"].as_str();
                let boxes = s.noted(account, boxes);
                let thread =
                    conversations::thread(account, &boxes, row_id, prefer, &drafts, FIXTURE_FROM)
                        .ok_or_else(|| {
                        refused(method, -32602, &format!("no message has row_id {row_id}"))
                    })?;
                Ok(serde_json::to_value(thread)?)
            }
            "draft.list" => {
                let account = param_str(method, &params, "account")?;
                let mut listing = s.drafts.get(account).cloned().ok_or_else(|| {
                    refused(method, -32005, &format!("account_unknown: {account}"))
                })?;
                for d in &mut listing.drafts {
                    d.note = s.notes.state_of(account, None, Some(d.id.as_str()));
                }
                Ok(serde_json::to_value(listing)?)
            }
            "draft.create"
            | "draft.attach"
            | "draft.attachments"
            | "draft.detach"
            | "draft.reply"
            | "draft.forward"
            | "draft.create_from_message"
            | "draft.path"
            | "draft.approve"
            | "draft.demote"
            | "draft.validate"
            | "draft.preview"
            | "draft.set_headers"
            | "draft.resolve"
            | "draft.html" => {
                let (answer, events) = s.draft_method(method, &params)?;
                for (kind, payload) in events {
                    self.emit_locked(&mut s, kind, payload);
                }
                Ok(answer)
            }
            "signature.list"
            | "signature.read"
            | "signature.create"
            | "signature.rename"
            | "signature.delete"
            | "signature.set_default" => {
                let (answer, events) = s.signature_method(method, &params)?;
                for (kind, payload) in events {
                    self.emit_locked(&mut s, kind, payload);
                }
                Ok(answer)
            }
            "note.set" | "note.set_many" | "note.list" | "note.get" | "note.done"
            | "note.clear" | "note.clear_done" | "note.export" | "note.handoff" => {
                let (answer, events) = s.note_method(method, &params)?;
                for (kind, payload) in events {
                    self.emit_locked(&mut s, kind, payload);
                }
                Ok(answer)
            }
            "sender.block" | "sender.unblock" | "sender.list" => {
                let (answer, events) = s.sender_method(method, &params)?;
                for (kind, payload) in events {
                    self.emit_locked(&mut s, kind, payload);
                }
                Ok(answer)
            }
            "message.attachments" => {
                let account = param_str(method, &params, "account")?;
                let row = if params["hit"].is_null() {
                    let row_id = params["row_id"].as_i64().unwrap_or(-1);
                    s.row(account, row_id)
                        .ok_or_else(|| {
                            refused(method, -32602, &format!("no message has row_id {row_id}"))
                        })?
                        .1
                        .clone()
                } else {
                    s.hit_row(method, account, &params["hit"])?.1
                };
                Ok(attachment_listing(account, &row))
            }
            "message.get" if !params["hit"].is_null() => {
                let account = param_str(method, &params, "account")?;
                let (mailbox, row) = s.hit_row(method, account, &params["hit"])?;
                Ok(shown(account, &mailbox, &row, params["body"] != false))
            }
            "message.get" => {
                let account = param_str(method, &params, "account")?;
                let row_id = params["row_id"].as_i64().unwrap_or(-1);
                let (mailbox, row) = s.row(account, row_id).ok_or_else(|| {
                    refused(method, -32602, &format!("no message has row_id {row_id}"))
                })?;
                Ok(shown(account, mailbox, row, params["body"] != false))
            }
            "message.html" => {
                let account = param_str(method, &params, "account")?;
                let row_id = params["row_id"].as_i64().unwrap_or(-1);
                let Some((mailbox, row)) = s.row(account, row_id) else {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("no message has row_id {row_id}"),
                    ));
                };
                let Some(body) = s.html.get(&row_id) else {
                    // `text_fallback` (D4): the stored text in the answer
                    // rather than the refusal an older daemon sends.
                    if params["text_fallback"] != true {
                        return Err(refused(method, -32602, "the message has no HTML part"));
                    }
                    let got = shown(account, mailbox, row, true);
                    let mut text = json!({"body_truncated": false});
                    for key in ["body", "body_pending", "body_unavailable"] {
                        if let Some(v) = got.get(key).filter(|v| !v.is_null()) {
                            text[key] = v.clone();
                        }
                    }
                    return Ok(json!({
                        "account": account, "row_id": row_id, "bytes": 0, "html": "",
                        "remote_images": false, "text": text,
                    }));
                };
                let html = rendition(body);
                Ok(json!({
                    "account": account, "row_id": row_id, "bytes": html.len(), "html": html,
                    "remote_images": false,
                }))
            }
            "message.materialise_attachment"
            | "message.materialise_html"
            | "message.materialise_markdown"
            | "message.materialise_eml" => s.materialise(method, &params),
            "message.release_handle" => {
                let handle = param_str(method, &params, "handle")?;
                if handle.is_empty()
                    || !handle
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
                {
                    return Err(refused(
                        method,
                        -32602,
                        "handle is opaque and drawn from [A-Za-z0-9_-]",
                    ));
                }
                let _ = fs::remove_dir_all(s.root.join("handles").join(handle));
                Ok(json!({}))
            }
            "message.fetch" => {
                let (id, end, invalidate) = s.fetch(method, &params)?;
                drop(s);
                match end {
                    Ok(result) => self.settle(&id, "succeeded", Some(result)),
                    Err(message) => self.settle_failed(&id, &message),
                }
                if let Some(resource) = invalidate {
                    self.emit(
                        "state.invalidate",
                        json!({"resource": resource, "scope": {"query": "counts"}}),
                    );
                }
                Ok(json!({"operation_id": id}))
            }
            "message.search" => {
                let account = param_str(method, &params, "account")?;
                let query = params["query"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase();
                if query.chars().all(|c| c.is_ascii_punctuation()) && !query.is_empty() {
                    return Err(refused(method, -32602, "the query has no searchable term"));
                }
                // The daemon's refusal of a term its index has no column for
                // (`to:`, `cc:`, `message-id:`), in its words.
                if let Ok(ast) = mp_core::search::parse(&query) {
                    if let Err(e) = mp_core::search::to_fts(&ast) {
                        return Err(refused(method, -32602, &e.to_string()));
                    }
                }
                let limit = params["limit"]
                    .as_u64()
                    .map(|l| l as usize)
                    .unwrap_or(usize::MAX);
                let order = param_order(method, &params)?;
                let only = params["mailbox"].as_str();
                let Some(boxes) = s.messages.get(account) else {
                    return Err(refused(
                        method,
                        -32005,
                        &format!("account_unknown: {account}"),
                    ));
                };
                let mut hits: Vec<Value> = boxes
                    .iter()
                    .filter(|(mailbox, _)| only.is_none_or(|m| m == mailbox.as_str()))
                    .flat_map(|(mailbox, rows)| rows.iter().map(move |r| (mailbox, r)))
                    .filter(|(_, r)| matches(r, &query))
                    .map(|(mailbox, r)| {
                        let mut hit = wire_row(r);
                        hit["mailbox"] = json!(mailbox);
                        hit
                    })
                    .collect();
                // The daemon sorts before the limit, so the limit keeps the
                // first rows of the order, and echoes it (PERSO-273).
                sort_by_date(order, &mut hits);
                hits.truncate(limit);
                Ok(json!({
                    "account": account, "query": params["query"], "order": order, "hits": hits
                }))
            }
            "message.search_server" => {
                let account = param_str(method, &params, "account")?.to_string();
                let query = params["query"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase();
                let limit = params["limit"].as_u64().unwrap_or(50) as usize;
                // A server gives no score: relevance is answered newest first.
                let order = param_order(method, &params)?.on_server();
                let exclude: Vec<String> = params["exclude_message_ids"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let Some(boxes) = s.messages.get(&account) else {
                    return Err(refused(
                        method,
                        -32005,
                        &format!("account_unknown: {account}"),
                    ));
                };
                let mut hits: Vec<Value> = boxes
                    .iter()
                    .flat_map(|(mailbox, rows)| rows.iter().map(move |r| (mailbox, r)))
                    .filter(|(_, r)| matches(r, &query))
                    .filter(|(_, r)| !exclude.iter().any(|e| r["message_id"] == e.as_str()))
                    .map(|(mailbox, r)| server_hit(&account, mailbox, r))
                    .collect();
                hits.push(server_only_hit(&account, &query));
                // The daemon's cut (PERSO-175): the first `limit` of the
                // order asked for (PERSO-273), and `truncated` when more
                // matched. The survivors stream mailbox by mailbox, and the
                // settle's `hit_order` is what lists them in that order.
                let truncated = hits.len() > limit;
                let mut ranked = hits.clone();
                sort_by_date(order, &mut ranked);
                ranked.truncate(limit);
                hits.retain(|hit| ranked.contains(hit));
                let hit_order: Vec<u64> = ranked
                    .iter()
                    .filter_map(|hit| hits.iter().position(|h| h == hit))
                    .map(|at| at as u64)
                    .collect();
                drop(s);
                Ok(json!({
                    "operation_id": self.start_server_search(
                        account,
                        params["query"].clone(),
                        hits,
                        truncated,
                        order,
                        hit_order,
                    )
                }))
            }
            "operation.status" => {
                let id = param_str(method, &params, "operation_id")?;
                s.operations
                    .get(id)
                    .cloned()
                    .ok_or_else(|| refused(method, -32602, &format!("unknown operation {id}")))
            }
            "operation.cancel" => {
                let id = param_str(method, &params, "operation_id")?.to_string();
                let state = s
                    .operations
                    .get(&id)
                    .map(|o| o["state"].as_str().unwrap_or_default().to_string())
                    .ok_or_else(|| refused(method, -32602, &format!("unknown operation {id}")))?;
                if state != "queued" && state != "running" {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("operation {id} is already {state}"),
                    ));
                }
                drop(s);
                self.settle(&id, "cancelled", None);
                Ok(json!({"operation_id": id, "state": "cancelled"}))
            }
            "message.archive" | "message.delete" | "message.move" | "message.set_flag"
            | "message.set_read" => {
                let answer = s.mutate(method, &params)?;
                drop(s);
                let account = answer["account"].as_str().unwrap_or_default().to_string();
                // `settle: false` asks for the debounced drain; any other
                // value is `mp mail archive`'s blocking contract, drained before
                // the answer.
                if params["settle"] == false {
                    self.request_drain(&account);
                } else {
                    self.drain(&account);
                }
                Ok(answer)
            }
            "draft.discard" => {
                let account = param_str(method, &params, "account")?.to_string();
                let id = param_str(method, &params, "id")?.to_string();
                let force = params["force"] == true;
                s.account_known(method, &account)?;
                let selector = Selector::for_draft(&account, &id).to_string();
                let entry = s.draft(method, &account, &id)?.clone();
                let status = entry.status.clone();
                if status == "approved" && !force {
                    return Err(refused(
                        method,
                        -32602,
                        &format!(
                            "{selector} is approved, a queued send; deleting it drops that send. \
                             Re-run with --force, or demote it first with `mp draft unapprove`."
                        ),
                    ));
                }
                mp_core::draft::retire_draft_files(Path::new(&entry.path))
                    .with_context(|| format!("removing {}", entry.path))?;
                s.rescan();
                drop(s);
                // The daemon's draft watcher sees the file go.
                self.emit(
                    "state.remove",
                    json!({"resource": format!("draft:{account}/{id}")}),
                );
                Ok(json!({"account": account, "id": id, "selector": selector, "status": status}))
            }
            "send.hold_status" => {
                only(method, &params, &["account"])?;
                let listing = s.hold_listing(params["account"].as_str());
                Ok(serde_json::to_value(listing)?)
            }
            "send.cancel_hold" => {
                only(method, &params, &["operation_id"])?;
                let id = param_str(method, &params, "operation_id")?.to_string();
                let Some(status) = s.take_hold(&id) else {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("no hold is running for {id}"),
                    ));
                };
                self.emit_locked(
                    &mut s,
                    KIND_SEND_HOLD_CANCELLED,
                    serde_json::to_value(status)?,
                );
                let revision = s.revision;
                // The daemon cancels the held operation with its hold; a
                // hold the fixture armed for another client has none.
                s.held_sends.remove(&id);
                let awaited = s.operations.contains_key(&id);
                drop(s);
                if awaited {
                    self.settle(&id, "cancelled", None);
                }
                Ok(json!({"cancelled": true, "operation_id": id, "revision": revision}))
            }
            "send.draft" => {
                only(method, &params, &["account", "hold", "id", "selector"])?;
                let account = param_str(method, &params, "account")?.to_string();
                s.account_known(method, &account)?;
                let hold = State::hold_asked(method, &params)?;
                let id = match (params["id"].as_str(), params["selector"].as_str()) {
                    (Some(id), _) => id.to_string(),
                    (None, Some(selector)) => {
                        selector.rsplit('/').next().unwrap_or_default().to_string()
                    }
                    (None, None) => {
                        return Err(refused(
                            method,
                            -32602,
                            "send.draft sends one draft: name it with selector (or id)",
                        ))
                    }
                };
                let entry = s.draft(method, &account, &id)?.clone();
                let what =
                    hold.then(|| (entry.id.clone(), entry.subject.clone().unwrap_or_default()));
                let work = SendWork::Draft {
                    account: account.clone(),
                    id,
                };
                let (op, held) = s.start_send(method, what, &account, work.clone());
                self.answer_send(s, op, held, work)
            }
            "send.approved" => {
                only(method, &params, &["account", "hold"])?;
                let account = param_str(method, &params, "account")?.to_string();
                s.account_known(method, &account)?;
                let hold = State::hold_asked(method, &params)?;
                // The batch's hold names the first draft it would send; a
                // batch with nothing in it arms none.
                let what = if hold {
                    s.approved_drafts(&account)
                        .first()
                        .map(|d| (d.id.clone(), d.subject.clone().unwrap_or_default()))
                } else {
                    None
                };
                let work = SendWork::Approved {
                    account: account.clone(),
                };
                let (op, held) = s.start_send(method, what, &account, work.clone());
                self.answer_send(s, op, held, work)
            }
            "message.ics" => {
                let account = param_str(method, &params, "account")?;
                s.account_ready(method, account)?;
                let row_id = params["row_id"].as_i64().unwrap_or(-1);
                let listed = s
                    .calendar
                    .get(account)
                    .is_some_and(|events| events.iter().any(|e| e.row_id == row_id));
                if s.row(account, row_id).is_none() && !listed {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("no message has row_id {row_id}"),
                    ));
                }
                let ics = s
                    .ics
                    .get(&row_id)
                    .map_or(Value::Null, |text| json!(base64(text.as_bytes())));
                Ok(json!({"account": account, "row_id": row_id, "ics": ics}))
            }
            "message.invite" => {
                only(
                    method,
                    &params,
                    &["account", "id", "mailbox", "row_id", "selector"],
                )?;
                let account = param_str(method, &params, "account")?;
                s.account_ready(method, account)?;
                let row_id = params["row_id"].as_i64().unwrap_or(-1);
                if !s.holds_row(account, row_id) {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("no message has row_id {row_id}"),
                    ));
                }
                let event = s
                    .invite_event(account, row_id)
                    .map_or(Value::Null, |e| serde_json::to_value(e).unwrap_or_default());
                let event_id = if event.is_null() {
                    None
                } else {
                    s.invite_events.get(&(account.to_string(), row_id)).cloned()
                };
                Ok(json!({
                    "account": account, "row_id": row_id, "event": event, "event_id": event_id
                }))
            }
            "calendar.rsvp" => {
                only(
                    method,
                    &params,
                    &["account", "mailbox", "response", "row_id", "selector"],
                )?;
                let account = param_str(method, &params, "account")?.to_string();
                s.account_known(method, &account)?;
                // `ANO-4` before anything else, as the daemon's plan has it:
                // the desktop's probe sends `{account}` alone.
                if s.backend(&account) == "graph" {
                    return Err(refused(method, -32602, GRAPH_RSVP_REFUSAL));
                }
                let response = param_str(method, &params, "response")?.to_string();
                let status = match response.as_str() {
                    "accept" => "accepted",
                    "tentative" => "tentative",
                    "decline" => "declined",
                    other => {
                        return Err(refused(
                            method,
                            -32602,
                            &format!(
                                "response is one of \"accept\", \"tentative\", \"decline\", not {other:?}"
                            ),
                        ))
                    }
                };
                let row_id = params["row_id"].as_i64().ok_or_else(|| {
                    refused(
                        method,
                        -32602,
                        "the fixture addresses an RSVP by row_id, which is an integer",
                    )
                })?;
                s.account_ready(method, &account)?;
                if !s.holds_row(&account, row_id) {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("{account} holds no message with row id {row_id}"),
                    ));
                }
                let selector = s.row(&account, row_id).map_or_else(
                    || format!("mp://{account}/inbox/fixture-row-{row_id}"),
                    |(_, r)| r["selector"].as_str().unwrap_or_default().to_string(),
                );
                let Some(event) = s.invite_event(&account, row_id) else {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("{selector} carries no invitation to reply to"),
                    ));
                };
                let id = s.next_operation_id("fixture-rsvp");
                s.operations.insert(
                    id.clone(),
                    json!({
                        "operation_id": id, "method": method, "state": "running",
                        "scope": "durable", "progress": null, "result": null, "error": null
                    }),
                );
                let fail = std::mem::take(&mut s.rsvp_fail);
                let delay = s.rsvp_delay;
                drop(s);
                let reply = RsvpReply {
                    account,
                    row_id,
                    selector,
                    response,
                    status,
                    event,
                };
                let fixture = Arc::clone(self);
                let op = id.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    if fixture.running(&op) {
                        fixture.finish_rsvp(&op, reply, fail);
                    }
                });
                Ok(json!({"operation_id": id}))
            }
            "calendar.list" => {
                only(method, &params, &["account"])?;
                let account = params["account"].as_str();
                if let Some(account) = account {
                    s.account_known(method, account)?;
                }
                let calendars: Vec<&CalendarInfo> = s
                    .server_calendars
                    .iter()
                    .filter(|c| account.is_none_or(|a| c.account == a))
                    .collect();
                Ok(json!({"calendars": calendars}))
            }
            "calendar.freebusy" => {
                only(
                    method,
                    &params,
                    &[
                        "account",
                        "addresses",
                        "end",
                        "interval_minutes",
                        "start",
                        "zone",
                    ],
                )?;
                let request: mp_protocol::calendar::CalendarFreeBusyParams =
                    serde_json::from_value(params.clone())
                        .map_err(|e| refused(method, -32602, &format!("calendar.freebusy: {e}")))?;
                let account = request.account.clone();
                s.account_ready(method, &account)?;
                let serves = s
                    .server_calendars
                    .iter()
                    .any(|c| c.account == account && c.features.iter().any(|f| f == "free-busy"));
                if !serves {
                    return Err(refused(
                        method,
                        -32602,
                        &format!(
                            "{account} has no calendar backend, so there is no server to ask \
                             for free/busy; free/busy needs an account whose calendar mp reads \
                             from the server"
                        ),
                    ));
                }
                let berlin = mp_core::calendar_model::parse_zone("Europe/Berlin")
                    .ok_or_else(|| refused(method, -32603, "no Europe/Berlin zone"))?;
                let query = mp_core::calendar_freebusy::resolve_query(
                    &request,
                    FIXTURE_OWN_ADDRESS,
                    berlin,
                )
                .map_err(|why| refused(method, -32602, &why))?;
                let own: Vec<CalendarEvent> = s
                    .server_events
                    .iter()
                    .filter(|e| e.account == account)
                    .cloned()
                    .collect();
                let result = fixture_free_busy(&account, &query, &own);
                let id = s.next_operation_id("fixture-freebusy");
                s.operations.insert(
                    id.clone(),
                    json!({
                        "operation_id": id, "method": method, "state": "running",
                        "scope": "client_scoped", "progress": null, "result": null, "error": null
                    }),
                );
                drop(s);
                self.settle(&id, "succeeded", Some(result));
                Ok(json!({"operation_id": id}))
            }
            "calendar.reminders" => {
                only(method, &params, &["accounts"])?;
                Ok(json!({"reminders": s.reminders}))
            }
            "calendar.dismiss_reminder" | "calendar.snooze_reminder" => {
                let snooze = method == "calendar.snooze_reminder";
                if snooze {
                    only(method, &params, &["account", "event", "minutes"])?;
                } else {
                    only(method, &params, &["account", "event"])?;
                }
                let account = param_str(method, &params, "account")?.to_string();
                let event = param_str(method, &params, "event")?.to_string();
                s.account_ready(method, &account)?;
                if !s
                    .server_events
                    .iter()
                    .any(|e| e.account == account && e.id == event)
                {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("{account} has no event {event}"),
                    ));
                }
                s.reminders
                    .retain(|r| !(r.account == account && r.event == event));
                self.emit_locked(
                    &mut s,
                    "calendar.reminders_changed",
                    json!({"account": account}),
                );
                Ok(if snooze {
                    json!({"account": account, "event": event, "until": "2026-07-07T09:05:00Z"})
                } else {
                    json!({"account": account, "event": event})
                })
            }
            "calendar.set_visibility" => {
                only(method, &params, &["account", "calendar", "visible"])?;
                let account = param_str(method, &params, "account")?.to_string();
                let calendar = param_str(method, &params, "calendar")?.to_string();
                let visible = params["visible"].as_bool().ok_or_else(|| {
                    refused(method, -32602, "visible is a required boolean parameter")
                })?;
                s.account_ready(method, &account)?;
                let Some(listed) = s
                    .server_calendars
                    .iter_mut()
                    .find(|c| c.account == account && c.id == calendar)
                else {
                    return Err(refused(
                        method,
                        -32602,
                        &format!("{account} has no calendar {calendar}; calendar.list names them"),
                    ));
                };
                listed.visible = visible;
                self.emit_locked(&mut s, "calendar.changed", json!({"account": account}));
                Ok(json!({"account": account, "calendar": calendar, "visible": visible}))
            }
            "calendar.view" => {
                only(
                    method,
                    &params,
                    &[
                        "accounts",
                        "calendars",
                        "end",
                        "include_hidden",
                        "start",
                        "zone",
                    ],
                )?;
                let from = view_instant(method, param_str(method, &params, "start")?)?;
                let to = view_instant(method, param_str(method, &params, "end")?)?;
                let names = |key: &str| -> Option<Vec<String>> {
                    serde_json::from_value(params[key].clone()).ok()
                };
                let accounts = names("accounts");
                let calendars = names("calendars");
                let include_hidden = params["include_hidden"].as_bool().unwrap_or(false);
                let zone = params["zone"]
                    .as_str()
                    .unwrap_or("Europe/Berlin")
                    .to_string();
                let shown = |e: &CalendarEvent| {
                    accounts.as_ref().is_none_or(|a| a.contains(&e.account))
                        && calendars.as_ref().is_none_or(|c| c.contains(&e.calendar))
                        && s.server_calendars.iter().any(|c| {
                            c.account == e.account
                                && c.id == e.calendar
                                && (include_hidden || c.visible)
                        })
                        && overlaps(e, &from, &to)
                };
                let mut events: Vec<CalendarEvent> = s
                    .server_events
                    .iter()
                    .filter(|e| shown(e))
                    .cloned()
                    .collect();
                events.sort_by(|a, b| start_key(a).cmp(start_key(b)));
                Ok(json!({
                    "range": {"start": from.utc, "end": to.utc},
                    "zone": zone,
                    "window": {"start": SERVER_WINDOW.0, "end": SERVER_WINDOW.1},
                    "events": events,
                }))
            }
            "event.respond" => {
                only(
                    method,
                    &params,
                    &[
                        "account",
                        "comment",
                        "event",
                        "proposed_time",
                        "response",
                        "send_response",
                    ],
                )?;
                let account = param_str(method, &params, "account")?.to_string();
                let event = param_str(method, &params, "event")?.to_string();
                let response = param_str(method, &params, "response")?.to_string();
                let proposal: Option<mp_protocol::calendar::EventProposedTime> =
                    match params.get("proposed_time").filter(|p| !p.is_null()) {
                        Some(raw) => Some(serde_json::from_value(raw.clone()).map_err(|e| {
                            refused(method, -32602, &format!("event.respond: {e}"))
                        })?),
                        None => None,
                    };
                s.account_ready(method, &account)?;
                let status = match response.as_str() {
                    "accept" => "accepted",
                    "tentative" => "tentative",
                    "decline" => "declined",
                    other => {
                        return Err(refused(
                            method,
                            -32602,
                            &format!(
                                "response is one of \"accept\", \"tentative\", \"decline\", not {other:?}"
                            ),
                        ))
                    }
                };
                if proposal.is_some() && response == "accept" {
                    return Err(refused(method, -32602, PROPOSAL_WITH_ACCEPT_REFUSAL));
                }
                let held = s.server_event(method, &account, &event)?;
                let imip = event.starts_with(IMIP_EVENT_PREFIX);
                if proposal.is_some() && imip {
                    return Err(refused(method, -32602, IMIP_PROPOSAL_REFUSAL));
                }
                let send_response = params["send_response"].as_bool().unwrap_or(true);
                if !send_response && imip {
                    return Err(refused(method, -32602, IMIP_SILENT_REFUSAL));
                }
                let comment = params["comment"]
                    .as_str()
                    .map(str::trim)
                    .filter(|c| !c.is_empty())
                    .map(str::to_string);
                if !send_response && proposal.is_some() {
                    return Err(refused(method, -32602, SILENT_PROPOSAL_REFUSAL));
                }
                if !send_response && comment.is_some() {
                    return Err(refused(method, -32602, SILENT_COMMENT_REFUSAL));
                }
                let proposed_time = match &proposal {
                    Some(proposal) => Some(proposed_slot(method, &held, proposal)?),
                    None => None,
                };
                let id = s.next_operation_id("fixture-respond");
                s.operations.insert(
                    id.clone(),
                    json!({
                        "operation_id": id, "method": method, "state": "running",
                        "scope": "durable", "progress": null, "result": null, "error": null
                    }),
                );
                let fail = std::mem::take(&mut s.rsvp_fail);
                let delay = s.rsvp_delay;
                drop(s);
                let answer = EventAnswer {
                    account,
                    event,
                    response,
                    status,
                    comment,
                    send_response,
                    proposed_time,
                };
                let fixture = Arc::clone(self);
                let op = id.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    if fixture.running(&op) {
                        fixture.finish_respond(&op, answer, fail);
                    }
                });
                Ok(json!({"operation_id": id}))
            }
            "event.create" => {
                only(
                    method,
                    &params,
                    &["account", "calendar", "event", "transaction_id"],
                )?;
                let request: mp_protocol::calendar::EventCreateParams =
                    serde_json::from_value(params.clone())
                        .map_err(|e| refused(method, -32602, &format!("event.create: {e}")))?;
                let account = request.account.clone();
                s.account_ready(method, &account)?;
                let refusal = |message: &str| refused(method, -32602, message);
                let berlin = mp_core::calendar_model::parse_zone("Europe/Berlin")
                    .ok_or_else(|| refused(method, -32603, "no Europe/Berlin zone"))?;
                let input = mp_core::calendar_write::resolve_input(&request.event, berlin)
                    .map_err(|why| refusal(&why))?;
                let calendar = s
                    .server_calendars
                    .iter()
                    .filter(|c| c.account == account && c.features.iter().any(|f| f == "write"))
                    .find(|c| match request.calendar.as_deref() {
                        Some(id) => c.id == id,
                        None => c.is_default,
                    })
                    .cloned()
                    .ok_or_else(|| {
                        refusal(&format!(
                            "{account} has no calendar {} that takes new events",
                            request.calendar.as_deref().unwrap_or("by default")
                        ))
                    })?;
                if !calendar.can_edit {
                    return Err(refusal(&format!(
                        "The calendar {} of {account} is read-only",
                        calendar.name
                    )));
                }
                let id = s.next_operation_id("fixture-create");
                let transaction_id = request
                    .transaction_id
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| format!("mp-{id}"));
                let made_series = s
                    .server_series
                    .iter()
                    .find(|seed| {
                        seed.master.account == account
                            && seed.master.transaction_id.as_deref()
                                == Some(transaction_id.as_str())
                    })
                    .map(|seed| seed.master.clone());
                let existing = s
                    .server_events
                    .iter()
                    .find(|e| {
                        e.account == account
                            && e.series_master_id.is_none()
                            && e.transaction_id.as_deref() == Some(transaction_id.as_str())
                    })
                    .cloned();
                let event = match (made_series, existing) {
                    (Some(master), _) => master,
                    (None, Some(event)) => event,
                    (None, None) if input.recurrence.is_some() => {
                        let rule = input.recurrence.clone().expect("checked above");
                        let mut master = created_event(
                            &calendar,
                            &format!("AAMk-{id}"),
                            &input,
                            &transaction_id,
                        )
                        .map_err(|e| refused(method, -32603, &format!("{e:#}")))?;
                        master.kind = "series-master".into();
                        master.recurrence = Some(rule.describe());
                        let wire = mp_core::calendar_write::recurrence_to_wire(&rule);
                        s.server_events.extend(expanded_occurrences(&master, &wire));
                        s.server_series.push(SeriesSeed {
                            master: master.clone(),
                            recurrence: Some(wire),
                        });
                        self.emit_locked(&mut s, "calendar.changed", json!({"account": account}));
                        master
                    }
                    (None, None) => {
                        let event = created_event(
                            &calendar,
                            &format!("AAMk-{id}"),
                            &input,
                            &transaction_id,
                        )
                        .map_err(|e| refused(method, -32603, &format!("{e:#}")))?;
                        s.server_events.push(event.clone());
                        self.emit_locked(&mut s, "calendar.changed", json!({"account": account}));
                        event
                    }
                };
                s.operations.insert(
                    id.clone(),
                    json!({
                        "operation_id": id, "method": method, "state": "running",
                        "scope": "durable", "progress": null, "result": null, "error": null
                    }),
                );
                let delay = s.rsvp_delay;
                drop(s);
                let invited: Vec<String> =
                    event.attendees.iter().map(|a| a.email.clone()).collect();
                let result = json!({
                    "account": account, "event": event,
                    "transaction_id": transaction_id, "invited": invited,
                });
                let fixture = Arc::clone(self);
                let op = id.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    if fixture.running(&op) {
                        fixture.settle(&op, "succeeded", Some(result));
                    }
                });
                Ok(json!({"operation_id": id, "transaction_id": transaction_id}))
            }
            "event.get" => {
                only(method, &params, &["account", "event"])?;
                let account = param_str(method, &params, "account")?.to_string();
                let id = param_str(method, &params, "event")?.to_string();
                s.account_ready(method, &account)?;
                s.event_get(method, &account, &id)
            }
            "event.update" | "event.cancel" | "event.delete" => {
                let keys: &[&str] = match method {
                    "event.update" => &["account", "event", "fields", "scope"],
                    "event.cancel" => &["account", "comment", "event", "scope"],
                    _ => &["account", "event", "scope"],
                };
                only(method, &params, keys)?;
                let account = param_str(method, &params, "account")?.to_string();
                let id = param_str(method, &params, "event")?.to_string();
                s.account_ready(method, &account)?;
                let refusal = |message: String| refused(method, -32602, &message);
                // An invitation mail the account organised is updated or
                // cancelled by mail, as the daemon does (PERSO-204); any
                // other is only answered.
                if id.starts_with(IMIP_EVENT_PREFIX) {
                    if method == "event.delete" {
                        return Err(refusal(format!(
                            "{id} is an invitation mail's event, which {method} does not \
                             reach: its organizer cancels it (event.cancel) and an attendee \
                             answers it (event.respond)"
                        )));
                    }
                    let mail = s
                        .server_events
                        .iter()
                        .find(|e| e.account == account && e.id == id)
                        .cloned()
                        .ok_or_else(|| {
                            refusal(format!(
                                "{account} has no event {id} (an older version of an \
                                 invitation, or no invitation at all)"
                            ))
                        })?;
                    if !mail.is_organizer {
                        return Err(refusal(format!(
                            "{} was organised by {}, not by {account}: only its organizer \
                             changes or cancels it, and an invitation you were sent can only \
                             be answered (event.respond)",
                            mail.summary,
                            mail.organizer
                                .as_ref()
                                .map_or("someone else", |o| o.email.as_str())
                        )));
                    }
                    if mail.cancelled {
                        return Err(refusal(format!(
                            "{} is cancelled already; there is nothing left to change",
                            mail.summary
                        )));
                    }
                }
                // The daemon's counted-as-done retry: a repeat of the cancel or
                // delete that already took the event off the server settles
                // with that call's result and reaches the server no more; a
                // different method or an id never removed is still refused.
                let held = s
                    .server_events
                    .iter()
                    .any(|e| e.account == account && e.id == id)
                    || s.series_master(&account, &id).is_some();
                let scope = params["scope"].as_str();
                let retried = s
                    .removed_events
                    .get(&(account.clone(), id.clone()))
                    .filter(|(removed_by, result)| {
                        !held
                            && removed_by == method
                            && scope.is_none_or(|scope| result["scope"] == scope)
                    })
                    .map(|(_, result)| result.clone());
                let result = match retried {
                    Some(result) => result,
                    None => {
                        let result = s.change_server_event(method, &account, &id, &params)?;
                        if method != "event.update" {
                            s.removed_events.insert(
                                (account.clone(), id.clone()),
                                (method.to_string(), result.clone()),
                            );
                        }
                        result
                    }
                };
                self.emit_locked(&mut s, "calendar.changed", json!({"account": account}));
                let op = s.next_operation_id("fixture-change");
                s.operations.insert(
                    op.clone(),
                    json!({
                        "operation_id": op, "method": method, "state": "running",
                        "scope": "durable", "progress": null, "result": null, "error": null
                    }),
                );
                let delay = s.rsvp_delay;
                drop(s);
                let fixture = Arc::clone(self);
                let settling = op.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    if fixture.running(&settling) {
                        fixture.settle(&settling, "succeeded", Some(result));
                    }
                });
                Ok(json!({"operation_id": op}))
            }
            "send.invite" => {
                only(
                    method,
                    &params,
                    &[
                        "account",
                        "cc",
                        "description",
                        "duration",
                        "end",
                        "location",
                        "no_signature",
                        "request_id",
                        "signature",
                        "start",
                        "subject",
                        "to",
                        "uid",
                    ],
                )?;
                let account = param_str(method, &params, "account")?.to_string();
                s.account_known(method, &account)?;
                let text = |key: &str| {
                    params[key]
                        .as_str()
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_string)
                };
                // `plan_invite`'s order: the account first, then the
                // subject, the start, the times and the recipients.
                let refusal = |message: &str| refused(method, -32602, message);
                if s.backend(&account) == "graph" {
                    return Err(refusal(GRAPH_INVITE_REFUSAL));
                }
                let subject =
                    text("subject").ok_or_else(|| refusal("An invitation needs a summary"))?;
                let start = text("start").ok_or_else(|| refusal("An invitation needs a start"))?;
                let (end, duration) = (text("end"), text("duration"));
                match (&end, &duration) {
                    (Some(_), Some(_)) => {
                        return Err(refusal(
                            "Provide exactly one of --end or --duration, not both",
                        ))
                    }
                    (None, None) => return Err(refusal("An invite needs --end or --duration")),
                    _ => {}
                }
                let mut recipients = recipients_of(text("to").as_deref(), "To");
                recipients.extend(recipients_of(text("cc").as_deref(), "Cc"));
                if recipients.is_empty() {
                    return Err(refusal(
                        "An invitation by mail needs at least one attendee: --to or --cc",
                    ));
                }
                let id = s.next_operation_id("fixture-invite");
                s.operations.insert(
                    id.clone(),
                    json!({
                        "operation_id": id, "method": method, "state": "running",
                        "scope": "durable", "progress": null, "result": null, "error": null
                    }),
                );
                let fail = s.send_next == Some(SendSimulation::Fail);
                if fail {
                    s.send_next = None;
                }
                let delay = s.send_delay;
                drop(s);
                let invite = InviteSend {
                    account,
                    subject,
                    start,
                    end,
                    location: text("location"),
                    recipients,
                };
                let fixture = Arc::clone(self);
                let op = id.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    if fixture.running(&op) {
                        fixture.finish_invite(&op, invite, fail);
                    }
                });
                Ok(json!({"operation_id": id}))
            }
            "contact.search" => {
                only(method, &params, &["account", "limit", "query"])?;
                let account = param_str(method, &params, "account")?;
                s.account_ready(method, account)?;
                let query = params["query"].as_str().unwrap_or_default().to_string();
                let limit = params["limit"]
                    .as_u64()
                    .map_or(CONTACT_SEARCH_LIMIT, |n| n as usize);
                let contacts = contact_matches(
                    s.contacts.get(account).map_or(&[][..], Vec::as_slice),
                    &query,
                    limit,
                );
                Ok(json!({
                    "account": account, "query": query, "contacts": contacts, "rebuild": null
                }))
            }
            // The daemon's `contact.vcard_draft`: the draft `draft.create`
            // writes, the contact's vCard under `_vcards/` beside it, and the
            // `draft.attach` of its path, in the daemon's order and words.
            "contact.vcard_draft" => {
                only(
                    method,
                    &params,
                    &["account", "address", "display_name", "name"],
                )?;
                let account = param_str(method, &params, "account")?.to_string();
                let name = param_str(method, &params, "name")?.to_string();
                let address = params["address"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if address.is_empty() {
                    return Err(refused(
                        method,
                        -32602,
                        "A vCard needs the contact's address",
                    ));
                }
                let display_name = params["display_name"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let shown = if display_name.is_empty() {
                    address.split('@').next().unwrap_or(&address).to_string()
                } else {
                    display_name.clone()
                };
                let headers = json!({
                    "to": mp_core::addresses::format_recipient(&display_name, &address),
                    "cc": "", "bcc": "",
                    "subject": format!("Contact: {shown}"),
                });
                let create = json!({
                    "account": account, "name": name, "no_signature": true, "headers": headers
                });
                let (draft, events) = s.draft_method("draft.create", &create)?;
                for (kind, payload) in events {
                    self.emit_locked(&mut s, kind, payload);
                }
                let draft_path = PathBuf::from(draft["path"].as_str().unwrap_or_default());
                let dir = draft_path
                    .parent()
                    .map(|d| d.join("_vcards"))
                    .ok_or_else(|| refused(method, -32603, "the draft has no directory"))?;
                fs::create_dir_all(&dir)?;
                let contact = mp_core::contacts::Contact {
                    address: address.clone(),
                    display_name: display_name.clone(),
                    sent_to: 0,
                    sent_cc: 0,
                    received: 0,
                    first_seen: String::new(),
                    last_seen: String::new(),
                    source: mp_core::contacts::ContactSource::default(),
                };
                let stem = mp_core::contacts::vcard_file_stem(&contact);
                let mut vcf = dir.join(format!("{stem}.vcf"));
                let mut n = 1usize;
                while vcf.exists() {
                    vcf = dir.join(format!("{stem}-{n}.vcf"));
                    n += 1;
                }
                fs::write(&vcf, mp_core::contacts::contact_to_vcard(&contact))?;
                let vcf = vcf.display().to_string();
                let attach = json!({"account": account, "id": draft["id"], "path": vcf});
                let (_, events) = s.draft_method("draft.attach", &attach)?;
                for (kind, payload) in events {
                    self.emit_locked(&mut s, kind, payload);
                }
                Ok(json!({"draft": draft, "vcf": vcf}))
            }
            "contact.rebuild" => {
                only(method, &params, &["account"])?;
                let account = param_str(method, &params, "account")?.to_string();
                s.account_known(method, &account)?;
                let id = s.next_operation_id("fixture-rebuild");
                s.operations.insert(
                    id.clone(),
                    json!({
                        "operation_id": id, "method": method, "state": "running",
                        "scope": "durable", "progress": null, "result": null, "error": null
                    }),
                );
                let refused = std::mem::take(&mut s.rebuild_refused);
                let delay = s.rebuild_delay;
                let indexed = s.contacts.get(&account).map_or(0, Vec::len) as u64;
                let cache_path = s
                    .root
                    .join("accounts")
                    .join(&account)
                    .join("contacts-cache.json")
                    .display()
                    .to_string();
                let progress = json!({
                    "operation_id": id, "phase": "contacts", "done": 0,
                    "total": null, "message": account
                });
                if let Some(o) = s.operations.get_mut(&id) {
                    o["progress"] = json!({
                        "phase": "contacts", "done": 0, "total": null, "message": account
                    });
                }
                self.emit_locked(&mut s, KIND_OPERATION_PROGRESS, progress);
                drop(s);
                let (contacts, kept, saved) = if refused {
                    (REFUSED_REBUILD_FOUND, indexed, "refused_shrunk")
                } else {
                    (indexed, 0, "written")
                };
                let result = json!({
                    "account": account, "contacts": contacts, "kept": kept,
                    "saved": saved, "cache_path": cache_path
                });
                let fixture = Arc::clone(self);
                let op = id.clone();
                let written = saved == "written";
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    if fixture.running(&op) {
                        // The daemon announces a written index to every
                        // client before the rebuild settles.
                        if written {
                            fixture.emit(
                                "contact.changed",
                                json!({"account": account, "contacts": contacts}),
                            );
                        }
                        fixture.settle(&op, "succeeded", Some(result));
                    }
                });
                Ok(json!({"operation_id": id}))
            }
            "send.outbox_list" => {
                only(method, &params, &["account"])?;
                let account = param_str(method, &params, "account")?;
                s.account_known(method, account)?;
                Ok(serde_json::to_value(s.outbox_listing(account))?)
            }
            "send.outbox_retry" => {
                only(method, &params, &["account", "row_id"])?;
                let account = param_str(method, &params, "account")?.to_string();
                s.account_known(method, &account)?;
                let row_id = param_row_id(method, &params)?;
                s.rearm(method, &account, row_id)?;
                self.emit_locked(&mut s, "state.invalidate", outbox_invalidate(&account));
                let id = s.next_operation_id("fixture-op");
                s.operations.insert(
                    id.clone(),
                    json!({
                        "operation_id": id, "method": method, "state": "running",
                        "scope": "durable", "progress": null, "result": null, "error": null
                    }),
                );
                let delay = s.send_delay;
                drop(s);
                let fixture = Arc::clone(self);
                let op = id.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    if !fixture.running(&op) {
                        return;
                    }
                    let outcome = {
                        let mut s = fixture.state();
                        let outcome = s.finish_retry(&account, row_id);
                        fixture.emit_locked(
                            &mut s,
                            "state.invalidate",
                            outbox_invalidate(&account),
                        );
                        outcome
                    };
                    let result = serde_json::to_value(outcome).unwrap_or_default();
                    fixture.settle(&op, "succeeded", Some(result));
                });
                Ok(json!({"operation_id": id}))
            }
            "send.outbox_discard" => {
                only(method, &params, &["account", "row_id"])?;
                let account = param_str(method, &params, "account")?.to_string();
                s.account_known(method, &account)?;
                let row_id = param_row_id(method, &params)?;
                let message_id = s.discard_outbox_row(method, &account, row_id)?;
                self.emit_locked(&mut s, "state.invalidate", outbox_invalidate(&account));
                Ok(json!({
                    "discarded": true, "row_id": row_id, "message_id": message_id,
                    "revision": s.revision
                }))
            }
            "sync.quick" | "sync.full" => {
                let allowed: &[&str] = if method == "sync.quick" {
                    &["account", "limit", "mailbox", "dry_run"]
                } else {
                    &["account", "mailbox", "dry_run"]
                };
                only(method, &params, allowed)?;
                let account = param_str(method, &params, "account")?.to_string();
                s.account_known(method, &account)?;
                let id = s.next_operation_id("fixture-op");
                s.operations.insert(
                    id.clone(),
                    json!({
                        "operation_id": id, "method": method, "state": "running",
                        "scope": "durable", "progress": null, "result": null, "error": null
                    }),
                );
                let delay = s.sync_delay;
                drop(s);
                let fixture = Arc::clone(self);
                let op = id.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(delay);
                    if fixture.running(&op) {
                        fixture.complete_sync(&op, &account);
                    }
                });
                Ok(json!({"operation_id": id}))
            }
            other => Err(refused(other, -32601, "method not found")),
        }
    }

    /// Answer a started send the daemon's way: with a hold, `held: true` and
    /// its `send.hold_started` (the countdown runs off the hold table, and
    /// the fire runs the send); without one, the send runs now.
    fn answer_send(
        self: &Arc<Self>,
        mut s: MutexGuard<'_, State>,
        op: String,
        held: Option<HoldStatus>,
        work: SendWork,
    ) -> Result<Value> {
        match held {
            Some(status) => {
                self.emit_locked(
                    &mut s,
                    KIND_SEND_HOLD_STARTED,
                    serde_json::to_value(status)?,
                );
                drop(s);
                self.spawn_hold(op.clone());
                Ok(json!({"operation_id": op, "held": true}))
            }
            None => {
                drop(s);
                self.run_send(op.clone(), work);
                Ok(json!({"operation_id": op}))
            }
        }
    }

    /// Run a send whose hold is over (or that had none), off the caller's
    /// thread after the transport's delay, and settle its operation: one
    /// draft with a `SendOutcome`, the batch with an `ApprovedOutcome` and a
    /// progress report per draft. A restart meanwhile drops it.
    fn run_send(self: &Arc<Self>, op: String, work: SendWork) {
        let delay = {
            let mut s = self.state();
            if let Some(o) = s.operations.get_mut(&op) {
                o["state"] = json!("running");
            }
            s.send_delay
        };
        let fixture = Arc::clone(self);
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            if !fixture.running(&op) {
                return;
            }
            match work {
                SendWork::Draft { account, id } => match fixture.deliver(&account, &id) {
                    Ok(outcome) => {
                        let result = serde_json::to_value(outcome).unwrap_or_default();
                        fixture.settle(&op, "succeeded", Some(result));
                    }
                    Err(message) => fixture.fail(&op, &message),
                },
                SendWork::Approved { account } => {
                    let drafts = fixture.state().approved_drafts(&account);
                    let total = drafts.len() as u64;
                    let mut outcome = ApprovedOutcome {
                        account: account.clone(),
                        results: Vec::new(),
                        sent: 0,
                        failed: 0,
                    };
                    for (done, draft) in drafts.into_iter().enumerate() {
                        fixture.emit(
                            KIND_OPERATION_PROGRESS,
                            json!({
                                "operation_id": op, "phase": "draft", "done": done,
                                "total": total, "message": draft.selector
                            }),
                        );
                        let result = match fixture.deliver(&account, &draft.id) {
                            Ok(result) => result,
                            // One draft that could not be sent is one line of
                            // the batch, as the daemon's loop has it.
                            Err(message) => SendOutcome {
                                account: account.clone(),
                                selector: Some(draft.selector.clone()),
                                message_id: String::new(),
                                status_line: message,
                                recipients: Vec::new(),
                                sent_copy: SentCopy::NotRequested,
                                settle_error: None,
                                retry_until: None,
                            },
                        };
                        if result.recipients.iter().any(|r| r.delivered) {
                            outcome.sent += 1;
                        } else {
                            outcome.failed += 1;
                        }
                        outcome.results.push(result);
                    }
                    let result = serde_json::to_value(outcome).unwrap_or_default();
                    fixture.settle(&op, "succeeded", Some(result));
                }
            }
        });
    }

    /// An RSVP's submission is over: after `rsvp_fail` the SMTP error fails
    /// the operation and the reply waits in the outbox as `failed`; else the
    /// agenda row carries the reply, `state.invalidate` of the Sent mailbox
    /// says a copy was filed there, and the operation settles with the
    /// daemon's shape.
    fn finish_rsvp(&self, op: &str, reply: RsvpReply, fail: bool) {
        let RsvpReply {
            account,
            row_id,
            selector,
            response,
            status,
            event,
        } = reply;
        let organizer = event.organizer.clone().unwrap_or_default();
        let mut s = self.state();
        let outbox_row = s.next_outbox_row;
        s.next_outbox_row += 1;
        let message_id = format!("<fixture-rsvp-{outbox_row}@fixture.example>");
        if fail {
            let row = OutboxRow {
                id: outbox_row,
                state: "failed".into(),
                partial: false,
                never_submitted: false,
                message_id,
                target_mailbox: Some("Sent".into()),
                updated: unix_now(),
                last_error: Some(SEND_FAIL_REASON.into()),
                rejected: Vec::new(),
                outstanding: vec![organizer],
                may_be_delivered: true,
                discarded: false,
                // A reply is no invitation version: its discard keeps nothing.
                discard_keeps_version: false,
                retry_at: None,
                retry_until: None,
                retry_stopped: false,
                draft_note: None,
                withdrawn: false,
            };
            let outbox = s.outbox.entry(account.clone()).or_default();
            outbox.ever_used = true;
            outbox.rows.push(row);
            self.emit_locked(&mut s, "state.invalidate", outbox_invalidate(&account));
            drop(s);
            self.fail(op, SEND_FAIL_REASON);
            return;
        }
        if let Some(row) = s
            .calendar
            .get_mut(&account)
            .and_then(|events| events.iter_mut().find(|e| e.row_id == row_id))
        {
            row.event.rsvp = status.to_string();
            for attendee in &mut row.event.attendees {
                if attendee.address == "me@example.com" {
                    attendee.status = status.to_string();
                }
            }
        }
        if let Some(e) = s.invites.get_mut(&row_id) {
            e.rsvp = status.to_string();
        }
        self.emit_locked(
            &mut s,
            "state.invalidate",
            json!({"resource": format!("mailbox:{account}/sent"), "scope": {"query": "counts"}}),
        );
        drop(s);
        let verb = match status {
            "accepted" => "Accepted",
            "declined" => "Declined",
            _ => "Tentative",
        };
        let result = json!({
            "account": account,
            "selector": selector,
            "response": response,
            "subject": format!("{verb}: {}", event.summary.as_deref().unwrap_or_default()),
            "organizer": organizer,
            "message_id": message_id,
            "delivered": true,
        });
        self.settle(op, "succeeded", Some(result));
    }

    /// An `event.respond` is over: after `rsvp_fail` the SMTP error fails
    /// the operation; else the event carries the answer, and on an `imip:`
    /// event its agenda row too, `calendar.changed` says so, and the
    /// operation settles with an `EventRespondResult`.
    fn finish_respond(&self, op: &str, answer: EventAnswer, fail: bool) {
        if fail {
            self.fail(op, SEND_FAIL_REASON);
            return;
        }
        let EventAnswer {
            account,
            event,
            response,
            status,
            comment,
            send_response,
            proposed_time,
        } = answer;
        let mut s = self.state();
        if let Some(e) = s
            .server_events
            .iter_mut()
            .find(|e| e.account == account && e.id == event)
        {
            e.own_response = status.to_string();
            for attendee in &mut e.attendees {
                if attendee.email == "me@example.com" {
                    attendee.status = status.to_string();
                }
            }
        }
        let imip = event.strip_prefix(IMIP_EVENT_PREFIX);
        if let Some(row_id) = imip.and_then(|row| row.parse::<i64>().ok()) {
            if let Some(row) = s
                .calendar
                .get_mut(&account)
                .and_then(|events| events.iter_mut().find(|e| e.row_id == row_id))
            {
                row.event.rsvp = status.to_string();
                for attendee in &mut row.event.attendees {
                    if attendee.address == "me@example.com" {
                        attendee.status = status.to_string();
                    }
                }
            }
        }
        self.emit_locked(&mut s, "calendar.changed", json!({"account": account}));
        drop(s);
        let result = json!({
            "account": account,
            "event": event,
            "response": response,
            "comment": comment,
            "send_response": send_response,
            "via": if imip.is_some() { "imip" } else { "server" },
            "delivered": send_response,
            "proposed_time": proposed_time,
        });
        self.settle(op, "succeeded", Some(result));
    }

    /// An invitation's submission is over: after `send_fail` the transport
    /// error fails the operation and a `failed` outbox row keeps it; else
    /// the invitation is on the agenda as the user's own, `state.invalidate`
    /// of the Sent mailbox says its copy was filed, and the operation
    /// settles with a `SendOutcome` every recipient took.
    fn finish_invite(&self, op: &str, invite: InviteSend, fail: bool) {
        let InviteSend {
            account,
            subject,
            start,
            end,
            location,
            recipients,
        } = invite;
        let mut s = self.state();
        let outbox_row = s.next_outbox_row;
        s.next_outbox_row += 1;
        let message_id = format!("<fixture-invite-{outbox_row}@fixture.example>");
        if fail {
            let row = OutboxRow {
                id: outbox_row,
                state: "failed".into(),
                partial: false,
                never_submitted: false,
                message_id,
                target_mailbox: Some("Sent".into()),
                updated: unix_now(),
                last_error: Some(SEND_FAIL_REASON.into()),
                rejected: Vec::new(),
                outstanding: recipients.iter().map(|r| r.address.clone()).collect(),
                may_be_delivered: true,
                discarded: false,
                // An invitation some attendee may hold: its discard keeps the version.
                discard_keeps_version: true,
                retry_at: None,
                retry_until: None,
                retry_stopped: false,
                draft_note: None,
                withdrawn: false,
            };
            let outbox = s.outbox.entry(account.clone()).or_default();
            outbox.ever_used = true;
            outbox.rows.push(row);
            self.emit_locked(&mut s, "state.invalidate", outbox_invalidate(&account));
            drop(s);
            self.fail(op, SEND_FAIL_REASON);
            return;
        }
        let row_id = s.next_row;
        s.next_row += 1;
        // A wall-clock `YYYY-MM-DDTHH:MM[:SS]` read as the sort key it
        // would be in UTC; the fixture has no zone to convert from.
        let sort_key = |t: &str| {
            let t = t.get(..19).unwrap_or(t);
            if t.len() == 16 {
                format!("{t}:00")
            } else {
                t.to_string()
            }
        };
        let event = AgendaEvent {
            row_id,
            event: EventFrontmatter {
                uid: Some(format!("fixture-invite-{outbox_row}@fixture.example")),
                method: Some("REQUEST".into()),
                summary: Some(subject.clone()),
                start: Some(start.clone()),
                end: end.clone(),
                location,
                organizer: Some("me@example.com".into()),
                attendees: recipients
                    .iter()
                    .map(|r| mp_protocol::calendar::EventAttendee {
                        address: r.address.clone(),
                        status: "needs-action".into(),
                    })
                    .collect(),
                ..EventFrontmatter::default()
            },
            subject: subject.clone(),
            start_sort: sort_key(&start),
            end_sort: end.as_deref().map(sort_key).unwrap_or_default(),
            start_display: sort_key(&start)
                .get(..16)
                .unwrap_or_default()
                .replace('T', " "),
            is_organizer: true,
            cancelled: false,
        };
        s.calendar.entry(account.clone()).or_default().push(event);
        let outbox = s.outbox.entry(account.clone()).or_default();
        outbox.ever_used = true;
        self.emit_locked(
            &mut s,
            "state.invalidate",
            json!({"resource": format!("mailbox:{account}/sent"), "scope": {"query": "counts"}}),
        );
        drop(s);
        let outcome = SendOutcome {
            account,
            selector: None,
            message_id,
            status_line: "sent + saved".into(),
            recipients,
            sent_copy: SentCopy::Filed,
            settle_error: None,
            retry_until: None,
        };
        let result = serde_json::to_value(outcome).unwrap_or_default();
        self.settle(op, "succeeded", Some(result));
    }

    /// [`State::deliver`], with the events it owes published in order.
    fn deliver(&self, account: &str, id: &str) -> Result<SendOutcome, String> {
        let mut s = self.state();
        let (outcome, owed) = s.deliver(account, id);
        for (kind, payload) in owed {
            self.emit_locked(&mut s, kind, payload);
        }
        outcome
    }

    /// Ask for a drain of `account` once its mutations have been quiet for
    /// the drain delay, the daemon's `request_drain`: every request restarts
    /// the wait.
    fn request_drain(self: &Arc<Self>, account: &str) {
        let (ticket, delay) = {
            let mut s = self.state();
            let ticket = s.drain_requests.entry(account.to_string()).or_insert(0);
            *ticket += 1;
            (*ticket, s.drain_delay)
        };
        let fixture = Arc::clone(self);
        let account = account.to_string();
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            let latest = fixture.state().drain_requests.get(&account).copied();
            if latest == Some(ticket) {
                fixture.drain(&account);
            }
        });
    }

    /// A drain whose ops all landed: the counts that moved, and nothing else.
    fn drain(&self, account: &str) {
        let moved = self.state().moved_counts(account);
        for payload in moved {
            self.emit("state.invalidate", payload);
        }
    }

    /// Finish a sync pass the way the runtime's tick does: the queued
    /// mutations drain, `sync.completed` is committed, then the operation
    /// settles. The `home` fixture account fails its login, as its sync
    /// health says.
    fn complete_sync(&self, op: &str, account: &str) {
        let failed_login = self.state().bootstrap["snapshot"]["accounts"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["name"] == account))
            .is_some_and(|x| x["sync_health"]["state"] == "failed");
        let error = failed_login.then(|| "the server refused the login".to_string());
        self.drain(account);
        let outcome = json!({
            "account": account,
            "severity": if error.is_some() { "error" } else { "ok" },
            "saved": 0, "skipped": 0, "flags_updated": 0, "pruned": 0,
            "prunes_deferred": 0, "uid_rebound": 0, "uidvalidity_resets": 0,
            "bodies_truncated": 0, "non_converging": [], "failed_mutations": 0,
            "error": error
        });
        self.emit(KIND_SYNC_COMPLETED, outcome.clone());
        match error {
            None => self.settle(
                op,
                "succeeded",
                Some(json!({"blocked": false, "outcome": outcome})),
            ),
            Some(message) => self.fail(op, &message),
        }
    }

    /// Settle `id` as failed with an internal error.
    fn fail(&self, id: &str, message: &str) {
        let payload = {
            let mut s = self.state();
            let Some(op) = s.operations.get_mut(id) else {
                return;
            };
            let error = json!({"code": -32603, "message": message});
            op["state"] = json!("failed");
            op["error"] = error.clone();
            json!({"operation_id": id, "state": "failed", "error": error})
        };
        self.emit(KIND_OPERATION_FINISHED, payload);
    }

    /// Run one hold's countdown off its deadline, the daemon's `run_held`: a
    /// tick each time the remainder drops a second, down to 1, then the fire.
    /// A hold that left the table (cancelled, or a restart) stops it.
    fn spawn_hold(self: &Arc<Self>, id: String) {
        let fixture = Arc::clone(self);
        std::thread::spawn(move || loop {
            let (deadline, second) = {
                let s = fixture.state();
                let Some(hold) = s.holds.iter().find(|h| h.status.operation_id == id) else {
                    return;
                };
                (hold.deadline, s.hold_second)
            };
            let left = remaining(deadline, Instant::now(), second);
            if left <= 1 {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                let mut s = fixture.state();
                if let Some(status) = s.take_hold(&id) {
                    let payload = serde_json::to_value(status).unwrap_or_default();
                    fixture.emit_locked(&mut s, KIND_SEND_HOLD_FIRED, payload);
                }
                // A send the fixture armed goes out now; a simulated hold
                // another client armed sends nothing.
                let work = s.held_sends.remove(&id);
                drop(s);
                if let Some(work) = work {
                    fixture.run_send(id, work);
                }
                return;
            }
            let next = deadline - second * (left - 1) as u32;
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
            let mut s = fixture.state();
            let now = Instant::now();
            let Some(status) = s
                .holds
                .iter()
                .find(|h| h.status.operation_id == id)
                .map(|h| s.hold_at(h, now))
            else {
                return;
            };
            // A wake past the deadline is the fire's, not a tick of 0.
            if status.remaining_secs == 0 {
                continue;
            }
            let payload = serde_json::to_value(status).unwrap_or_default();
            fixture.emit_locked(&mut s, KIND_SEND_HOLD_TICK, payload);
        });
    }

    fn start_server_search(
        self: &Arc<Self>,
        account: String,
        query: Value,
        hits: Vec<Value>,
        truncated: bool,
        order: mp_protocol::listing::SearchOrder,
        hit_order: Vec<u64>,
    ) -> String {
        let id = {
            let mut s = self.state();
            let id = format!("fixture-op-{}", s.next_op);
            s.next_op += 1;
            s.operations.insert(
                id.clone(),
                json!({
                    "operation_id": id, "method": "message.search_server", "state": "running",
                    "scope": "durable", "progress": null, "result": null, "error": null
                }),
            );
            id
        };
        let fixture = Arc::clone(self);
        let op = id.clone();
        let delay = self.state().hit_delay;
        std::thread::spawn(move || {
            let total = hits.len();
            for (seq, hit) in hits.into_iter().enumerate() {
                std::thread::sleep(delay);
                if !fixture.running(&op) {
                    return;
                }
                fixture.emit(
                    "message.server_hit",
                    json!({"operation_id": op, "seq": seq, "hit": hit}),
                );
            }
            if fixture.running(&op) {
                // The fixture's accounts are plain IMAP, where the daemon
                // answers `has:attachment` from the store (PERSO-131).
                let local_terms: Vec<&str> = query
                    .as_str()
                    .filter(|q| q.contains("has:attachment"))
                    .map(|_| vec!["has:attachment"])
                    .unwrap_or_default();
                let coverage = if local_terms.is_empty() {
                    "server"
                } else {
                    "local"
                };
                let result = json!({
                    "account": account, "query": query, "hits": total,
                    "deduplicated": 0, "unreachable": [],
                    "coverage": coverage, "local_terms": local_terms,
                    "truncated": truncated, "capped": false,
                    "order": order, "hit_order": hit_order
                });
                fixture.settle(&op, "succeeded", Some(result));
            }
        });
        id
    }

    fn running(&self, id: &str) -> bool {
        let s = self.state();
        !s.down
            && s.operations
                .get(id)
                .is_some_and(|o| o["state"] == "running")
    }

    fn settle(&self, id: &str, state: &str, result: Option<Value>) {
        let payload = {
            let mut s = self.state();
            let Some(op) = s.operations.get_mut(id) else {
                return;
            };
            op["state"] = json!(state);
            match &result {
                Some(r) => {
                    op["result"] = r.clone();
                    json!({"operation_id": id, "state": state, "result": r})
                }
                None => {
                    let error = json!({"code": -32008, "message": "operation_cancelled", "data": {"operation_id": id}});
                    op["error"] = error.clone();
                    json!({"operation_id": id, "state": state, "error": error})
                }
            }
        };
        self.emit("operation.finished", payload);
    }

    /// End the running operation `id` as `failed`, with `message` as its error.
    fn settle_failed(&self, id: &str, message: &str) {
        let payload = {
            let mut s = self.state();
            let Some(op) = s.operations.get_mut(id) else {
                return;
            };
            let error = json!({"code": -32603, "message": message});
            op["state"] = json!("failed");
            op["error"] = error.clone();
            json!({"operation_id": id, "state": "failed", "error": error})
        };
        self.emit("operation.finished", payload);
    }

    /// A sign-in's one progress: the verification URL and the user code,
    /// kept as the operation's `progress` for `operation.status`.
    fn report_device_code(&self, id: &str) {
        let mut s = self.state();
        let running = !s.down
            && s.operations
                .get(id)
                .is_some_and(|o| o["state"] == "running");
        if !running {
            return;
        }
        let progress = json!({
            "phase": crate::configuration::DEVICE_CODE_PHASE, "done": 0,
            "total": null, "message": DEVICE_CODE_MESSAGE
        });
        if let Some(o) = s.operations.get_mut(id) {
            o["progress"] = progress.clone();
        }
        let mut payload = progress;
        payload["operation_id"] = json!(id);
        self.emit_locked(&mut s, KIND_OPERATION_PROGRESS, payload);
    }

    /// `oauth_approve` and `oauth_deny`: every sign-in still waiting ends,
    /// stored or declined.
    fn simulate_oauth(&self, approve: bool) -> Result<()> {
        let waiting: Vec<(String, (String, bool))> = {
            let mut s = self.state();
            std::mem::take(&mut s.oauth_logins).into_iter().collect()
        };
        let waiting: Vec<_> = waiting
            .into_iter()
            .filter(|(id, _)| self.running(id))
            .collect();
        if waiting.is_empty() {
            return Err(anyhow!("no sign-in is waiting for the provider"));
        }
        for (id, (account, staged)) in waiting {
            if approve {
                if staged {
                    self.state().staged_sign_ins.insert(account.clone());
                }
                let result = json!({
                    "stored": true, "staged": staged, "account": account, "kind": "graph",
                    "key": format!("oauth2-token-{account}"),
                });
                self.settle(&id, "succeeded", Some(result));
            } else {
                self.settle_failed(&id, OAUTH_DENIED);
            }
        }
        Ok(())
    }

    /// `config_absent`: the daemon restarts on an empty configuration
    /// directory. config.toml goes, every account with it, and
    /// `config.get` answers `absent` until `config.init` writes one.
    fn simulate_config_absent(self: &Arc<Self>) -> Result<()> {
        {
            let mut s = self.state();
            let path = s.root.join(CONFIG_FILE);
            if path.exists() {
                fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            }
            s.forget_accounts();
            s.config_state = "absent".to_string();
            s.config_revision = 0;
        }
        self.simulate("restart")
    }

    /// Drive one connection state; see [`SIMULATIONS`]. `rollback:<n>`
    /// reverts only the last `n` mutations.
    pub fn simulate(self: &Arc<Self>, what: &str) -> Result<()> {
        if let Some(n) = what.strip_prefix("rollback:") {
            let n: usize = n
                .parse()
                .map_err(|_| anyhow!("`rollback:<n>` takes a count, not `{n}`"))?;
            return self.simulate_rollback(n);
        }
        match what {
            "rollback" => return self.simulate_rollback(usize::MAX),
            "hold" => {
                self.simulate_hold();
                return Ok(());
            }
            "editor_save" => return self.simulate_editor(false),
            "invite_update" => return self.simulate_invite(false),
            "invite_cancel" => return self.simulate_invite(true),
            "rsvp_fail" => {
                self.state().rsvp_fail = true;
                return Ok(());
            }
            "rebuild_refused" => {
                self.state().rebuild_refused = true;
                return Ok(());
            }
            "signature_changed" => return self.simulate_signature_changed(),
            "config_invalid" => return self.simulate_config_invalid(),
            "config_absent" => return self.simulate_config_absent(),
            "oauth_approve" => return self.simulate_oauth(true),
            "reminder" => return self.simulate_reminder(),
            "oauth_deny" => return self.simulate_oauth(false),
            "editor_invalid" => return self.simulate_editor(true),
            "send_fail" | "send_partial" | "send_pending_append" => {
                self.state().send_next = Some(match what {
                    "send_fail" => SendSimulation::Fail,
                    "send_partial" => SendSimulation::Partial,
                    _ => SendSimulation::PendingAppend,
                });
                return Ok(());
            }
            _ => {}
        }
        if let Some(secs) = what.strip_prefix("send_hold:") {
            let secs: u64 = secs
                .parse()
                .map_err(|_| anyhow!("`send_hold:<secs>` takes whole seconds, not `{secs}`"))?;
            self.state().send_hold_secs = secs;
            return Ok(());
        }
        match what {
            "disconnect" => {
                self.state().down = true;
                self.post(Incoming::Disconnected {
                    reason: "fixture: simulated disconnect".into(),
                });
            }
            "reconnect" => {
                let id = {
                    let mut s = self.state();
                    s.down = false;
                    s.instance_id()
                };
                self.post(Incoming::Reconnected { instance_id: id });
            }
            "restart" => {
                self.post(Incoming::Disconnected {
                    reason: "fixture: simulated daemon restart".into(),
                });
                let id = {
                    let mut s = self.state();
                    s.instance += 1;
                    s.revision = 1;
                    s.operations.clear();
                    // A daemon's holds and queued ops live in its memory and
                    // its drain; neither survives it here.
                    s.holds.clear();
                    s.held_sends.clear();
                    s.journal.clear();
                    s.drain_requests.clear();
                    s.down = false;
                    s.instance_id()
                };
                self.post(Incoming::Reconnected { instance_id: id });
            }
            "resync" => {
                let id = self.state().instance_id();
                self.post(Incoming::Resync {
                    instance_id: id,
                    reason: "event_queue_overflow".into(),
                });
            }
            "new_mail" => {
                let subject = {
                    let mut s = self.state();
                    let id = s.next_row;
                    s.next_row += 1;
                    let row = json!({
                        "id": id, "uid": id, "message_id": format!("<new-{id}@fixture.example>"),
                        "from": "Fixture <fixture@example.com>", "to": "me@example.com",
                        "cc": null, "reply_to": null, "bcc": null,
                        "subject": format!("New fixture message {id}"),
                        "date_sort": "2026-09-30T12:00:00", "date_display": "Wed, 30 Sep 2026 12:00:00 +0200",
                        "flags": {"seen": false, "answered": false, "forwarded": false, "flagged": false},
                        "has_attachments": false, "is_invite": false,
                        "selector": format!("mp://work/inbox/new-{id}@fixture.example"),
                        "body": "A message the fixture delivered.\n", "attachments": []
                    });
                    if let Some(inbox) = s.messages.get_mut("work").and_then(|m| m.get_mut("inbox"))
                    {
                        inbox.insert(0, row);
                    }
                    format!("New fixture message {id}")
                };
                self.emit(
                    "state.invalidate",
                    json!({"resource": "mailbox:work/inbox", "scope": {"query": "counts"}}),
                );
                // What the daemon's arrival runner says of it once its judges
                // are done (PERSO-186), presented by this app.
                self.emit(
                    "mail.arrived",
                    json!({
                        "account": "work",
                        "arrivals": [{"from": "Fixture <fixture@example.com>", "subject": subject}],
                        "presenter": PRESENTER_GUI,
                        "presenter_connection": CONNECTION,
                    }),
                );
            }
            "shutdown" => {
                self.emit(
                    "daemon.shutting_down",
                    json!({"grace_secs": 5, "pending": []}),
                );
            }
            other => {
                return Err(anyhow!(
                    "unknown simulation `{other}`; one of {}, or rollback:<n>",
                    SIMULATIONS.join(", ")
                ))
            }
        }
        Ok(())
    }

    /// A drain the server refused: the last `n` mutations are put back, each
    /// account hears `mutations.rolled_back` with its count, then the counts
    /// that moved, in the drainer's order. Nothing to roll back is an error,
    /// since the daemon publishes nothing for a drain that failed nothing.
    fn simulate_rollback(&self, n: usize) -> Result<()> {
        let failed = self.state().roll_back(n);
        if failed.is_empty() {
            return Err(anyhow!("no fixture mutation is left to roll back"));
        }
        for (account, failed) in failed {
            self.emit(
                KIND_MUTATIONS_ROLLED_BACK,
                json!({"account": account, "failed": failed}),
            );
            self.drain(&account);
        }
        Ok(())
    }

    /// A send another client armed on `work`'s first draft, with a
    /// [`SIMULATED_HOLD_SECS`] window: `send.hold_started` now, a
    /// `send.hold_tick` a second, `send.hold_fired` at the end unless
    /// `send.cancel_hold` comes first. The fire sends nothing.
    fn simulate_hold(self: &Arc<Self>) {
        let status = {
            let mut s = self.state();
            let id = s.next_operation_id("fixture-hold");
            let draft = s.drafts.get("work").and_then(|l| l.drafts.first());
            let status = HoldStatus {
                operation_id: id,
                account: "work".into(),
                draft_id: draft.map_or("fixture-draft", |d| d.id.as_str()).into(),
                subject: draft.and_then(|d| d.subject.clone()).unwrap_or_default(),
                hold_secs: SIMULATED_HOLD_SECS,
                remaining_secs: SIMULATED_HOLD_SECS,
                fires_at: String::new(),
                origin: "tui".into(),
            };
            s.arm_hold(status, SIMULATED_HOLD_SECS)
        };
        let id = status.operation_id.clone();
        self.emit(
            KIND_SEND_HOLD_STARTED,
            serde_json::to_value(status).unwrap_or_default(),
        );
        self.spawn_hold(id);
    }

    /// A new version of `work`'s steering committee arrives
    /// (`invite_update`: its sequence one up and its start a day later) or
    /// its cancellation does (`invite_cancel`): the agenda row
    /// [`INVITE_ROW`] changes in place, the email that carried the change
    /// lands at the top of `work`'s inbox with its `invite.ics` and the
    /// version it carries (`message.invite`), and `state.invalidate` of
    /// `mailbox:work/inbox` says so, as a sync that fetched it would. The
    /// reader's card of row [`INVITE_ROW`] follows, since it reads the agenda row.
    fn simulate_invite(&self, cancel: bool) -> Result<()> {
        let mut s = self.state();
        let event = s
            .calendar
            .get_mut("work")
            .and_then(|events| events.iter_mut().find(|e| e.row_id == INVITE_ROW))
            .ok_or_else(|| anyhow!("work's agenda has no row {INVITE_ROW}"))?;
        if cancel {
            event.cancelled = true;
            event.event.cancelled = true;
        } else {
            event.event.sequence += 1;
            let day = (14 + event.event.sequence).min(28);
            event.event.start = Some(format!("2099-10-{day:02}T10:00:00+02:00"));
            event.event.end = Some(format!("2099-10-{day:02}T11:00:00+02:00"));
            event.start_sort = format!("2099-10-{day:02}T08:00:00");
            event.end_sort = format!("2099-10-{day:02}T09:00:00");
            event.start_display = format!("2099-10-{day:02} 10:00");
        }
        let event = event.clone();
        let method = if cancel { "CANCEL" } else { "REQUEST" };
        let source = invite_ics(&event, method);
        if !cancel {
            s.ics.insert(INVITE_ROW, source.clone());
        }
        let id = s.next_row;
        s.next_row += 1;
        s.ics.insert(id, source.clone());
        // The email carries its own version: the cancellation's card is a
        // CANCEL, which no one replies to.
        let mut carried = event.event.clone();
        carried.method = Some(method.to_string());
        s.invites.insert(id, carried);
        let summary = event.event.summary.clone().unwrap_or_default();
        let (subject, tag) = if cancel {
            (format!("Cancelled: {summary}"), "invite-cancel")
        } else {
            (format!("Updated invitation: {summary}"), "invite-update")
        };
        let row = json!({
            "id": id, "uid": id, "message_id": format!("<{tag}-{id}@fixture.example>"),
            "from": "Calendar <calendar@example.com>", "to": "me@example.com",
            "cc": null, "reply_to": null, "bcc": null,
            "subject": subject,
            "date_sort": "2026-09-30T12:00:00", "date_display": "Wed, 30 Sep 2026 12:00:00 +0200",
            "flags": {"seen": false, "answered": false, "forwarded": false, "flagged": false},
            "has_attachments": true, "is_invite": true,
            "selector": format!("mp://work/inbox/{tag}-{id}@fixture.example"),
            "body": format!("{subject}.\n"),
            "attachments": [{"name": "invite.ics", "size": source.len()}]
        });
        if let Some(inbox) = s.messages.get_mut("work").and_then(|m| m.get_mut("inbox")) {
            inbox.insert(0, row);
        }
        self.emit_locked(
            &mut s,
            "state.invalidate",
            json!({"resource": "mailbox:work/inbox", "scope": {"query": "counts"}}),
        );
        Ok(())
    }

    /// Journal an `editor_open` instead of spawning anything.
    pub fn record_editor(&self, path: &str, command: Vec<String>) {
        self.state().editor_opens.push(EditorOpen {
            path: path.to_string(),
            command,
        });
    }

    /// Every stubbed `editor_open`, oldest first.
    pub fn editor_opens(&self) -> Vec<EditorOpen> {
        self.state().editor_opens.clone()
    }

    /// Journal a file the system opener would have opened.
    pub fn record_open(&self, path: &str) {
        self.state().opened.push(path.to_string());
    }

    /// What `~` means to `draft.attach*` from now on, for a test.
    #[cfg(test)]
    pub fn set_home(&self, home: &Path) {
        self.state().home = Some(home.to_path_buf());
    }

    /// Every stubbed open of a file, oldest first.
    pub fn opened(&self) -> Vec<String> {
        self.state().opened.clone()
    }

    /// The per-run directory the fixture writes its files under.
    pub fn root(&self) -> PathBuf {
        self.state().root.clone()
    }

    /// How long a sign-in takes to report its device code.
    #[cfg(test)]
    pub fn set_device_code_delay(&self, delay: Duration) {
        self.state().device_code_delay = delay;
    }

    /// Set `config.get`'s `state` (`ok`, `absent`, `invalid`).
    #[cfg(test)]
    pub fn set_config_state(&self, state: &str) {
        self.state().config_state = state.to_string();
    }

    /// Every `config.set_password` the fixture took, oldest first, each
    /// `{account, kind, value}` with the value [`crate::configuration::REDACTED`]
    /// and a null `kind` for one password stored as both.
    pub fn password_writes(&self) -> Vec<Value> {
        self.state().password_writes.clone()
    }

    /// `config_invalid`: append [`CONFIG_INVALID_LINE`] to `config.toml`, as
    /// a bad edit would, for the next `config.reload` to refuse.
    fn simulate_config_invalid(&self) -> Result<()> {
        let path = self.state().root.join(CONFIG_FILE);
        let mut text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(CONFIG_INVALID_LINE);
        text.push('\n');
        fs::write(&path, text).with_context(|| format!("writing {}", path.display()))
    }

    /// The first timed server event's reminder fell due, presented by this
    /// app's connection, as the daemon's `calendar.reminder` would say.
    fn simulate_reminder(&self) -> Result<()> {
        let mut s = self.state();
        let reminder = s
            .server_events
            .iter()
            .find_map(|e| match &e.time {
                CalendarEventTime::Timed { start, .. } => Some(CalendarReminder {
                    account: e.account.clone(),
                    event: e.id.clone(),
                    summary: e.summary.clone(),
                    start: start.clone(),
                    all_day: false,
                    location: e.location.clone(),
                    online_meeting_url: e.online_meeting_url.clone(),
                    minutes_before: e.reminder.unwrap_or(15),
                    presenter: Some(PRESENTER_GUI.into()),
                    presenter_connection: Some(CONNECTION),
                }),
                CalendarEventTime::AllDay { .. } => None,
            })
            .ok_or_else(|| anyhow!("no timed server event to remind of"))?;
        s.reminders
            .retain(|r| !(r.account == reminder.account && r.event == reminder.event));
        s.reminders.push(reminder.clone());
        let payload = serde_json::to_value(&reminder)?;
        self.emit_locked(&mut s, "calendar.reminder", payload);
        Ok(())
    }

    /// Another window edited the signature `work`: a line appended to it and
    /// its file, and the watcher's `signature.changed`.
    fn simulate_signature_changed(&self) -> Result<()> {
        let mut s = self.state();
        let current = s.signatures["signatures"]["work"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("no signature named 'work' to edit"))?;
        s.signatures["signatures"]["work"] = json!(format!(
            "{}\n{SIGNATURE_EDIT_LINE}",
            current.trim_end_matches('\n')
        ));
        s.mirror_signature("work")?;
        let (kind, payload) = s.signature_changed("work");
        self.emit_locked(&mut s, kind, payload);
        Ok(())
    }

    /// The editor saved the newest draft `editor_open` named: a line appended
    /// (`editor_save`), or a frontmatter that no longer parses
    /// (`editor_invalid`), and the watcher's event for it.
    fn simulate_editor(&self, broken: bool) -> Result<()> {
        let mut s = self.state();
        let open = s.editor_opens.last().cloned().ok_or_else(|| {
            anyhow!("no draft was opened in the editor yet; editor_open names the file")
        })?;
        let path = PathBuf::from(&open.path);
        let content =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        let next = if broken {
            content.replacen("---\n", "---\nto: [unclosed\n", 1)
        } else {
            format!("{}\n{EDITOR_SAVE_LINE}\n", content.trim_end_matches('\n'))
        };
        fs::write(&path, next).with_context(|| format!("writing {}", path.display()))?;
        s.rescan();
        let events = s.watch_events(&path);
        if events.is_empty() {
            return Err(anyhow!(
                "{} is not a fixture draft any more",
                path.display()
            ));
        }
        for (kind, payload) in events {
            self.emit_locked(&mut s, kind, payload);
        }
        Ok(())
    }
}

/// The `invite.ics` of an agenda row as the organizer would send it, with
/// `method` (`REQUEST` or `CANCEL`), its times in UTC from the sort keys.
fn invite_ics(row: &AgendaEvent, method: &str) -> String {
    let e: &EventFrontmatter = &row.event;
    let utc = |sort: &str| format!("{}Z", sort.replace(['-', ':'], ""));
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_string(),
        "VERSION:2.0".to_string(),
        "PRODID:-//mailypoppins//fixture//EN".to_string(),
        format!("METHOD:{method}"),
        "BEGIN:VEVENT".to_string(),
        format!("UID:{}", e.uid.as_deref().unwrap_or_default()),
        format!("SEQUENCE:{}", e.sequence),
        "DTSTAMP:20260930T100000Z".to_string(),
    ];
    if !row.start_sort.is_empty() {
        lines.push(format!("DTSTART:{}", utc(&row.start_sort)));
    }
    if !row.end_sort.is_empty() {
        lines.push(format!("DTEND:{}", utc(&row.end_sort)));
    }
    if method == "CANCEL" {
        lines.push("STATUS:CANCELLED".to_string());
    }
    lines.push(format!(
        "SUMMARY:{}",
        e.summary.as_deref().unwrap_or_default()
    ));
    if let Some(location) = e.location.as_deref() {
        lines.push(format!("LOCATION:{location}"));
    }
    if let Some(organizer) = e.organizer.as_deref() {
        lines.push(format!("ORGANIZER:mailto:{organizer}"));
    }
    for a in &e.attendees {
        lines.push(format!(
            "ATTENDEE;PARTSTAT={}:mailto:{}",
            a.status.to_uppercase(),
            a.address
        ));
    }
    lines.push("END:VEVENT".to_string());
    lines.push("END:VCALENDAR".to_string());
    lines.join("\r\n") + "\r\n"
}

/// Standard base64 with padding, what the daemon's `message.ics` carries the
/// bytes as (the desktop layer has no base64 crate of its own).
/// The rows of `index` whose address or display name holds `query`, case
/// folded, in the index's score order, at most `limit`; an empty query is
/// every row.
fn contact_matches(index: &[Value], query: &str, limit: usize) -> Vec<Value> {
    let needle = query.trim().to_lowercase();
    let mut hits: Vec<&Value> = index
        .iter()
        .filter(|row| {
            needle.is_empty()
                || ["address", "display_name"].iter().any(|key| {
                    row[*key]
                        .as_str()
                        .is_some_and(|v| v.to_lowercase().contains(&needle))
                })
        })
        .collect();
    hits.sort_by_key(|row| std::cmp::Reverse(row["score"].as_u64().unwrap_or(0)));
    hits.into_iter().take(limit).cloned().collect()
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let byte = |i: usize| u32::from(chunk.get(i).copied().unwrap_or(0));
        let n = (byte(0) << 16) | (byte(1) << 8) | byte(2);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `<temp>/mp-desktop-fixture-<pid>`, with a `-<n>` suffix for every fixture
/// after the first in one process (the tests load many).
fn fixture_root() -> PathBuf {
    static RUNS: AtomicU32 = AtomicU32::new(0);
    let n = RUNS.fetch_add(1, Ordering::SeqCst);
    let base = format!("mp-desktop-fixture-{}", std::process::id());
    std::env::temp_dir().join(if n == 0 { base } else { format!("{base}-{n}") })
}

/// Write `drafts.json`'s rows as files under `root`, with the bodies of
/// `draft-bodies.json`, the first of each account the newest, so the listing
/// keeps the file's order. The rows' own paths are ignored.
fn seed_drafts(
    root: &Path,
    seeds: &BTreeMap<String, DraftListing>,
    bodies: &BTreeMap<String, String>,
) -> Result<()> {
    // A directory left by an earlier run under a reused pid.
    let _ = fs::remove_dir_all(root);
    let now = SystemTime::now();
    for (account, listing) in seeds {
        let dir = root.join("drafts").join(account);
        fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        for (i, row) in listing.drafts.iter().enumerate() {
            let id = row.id.as_str();
            let path = dir.join(format!("{id}.md"));
            let skeleton = mp_core::draft::new_draft_skeleton_with_id(
                FIXTURE_FROM,
                row.date.as_deref().unwrap_or_default(),
                id,
                None,
            );
            let body = bodies.get(id).map_or("", String::as_str);
            fs::write(&path, format!("{skeleton}{body}"))?;
            let text = |v: &Option<String>| v.clone().unwrap_or_default();
            mp_core::draft::rewrite_draft_recipients(
                &path,
                &DraftRecipientEdit {
                    to: text(&row.to),
                    cc: text(&row.cc),
                    bcc: text(&row.bcc),
                    subject: text(&row.subject),
                },
            )?;
            if row.status == "approved" {
                mp_core::draft::mark_as_approved(&path)?;
            }
            fs::File::options()
                .write(true)
                .open(&path)?
                .set_modified(now - Duration::from_secs(60 * (i as u64 + 1)))?;
        }
    }
    Ok(())
}

/// Write the two files the daemon names: `<root>/config.toml` from the
/// `config.toml` template and `<root>/logs/<FIXTURE_LOG_NAME>` with
/// [`FIXTURE_LOG_LINES`] lines in the daemon's log format.
fn seed_daemon_files(root: &Path) -> Result<()> {
    fs::create_dir_all(root).with_context(|| format!("creating {}", root.display()))?;
    fs::write(root.join(CONFIG_FILE), CONFIG_TOML)?;
    let dir = root.join(LOGS_DIR);
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let lines: [(&str, &str); FIXTURE_LOG_LINES] = [
        (
            "INFO",
            "mailypoppins::daemon: listening on the fixture socket",
        ),
        (
            "INFO",
            "mailypoppins::daemon::config: loaded config.toml (2 accounts)",
        ),
        (
            "INFO",
            "mailypoppins::daemon::runtime: work: runtime started (imap)",
        ),
        (
            "INFO",
            "mailypoppins::daemon::runtime: home: runtime started (graph)",
        ),
        (
            "INFO",
            "mailypoppins::daemon::session: client connected (gui)",
        ),
        (
            "INFO",
            "mailypoppins::sync: work: Synced: 3 new, 120 existing",
        ),
        ("WARN", "mailypoppins::sync: home: token refresh took 4.2 s"),
        (
            "INFO",
            "mailypoppins::sync: home: Synced: 0 new, 48 existing",
        ),
        ("INFO", "mailypoppins::send: work: hold armed for 10 s"),
        (
            "INFO",
            "mailypoppins::daemon::session: client connected (tui)",
        ),
    ];
    let text: String = lines
        .iter()
        .enumerate()
        .map(|(i, (level, message))| {
            format!("2026-09-30T08:{:02}:00.000000Z  {level} {message}\n", i * 3)
        })
        .collect();
    fs::write(dir.join(FIXTURE_LOG_NAME), text)?;
    Ok(())
}

/// Write `signatures.json`'s signatures as `<root>/signatures/<name>.md`,
/// the files the Signatures dialog's Edit opens.
fn seed_signatures(root: &Path, signatures: &Value) -> Result<()> {
    let dir = root.join(SIGNATURES_DIR);
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    for (name, content) in signatures["signatures"].as_object().into_iter().flatten() {
        mp_core::signatures::validate_name(name)
            .with_context(|| format!("fixtures/signatures.json names `{name}`"))?;
        fs::write(
            dir.join(format!("{name}.md")),
            content.as_str().unwrap_or_default(),
        )?;
    }
    Ok(())
}

/// A file stem, the id the daemon's watcher names an unparseable draft by.
fn stem_of(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn one_line(error: &anyhow::Error) -> String {
    format!("{error:#}").replace('\n', " ")
}

/// The daemon's `index_dir` over one directory: the rows that parse, newest
/// created first ([`mp_core::draft::created_at`]) then by id, and the files
/// that do not.
fn scan_drafts(account: &str, dir: &Path) -> (Vec<DraftEntry>, Vec<DraftSkip>) {
    let mut rows: Vec<(i64, DraftEntry)> = Vec::new();
    let mut skipped = Vec::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().is_none_or(|x| x != "md") {
            continue;
        }
        let shown = path.display().to_string();
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_secs() as i64);
        match mp_core::draft::parse_email_draft(&path) {
            Ok(draft) => {
                let fm = &draft.frontmatter;
                let id = fm.id.clone().unwrap_or_else(|| stem_of(&shown));
                let filled = |v: &Option<String>| v.clone().filter(|v| !v.trim().is_empty());
                let file_name = entry.file_name().to_string_lossy().into_owned();
                rows.push((
                    mp_core::draft::created_at(fm.date.as_deref(), &file_name, mtime),
                    DraftEntry {
                        selector: Selector::for_draft(account, &id).to_string(),
                        id,
                        path: shown,
                        status: fm.status.to_string(),
                        to: filled(&fm.to),
                        cc: filled(&fm.cc),
                        bcc: filled(&fm.bcc),
                        subject: Some(fm.subject.clone()),
                        date: fm.date.clone(),
                        valid: true,
                        ready: mp_core::draft::validate_draft(&draft).is_ok(),
                        server: None,
                        note: None,
                    },
                ));
            }
            Err(e) => skipped.push(DraftSkip {
                path: shown,
                error: one_line(&e),
            }),
        }
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.id.cmp(&b.1.id)));
    skipped.sort_by(|a, b| a.path.cmp(&b.path));
    (rows.into_iter().map(|(_, row)| row).collect(), skipped)
}

/// A listed draft as the snapshot and `draft.changed` carry it, less the
/// account.
fn snapshot_row(entry: &DraftEntry) -> Value {
    json!({
        "id": entry.id, "path": entry.path, "to": entry.to,
        "subject": entry.subject.clone().unwrap_or_default(), "status": entry.status,
        "valid": entry.valid, "ready": entry.ready
    })
}

/// One draft's diagnostics, as `draft.validate` reports them.
fn report(account: &str, row: &DraftEntry) -> DraftReport {
    let outcome = mp_core::draft::parse_email_draft(Path::new(&row.path))
        .and_then(|draft| mp_core::draft::validate_draft(&draft));
    DraftReport {
        id: row.id.clone(),
        selector: Selector::for_draft(account, &row.id).to_string(),
        valid: outcome.is_ok(),
        error: outcome.as_ref().err().map(|e| e.to_string()),
        warnings: outcome.unwrap_or_default(),
    }
}

/// The `headers` override of `draft.reply` and `draft.forward`: all four
/// keys once present, as the daemon requires.
fn recipient_headers(method: &str, params: &Value) -> Result<Option<DraftRecipientEdit>> {
    let headers = match &params["headers"] {
        Value::Null => return Ok(None),
        Value::Object(headers) => headers,
        _ => {
            return Err(refused(
                method,
                -32602,
                "headers is an object of to, cc, bcc and subject",
            ))
        }
    };
    let field = |name: &str| {
        headers
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                refused(
                    method,
                    -32602,
                    &format!(
                        "headers overrides all four of to, cc, bcc and subject; {name} is missing"
                    ),
                )
            })
    };
    Ok(Some(DraftRecipientEdit {
        to: field("to")?,
        cc: field("cc")?,
        bcc: field("bcc")?,
        subject: field("subject")?,
    }))
}

/// Row keys a listing sends as `""` when the header was absent, where the
/// fixtures (like the store) may hold `null` or nothing.
const LISTED_STRINGS: &[&str] = &["from", "to", "subject", "date_sort", "date_display"];

/// A fixture row as `message.list` sends it.
fn wire_row(row: &Value) -> Value {
    let mut row = row.clone();
    if let Some(obj) = row.as_object_mut() {
        for key in FIXTURE_ONLY_KEYS {
            obj.remove(*key);
        }
        for key in LISTED_STRINGS {
            let value = obj.get(*key).and_then(Value::as_str).unwrap_or_default();
            let value = json!(value);
            obj.insert((*key).to_string(), value);
        }
    }
    row
}

/// A header as a listing or a server hit sends it: the string, or `""`.
fn listed(row: &Value, key: &str) -> Value {
    json!(row[key].as_str().unwrap_or_default())
}

/// A header as `message.get` sends it (`read_cmd::present`): the string, or
/// `null` when it is absent or empty.
fn present(row: &Value, key: &str) -> Value {
    row[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .map_or(Value::Null, |v| json!(v))
}

fn matches(row: &Value, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    ["subject", "from", "body"].iter().any(|k| {
        row[*k]
            .as_str()
            .is_some_and(|v| v.to_lowercase().contains(query))
    })
}

/// A row's Markdown rendition as the daemon names and writes it: the subject
/// slugified, or `message-<row_id>.md`, holding YAML frontmatter and the body.
fn markdown_rendition(row_id: i64, row: &Value) -> (String, Vec<u8>) {
    let field = |key: &str| row[key].as_str().unwrap_or_default().to_string();
    let subject = field("subject");
    let slug = mp_core::parse::slugify_subject(&subject);
    let name = if slug.is_empty() {
        format!("message-{row_id}.md")
    } else {
        format!("{slug}.md")
    };
    let text = format!(
        "---\nsubject: {subject:?}\nfrom: {:?}\ndate: {:?}\n---\n\n{}\n",
        field("from"),
        field("date_display"),
        field("body")
    );
    (name, text.into_bytes())
}

/// A row as the builders read a source message.
fn row_message(row: &Value, attachments: Vec<PathBuf>, html: Option<String>) -> SourceMessage {
    let text = |key: &str| row[key].as_str().unwrap_or_default().to_string();
    let opt = |key: &str| row[key].as_str().map(str::to_string);
    SourceMessage {
        from: text("from"),
        to: text("to"),
        cc: opt("cc"),
        subject: text("subject"),
        message_id: opt("message_id"),
        date: opt("date_display"),
        body: text("body").trim().to_string(),
        attachments,
        html,
        reply_to: opt("reply_to"),
    }
}

/// A row as the RFC 822 file `message.materialise_eml` writes, named by the
/// daemon's own rule (`mp_core::parse::eml_name`): its envelope over its
/// plain body, since the fixture stores no raw message.
fn fixture_eml(row: &Value) -> (String, Vec<u8>) {
    let field = |key: &str| row[key].as_str().unwrap_or_default();
    let name = mp_core::parse::eml_name(field("subject"), row["date_display"].as_str());
    let headers = ["from", "to", "subject", "date_display", "message_id"]
        .iter()
        .zip(["From", "To", "Subject", "Date", "Message-ID"])
        .map(|(key, header)| format!("{header}: {}\r\n", field(key)))
        .collect::<String>();
    let body = field("body").replace('\n', "\r\n");
    (name, format!("{headers}\r\n{body}").into_bytes())
}

/// The `message.get` record (`read_cmd::ShownMessage`).
fn shown(account: &str, mailbox: &str, row: &Value, body: bool) -> Value {
    let f = &row["flags"];
    let mut flags = Vec::new();
    if f["seen"] == true {
        flags.push("read");
    }
    if f["answered"] == true {
        flags.push("answered");
    }
    if f["flagged"] == true {
        flags.push("flagged");
    }
    let mut record = json!({
        "selector": row["selector"], "account": account, "mailbox": mailbox,
        "message_id": row["message_id"], "from": present(row, "from"),
        "to": present(row, "to"), "cc": present(row, "cc"),
        "subject": present(row, "subject"), "date": present(row, "date_display"), "flags": flags,
        "invite": row["is_invite"], "attachments": row["attachments"],
    });
    if body {
        record["body"] = row["body"].clone();
    }
    record
}

/// `message.attachments` over a fixture row (PERSO-222): its parts in
/// reading order, the real ones and then the inline images, each with its
/// stored index as `part`.
fn attachment_listing(account: &str, row: &Value) -> Value {
    let parts = row["attachments"].as_array().cloned().unwrap_or_default();
    let (inline, real): (Vec<Value>, Vec<Value>) = parts
        .iter()
        .enumerate()
        .map(|(part, p)| {
            json!({
                "part": part, "name": p["name"].as_str().unwrap_or_default(),
                "size": p["size"].as_u64().unwrap_or_default(),
                "inline": p["inline"].as_bool().unwrap_or_default(),
            })
        })
        .partition(|p| p["inline"] == true);
    json!({
        "account": account,
        "selector": row["selector"].as_str().unwrap_or_default(),
        "attachments": real.into_iter().chain(inline).collect::<Vec<Value>>(),
    })
}

fn server_hit(account: &str, mailbox: &str, row: &Value) -> Value {
    json!({
        "account": account, "mailbox": mailbox, "message_id": row["message_id"],
        "row_id": row["id"], "selector": row["selector"], "from": listed(row, "from"),
        "to": listed(row, "to"), "cc": row["cc"], "reply_to": null, "bcc": null,
        "subject": listed(row, "subject"), "date_display": listed(row, "date_display"),
        "date_sort": listed(row, "date_sort"), "flags": row["flags"],
        "has_attachments": row["has_attachments"], "is_invite": row["is_invite"],
        "body_text": row["body"], "html_body": null
    })
}

/// One hit the store has never ingested: `row_id` and `selector` are null.
fn server_only_hit(account: &str, query: &str) -> Value {
    json!({
        "account": account, "mailbox": "Archive", "message_id": "<server-only@fixture.example>",
        "row_id": null, "selector": null, "from": "Old Colleague <old@example.com>",
        "to": "me@example.com", "cc": null, "reply_to": null, "bcc": null,
        "subject": format!("Server-only match for \"{query}\""),
        "date_display": "Mon, 3 Mar 2025 09:00:00 +0100", "date_sort": "2025-03-03T08:00:00",
        "flags": {"seen": true, "answered": false, "forwarded": false, "flagged": false},
        "has_attachments": false, "is_invite": false,
        "body_text": "A message only the server holds.\n", "html_body": null
    })
}

/// Text as HTML character data.
fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A body as the daemon's rendition shapes it: the CSP meta tag first, after
/// a leading doctype, which ends at its first `>` (`parse.rs`'s
/// `insert_at_document_start`). The tag carries the strict policy, the one
/// fixture mode keeps whatever `[reader] remote_images` says.
fn rendition(body: &str) -> String {
    let tag = format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">\n",
        mp_core::parse::csp_policy(false)
    );
    let lead = body.len() - body.trim_start().len();
    let rest = &body[lead..];
    let doctype = rest
        .get(..9)
        .is_some_and(|s| s.eq_ignore_ascii_case("<!doctype"));
    match rest.find('>').filter(|_| doctype) {
        Some(gt) => {
            let at = lead + gt + 1;
            format!("{}{tag}{}", &body[..at], &body[at..])
        }
        None => format!("{tag}{body}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    fn fixture() -> (Arc<Fixture>, std::sync::mpsc::Receiver<Incoming>) {
        let (tx, rx) = channel();
        (Arc::new(Fixture::load(tx).expect("fixtures load")), rx)
    }

    /// An invitation mail's change names each attendee it did not reach yet
    /// under what became of them, read off the domain as the TypeScript
    /// fixture's `imipReached` reads it, and leaves out an empty list.
    #[test]
    fn an_invitation_change_names_who_waits_in_the_outbox_and_who_was_refused() {
        let recipients = [
            "ada@example.com".to_string(),
            "bob@queued.example".to_string(),
            "cy@refused.example".to_string(),
        ];
        let reached = imip_reached(&recipients);
        assert_eq!(reached.told, ["ada@example.com"]);
        let mut result = json!({"account": "work", "event": "imip:1008"});
        reached.fill(&mut result);
        assert_eq!(
            result,
            json!({"account": "work", "event": "imip:1008",
                   "queued": [{"address": "bob@queued.example", "role": "To",
                               "delivered": false, "error": IMIP_DEFERRED_REASON}],
                   "refused": [{"address": "cy@refused.example", "role": "To",
                                "delivered": false, "error": SEND_REFUSED_REASON}]})
        );
        let parked = imip_reached(&["eve@parked.example".to_string()]);
        assert_eq!(
            parked.parked[0].error.as_deref(),
            Some(IMIP_NO_VERDICT_REASON)
        );
        assert!(parked.told.is_empty());
    }

    /// `config.get` names the `config.toml` written at load, whose accounts
    /// are `accounts.json`'s in its order, as `config.json`'s are.
    #[test]
    fn config_get_names_the_written_config_toml_which_matches_the_accounts() {
        let (f, _rx) = fixture();
        let answer = f.call("config.get", json!({})).expect("config.get");
        assert_eq!(answer["state"], "ok");
        let path = PathBuf::from(answer["path"].as_str().expect("path"));
        assert_eq!(path, f.root().join("config.toml"));
        let toml = fs::read_to_string(&path).expect("written");
        let accounts = f.call("account.list", json!({})).expect("accounts");
        let names: Vec<&str> = accounts["accounts"]
            .as_array()
            .expect("rows")
            .iter()
            .filter_map(|a| a["name"].as_str())
            .collect();
        let configured: Vec<&str> = answer["config"]["accounts"]
            .as_array()
            .expect("config accounts")
            .iter()
            .filter_map(|a| a["name"].as_str())
            .collect();
        assert_eq!(configured, names);
        let in_toml: Vec<&str> = toml
            .lines()
            .filter_map(|l| l.strip_prefix("name = \"")?.strip_suffix('"'))
            .collect();
        assert_eq!(in_toml, names);
        let log = f.call("diagnostic.log_path", json!({})).expect("log path");
        let log = PathBuf::from(log["path"].as_str().expect("path"));
        assert_eq!(log, f.root().join("logs").join(FIXTURE_LOG_NAME));
        let text = fs::read_to_string(&log).expect("log written");
        assert_eq!(text.lines().count(), FIXTURE_LOG_LINES);
        assert!(f.call("config.get", json!({"x": 1})).is_err());
    }

    #[test]
    fn the_fixtures_load_and_have_the_promised_size() {
        let (f, _rx) = fixture();
        let b: Bootstrap =
            serde_json::from_value(f.call("state.bootstrap", json!({})).expect("bootstrap"))
                .expect("decodes");
        assert_eq!(b.snapshot.accounts.len(), 2);
        let mailboxes: usize = b.snapshot.mailboxes.values().map(Vec::len).sum();
        assert_eq!(mailboxes, 6);
        let s = f.state();
        let messages: usize = s
            .messages
            .values()
            .flat_map(|m| m.values())
            .map(Vec::len)
            .sum();
        assert_eq!(messages, 22);
        assert_eq!(s.html.len(), 3);
        let hostile = s
            .html
            .values()
            .find(|h| h.contains("<script>"))
            .expect("a hostile body");
        for needle in [
            "http-equiv=\"refresh\"",
            "target=\"_blank\"",
            "src=\"https://",
            "<form",
        ] {
            assert!(
                hostile.contains(needle),
                "the hostile body carries {needle}"
            );
        }
    }

    #[test]
    fn counts_are_computed_from_the_rows() {
        let (f, _rx) = fixture();
        let answer = f
            .call("mailbox.list", json!({"account": "work"}))
            .expect("list");
        let inbox = &answer["mailboxes"][0];
        assert_eq!(inbox["slug"], "inbox");
        assert_eq!(inbox["total"], 8);
        assert_eq!(
            answer["mailboxes"][1]["total"], 2,
            "drafts count from the draft index"
        );
    }

    #[test]
    fn listing_rows_decode_as_protocol_rows() {
        let (f, _rx) = fixture();
        let answer = f
            .call(
                "message.list",
                json!({"account": "work", "mailbox": "inbox"}),
            )
            .expect("list");
        let rows = mp_client::queries::decode_message_rows(&answer);
        assert_eq!(rows.len(), 8);
        assert!(rows.iter().all(|r| r.id > 0 && !r.selector.is_empty()));
        assert!(answer["messages"][0].get("body").is_none());
    }

    #[test]
    fn refusals_read_like_daemon_refusals() {
        let (f, _rx) = fixture();
        let e = f
            .call("message.html", json!({"account": "work", "row_id": 1002}))
            .expect_err("no markup");
        assert_eq!(crate::error::rpc_code(&format!("{e:#}")), Some(-32602));
        let e = f
            .call("mailbox.list", json!({"account": "nobody"}))
            .expect_err("unknown");
        assert_eq!(crate::error::rpc_code(&format!("{e:#}")), Some(-32005));
    }

    #[test]
    fn a_server_search_streams_hits_and_finishes() {
        let (f, rx) = fixture();
        let started = f
            .call(
                "message.search_server",
                json!({"account": "work", "query": "ledger"}),
            )
            .expect("started");
        let op = started["operation_id"].as_str().expect("id").to_string();
        let mut hits = 0;
        loop {
            match rx.recv_timeout(Duration::from_secs(5)).expect("an event") {
                Incoming::Event(e) if e.kind == "message.server_hit" => hits += 1,
                Incoming::Event(e) if e.kind == "operation.finished" => {
                    assert_eq!(e.payload["operation_id"], op.as_str());
                    break;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(hits >= 2, "local matches plus one server-only hit");
    }

    #[test]
    fn message_ics_answers_the_source_in_base64_or_null() {
        let (f, _rx) = fixture();
        let door = crate::session::Door::Fixture(Arc::clone(&f));
        let q = crate::session::Budgeted {
            door: &door,
            budget: Duration::from_secs(1),
        };
        let ics = mp_client::queries::message_ics(&q, "work", INVITE_ROW)
            .expect("ics")
            .expect("a source");
        let text = String::from_utf8(ics).expect("utf-8");
        assert!(text.starts_with("BEGIN:VCALENDAR\r\n"), "{text}");
        assert!(text.contains("UID:steering-committee@fixture.example"));
        assert_eq!(
            mp_client::queries::message_ics(&q, "work", 9104).expect("undated"),
            None
        );
        let e = f
            .call("message.ics", json!({"account": "work", "row_id": 9201}))
            .expect_err("home's row");
        assert_eq!(crate::error::rpc_code(&format!("{e:#}")), Some(-32602));
        for (bytes, encoded) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
        ] {
            assert_eq!(base64(bytes), encoded);
        }
    }

    #[test]
    fn invite_cancel_flips_the_agenda_row_and_delivers_the_cancellation() {
        let (f, rx) = fixture();
        let before = inbox_ids(&f, "work", "inbox");
        f.simulate("invite_cancel").expect("cancel");
        let event = next_event(&rx);
        assert_eq!(event.kind, "state.invalidate");
        assert_eq!(event.payload["resource"], "mailbox:work/inbox");
        let row = f.state().calendar["work"]
            .iter()
            .find(|e| e.row_id == INVITE_ROW)
            .expect("the steering committee")
            .clone();
        assert!(row.cancelled);
        assert!(row.event.cancelled);
        let after = inbox_ids(&f, "work", "inbox");
        assert_eq!(after.len(), before.len() + 1);
        let (_, mail) = {
            let s = f.state();
            let (mailbox, row) = s.row("work", after[0]).expect("the new row");
            (mailbox.to_string(), row.clone())
        };
        assert_eq!(mail["subject"], "Cancelled: Steering committee");
        assert_eq!(mail["is_invite"], true);
        let ics = f.state().ics[&after[0]].clone();
        assert!(ics.contains("METHOD:CANCEL"), "{ics}");
    }

    #[test]
    fn invite_update_moves_the_start_and_raises_the_sequence() {
        let (f, rx) = fixture();
        f.simulate("invite_update").expect("update");
        assert_eq!(next_event(&rx).payload["resource"], "mailbox:work/inbox");
        let events = f.state().calendar["work"].clone();
        let row = events.iter().find(|e| e.row_id == INVITE_ROW).expect("row");
        assert_eq!(row.event.sequence, 1);
        assert_eq!(row.start_display, "2099-10-15 10:00");
        assert_eq!(row.start_sort, "2099-10-15T08:00:00");
        assert!(!row.cancelled);
        let ics = f.state().ics[&INVITE_ROW].clone();
        assert!(
            ics.contains("SEQUENCE:1") && ics.contains("DTSTART:20991015T080000Z"),
            "{ics}"
        );
        let newest = inbox_ids(&f, "work", "inbox")[0];
        assert!(f.state().ics.contains_key(&newest));
    }

    #[test]
    fn message_invite_answers_the_agenda_event_and_the_version_an_email_carried() {
        let (f, _rx) = fixture();
        let answer = f
            .call(
                "message.invite",
                json!({"account": "work", "row_id": INVITE_ROW}),
            )
            .expect("invite");
        assert_eq!(answer["event"]["summary"], "Steering committee");
        assert_eq!(answer["event"]["method"], "REQUEST");
        let plain = f
            .call("message.invite", json!({"account": "work", "row_id": 1009}))
            .expect("a plain email");
        assert!(plain["event"].is_null());
        let e = f
            .call(
                "message.invite",
                json!({"account": "work", "row_id": 424_242}),
            )
            .expect_err("no row");
        assert_eq!(crate::error::rpc_code(&format!("{e:#}")), Some(-32602));
        f.simulate("invite_cancel").expect("cancel");
        let newest = inbox_ids(&f, "work", "inbox")[0];
        let carried = f
            .call(
                "message.invite",
                json!({"account": "work", "row_id": newest}),
            )
            .expect("the cancellation");
        assert_eq!(carried["event"]["method"], "CANCEL");
        assert_eq!(carried["event"]["cancelled"], true);
        let card = f
            .call(
                "message.invite",
                json!({"account": "work", "row_id": INVITE_ROW}),
            )
            .expect("the original");
        assert_eq!(card["event"]["cancelled"], true, "row 1008's card follows");
        assert!(card["event_id"].is_null(), "work has no calendar backend");
        let server = f
            .call("message.invite", json!({"account": "home", "row_id": 9201}))
            .expect("home's invitation");
        assert_eq!(server["event_id"], "AAMkAD-dentist");
    }

    #[test]
    fn the_server_calendar_lists_views_a_range_and_hides_a_calendar() {
        let (f, rx) = fixture();
        let listed = f.call("calendar.list", json!({})).expect("list");
        let ids: Vec<&str> = listed["calendars"]
            .as_array()
            .expect("calendars")
            .iter()
            .filter_map(|c| c["id"].as_str())
            .collect();
        assert_eq!(ids, ["AAMk-cal-home", "AAMk-cal-holidays", "imip"]);
        let work = f
            .call("calendar.list", json!({"account": "work"}))
            .expect("work");
        assert_eq!(work["calendars"].as_array().map(Vec::len), Some(1));
        let week =
            json!({"start": "2099-10-12T00:00:00+02:00", "end": "2099-10-19T00:00:00+02:00"});
        let view = |params: &Value| -> Vec<String> {
            let answer = f.call("calendar.view", params.clone()).expect("view");
            answer["events"]
                .as_array()
                .expect("events")
                .iter()
                .filter_map(|e| e["id"].as_str().map(str::to_string))
                .collect()
        };
        assert_eq!(
            view(&week),
            [
                "AAMkAD-weekly-20991013",
                "AAMkAD-design",
                "imip:1008",
                "AAMkAD-robin",
                "AAMkAD-holiday"
            ]
        );
        let answer = f.call("calendar.view", week.clone()).expect("view");
        assert_eq!(answer["range"]["start"], "2099-10-11T22:00:00Z");
        let steering = answer["events"]
            .as_array()
            .expect("events")
            .iter()
            .find(|e| e["id"] == "imip:1008")
            .expect("the invitation's event")
            .clone();
        assert_eq!(steering["source"]["row_id"], INVITE_ROW);
        let day = json!({"start": "2099-10-16T00:00:00+02:00", "end": "2099-10-17T00:00:00+02:00"});
        assert_eq!(view(&day), ["AAMkAD-holiday"]);
        f.call(
            "calendar.set_visibility",
            json!({"account": "home", "calendar": "AAMk-cal-holidays", "visible": false}),
        )
        .expect("hidden");
        let changed = next_event(&rx);
        assert_eq!(changed.kind, "calendar.changed");
        assert_eq!(changed.payload["account"], "home");
        assert!(view(&day).is_empty());
        let mut hidden = day.clone();
        hidden["include_hidden"] = json!(true);
        assert_eq!(view(&hidden), ["AAMkAD-holiday"]);
        let e = f
            .call(
                "calendar.set_visibility",
                json!({"account": "home", "calendar": "nope", "visible": true}),
            )
            .expect_err("unknown");
        assert_eq!(crate::error::rpc_code(&format!("{e:#}")), Some(-32602));
    }

    /// `event.respond` refuses a word it does not take, an unknown event, a
    /// silent answer on an `imip:` event and a comment on an answer not
    /// sent, then settles with the answer.
    #[test]
    fn event_respond_refuses_a_silent_imip_answer_then_settles_with_the_answer() {
        let (f, rx) = fixture();
        f.set_rsvp_delay(Duration::ZERO);
        let sentence = |params: Value| {
            let e = f.call("event.respond", params).expect_err("refused");
            crate::error::refusal_sentence(&format!("{e:#}"))
                .unwrap_or_default()
                .to_string()
        };
        assert!(sentence(
            json!({"account": "home", "event": "AAMkAD-design", "response": "maybe"})
        )
        .contains("not \"maybe\""));
        assert_eq!(
            sentence(json!({"account": "home", "event": "nope", "response": "accept"})),
            "home has no event nope"
        );
        assert_eq!(
            sentence(json!({
                "account": "work", "event": "imip:1008", "response": "accept",
                "send_response": false
            })),
            IMIP_SILENT_REFUSAL
        );
        assert_eq!(
            sentence(json!({
                "account": "home", "event": "AAMkAD-design", "response": "decline",
                "comment": "On leave", "send_response": false
            })),
            SILENT_COMMENT_REFUSAL
        );
        assert_eq!(f.operation_count(), 0);
        let started = f
            .call(
                "event.respond",
                json!({
                    "account": "home", "event": "AAMkAD-design", "response": "decline",
                    "comment": " ", "send_response": false
                }),
            )
            .expect("started");
        let id = started["operation_id"].as_str().expect("id").to_string();
        let changed = next_event(&rx);
        assert_eq!(changed.kind, "calendar.changed");
        let finished = next_event(&rx);
        assert_eq!(finished.kind, KIND_OPERATION_FINISHED);
        assert_eq!(finished.payload["operation_id"], id.as_str());
        let result: mp_protocol::calendar::EventRespondResult =
            serde_json::from_value(finished.payload["result"].clone()).expect("a result");
        assert_eq!(result.response, "decline");
        assert_eq!(result.comment, None);
        assert!(!result.send_response && !result.delivered);
        assert_eq!(result.via, "server");
        let design = f
            .state()
            .server_event("event.respond", "home", "AAMkAD-design")
            .expect("the event");
        assert_eq!(design.own_response, "declined");
    }

    /// A proposed time takes the daemon's refusals word for word, before an
    /// operation exists, and settles with the slot as UTC instants.
    #[test]
    fn event_respond_proposes_a_new_time_and_refuses_what_the_daemon_refuses() {
        let (f, rx) = fixture();
        f.set_rsvp_delay(Duration::ZERO);
        let later = json!({"start": "2099-10-14T15:00", "zone": "Europe/Berlin"});
        let sentence = |params: Value| {
            let e = f.call("event.respond", params).expect_err("refused");
            crate::error::refusal_sentence(&format!("{e:#}"))
                .unwrap_or_default()
                .to_string()
        };
        assert_eq!(
            sentence(
                json!({"account": "home", "event": "AAMkAD-design", "response": "accept",
                            "proposed_time": later})
            ),
            PROPOSAL_WITH_ACCEPT_REFUSAL
        );
        assert_eq!(
            sentence(
                json!({"account": "work", "event": "imip:1008", "response": "tentative",
                            "proposed_time": later})
            ),
            IMIP_PROPOSAL_REFUSAL
        );
        assert_eq!(
            sentence(
                json!({"account": "home", "event": "AAMkAD-design", "response": "decline",
                            "send_response": false, "proposed_time": later})
            ),
            SILENT_PROPOSAL_REFUSAL
        );
        assert_eq!(f.operation_count(), 0);
        let started = f
            .call(
                "event.respond",
                json!({"account": "home", "event": "AAMkAD-design", "response": "tentative",
                       "proposed_time": later}),
            )
            .expect("started");
        let id = started["operation_id"].as_str().expect("id").to_string();
        assert_eq!(next_event(&rx).kind, "calendar.changed");
        let finished = next_event(&rx);
        assert_eq!(finished.payload["operation_id"], id.as_str());
        let result: mp_protocol::calendar::EventRespondResult =
            serde_json::from_value(finished.payload["result"].clone()).expect("a result");
        let slot = result.proposed_time.expect("the proposed slot");
        assert_eq!(slot.start, "2099-10-14T13:00:00Z");
    }

    #[test]
    fn a_repeated_cancel_or_delete_settles_with_the_first_result_and_another_is_refused() {
        let (f, rx) = fixture();
        f.set_rsvp_delay(Duration::ZERO);
        let sentence = |method: &str, params: Value| {
            let e = f.call(method, params).expect_err("refused");
            crate::error::refusal_sentence(&format!("{e:#}"))
                .unwrap_or_default()
                .to_string()
        };
        // The result an operation settles with, after its `calendar.changed`.
        let settled = |method: &str, params: Value| {
            let started = f.call(method, params).expect("started");
            assert_eq!(next_event(&rx).kind, "calendar.changed");
            let finished = next_event(&rx);
            assert_eq!(finished.kind, KIND_OPERATION_FINISHED);
            assert_eq!(finished.payload["operation_id"], started["operation_id"]);
            finished.payload["result"].clone()
        };
        let robin = json!({"account": "home", "event": "AAMkAD-robin"});
        let first = settled("event.cancel", robin.clone());
        assert_eq!(first["event"], "AAMkAD-robin");
        assert!(!first["notified"].as_array().expect("notified").is_empty());
        assert_eq!(settled("event.cancel", robin.clone()), first);
        assert_eq!(
            sentence("event.delete", robin),
            "home has no event AAMkAD-robin"
        );
        assert_eq!(
            sentence("event.cancel", json!({"account": "home", "event": "nope"})),
            "home has no event nope"
        );
        // The user's copy of a meeting its organizer cancelled is deleted.
        f.state()
            .server_events
            .iter_mut()
            .find(|e| e.id == "AAMkAD-dentist")
            .expect("the dentist")
            .cancelled = true;
        let dentist = json!({"account": "home", "event": "AAMkAD-dentist"});
        let first = settled("event.delete", dentist.clone());
        assert_eq!(first, json!({"account": "home", "event": "AAMkAD-dentist"}));
        assert_eq!(settled("event.delete", dentist.clone()), first);
        assert_eq!(
            sentence("event.cancel", dentist),
            "home has no event AAMkAD-dentist"
        );
    }

    #[test]
    fn calendar_rsvp_refuses_graph_first_then_settles_with_the_reply() {
        let (f, rx) = fixture();
        f.set_rsvp_delay(Duration::ZERO);
        let e = f
            .call("calendar.rsvp", json!({"account": "home"}))
            .expect_err("graph");
        let text = format!("{e:#}");
        assert_eq!(
            crate::error::refusal_sentence(&text),
            Some(GRAPH_RSVP_REFUSAL)
        );
        assert_eq!(f.operation_count(), 0);
        let e = f
            .call(
                "calendar.rsvp",
                json!({"account": "work", "row_id": INVITE_ROW, "response": "maybe"}),
            )
            .expect_err("a bad word");
        assert!(format!("{e:#}").contains("not \"maybe\""), "{e:#}");
        let e = f
            .call(
                "calendar.rsvp",
                json!({"account": "work", "row_id": 1009, "response": "accept"}),
            )
            .expect_err("no invitation");
        assert!(
            format!("{e:#}").contains("carries no invitation to reply to"),
            "{e:#}"
        );
        let started = f
            .call(
                "calendar.rsvp",
                json!({"account": "work", "row_id": INVITE_ROW, "response": "tentative"}),
            )
            .expect("started");
        let id = started["operation_id"].as_str().expect("id").to_string();
        let sent = next_event(&rx);
        assert_eq!(sent.kind, "state.invalidate");
        assert_eq!(sent.payload["resource"], "mailbox:work/sent");
        let finished = next_event(&rx);
        assert_eq!(finished.kind, KIND_OPERATION_FINISHED);
        assert_eq!(finished.payload["operation_id"], id.as_str());
        let result = &finished.payload["result"];
        assert_eq!(result["response"], "tentative");
        assert_eq!(result["subject"], "Tentative: Steering committee");
        assert_eq!(result["organizer"], "chair@example.com");
        assert_eq!(result["delivered"], true);
        assert_eq!(
            result["selector"],
            "mp://work/inbox/invitation-steering-comm-1008@fixture.example"
        );
        let events = f.state().calendar["work"].clone();
        let row = events.iter().find(|e| e.row_id == INVITE_ROW).expect("row");
        assert_eq!(row.event.rsvp, "tentative");
    }

    #[test]
    fn send_invite_refuses_in_the_daemon_order_then_files_the_invitation_on_the_agenda() {
        let (f, rx) = fixture();
        f.set_send_delay(Duration::ZERO);
        let sentence = |params: Value| {
            let e = f.call("send.invite", params).expect_err("refused");
            crate::error::refusal_sentence(&format!("{e:#}"))
                .unwrap_or_default()
                .to_string()
        };
        assert_eq!(sentence(json!({"account": "home"})), GRAPH_INVITE_REFUSAL);
        assert_eq!(
            sentence(json!({"account": "work"})),
            "An invitation needs a summary"
        );
        assert_eq!(
            sentence(json!({"account": "work", "subject": "Kick-off"})),
            "An invitation needs a start"
        );
        let timed = json!({"account": "work", "subject": "Kick-off", "start": "2099-12-01T10:00"});
        assert_eq!(
            sentence(timed.clone()),
            "An invite needs --end or --duration"
        );
        let mut both = timed.clone();
        both["end"] = json!("2099-12-01T11:00");
        both["duration"] = json!("1h");
        assert_eq!(
            sentence(both),
            "Provide exactly one of --end or --duration, not both"
        );
        let mut nobody = timed.clone();
        nobody["duration"] = json!("1h");
        assert_eq!(
            sentence(nobody.clone()),
            "An invitation by mail needs at least one attendee: --to or --cc"
        );
        assert_eq!(f.operation_count(), 0);
        let mut invite = nobody;
        invite["to"] = json!("Robin <robin@example.com>, kim@example.com");
        invite["location"] = json!("Room 4.12");
        let started = f.call("send.invite", invite).expect("started");
        let id = started["operation_id"].as_str().expect("id").to_string();
        assert_eq!(next_event(&rx).payload["resource"], "mailbox:work/sent");
        let finished = next_event(&rx);
        assert_eq!(finished.payload["operation_id"], id.as_str());
        let outcome: SendOutcome =
            serde_json::from_value(finished.payload["result"].clone()).expect("SendOutcome");
        let to: Vec<&str> = outcome
            .recipients
            .iter()
            .map(|r| r.address.as_str())
            .collect();
        assert_eq!(to, ["robin@example.com", "kim@example.com"]);
        let events = f.state().calendar["work"].clone();
        let mine = events
            .iter()
            .find(|e| e.subject == "Kick-off")
            .expect("on the agenda");
        assert!(mine.is_organizer);
        assert_eq!(mine.start_sort, "2099-12-01T10:00:00");
        assert_eq!(mine.start_display, "2099-12-01 10:00");
        assert_eq!(mine.event.location.as_deref(), Some("Room 4.12"));
        assert_eq!(mine.event.attendees.len(), 2);
    }

    #[test]
    fn send_fail_fails_the_next_invitation_too() {
        let (f, rx) = fixture();
        f.set_send_delay(Duration::ZERO);
        f.simulate("send_fail").expect("armed");
        let started = f
            .call(
                "send.invite",
                json!({
                    "account": "work", "subject": "Kick-off", "start": "2099-12-01T10:00",
                    "duration": "1h", "to": "robin@example.com"
                }),
            )
            .expect("started");
        assert_eq!(next_event(&rx).payload["resource"], "outbox:work");
        let finished = next_event(&rx);
        assert_eq!(finished.payload["operation_id"], started["operation_id"]);
        assert_eq!(finished.payload["state"], "failed");
        let parked = f.outbox_rows("work");
        assert_eq!(
            parked.last().map(|r| r.outstanding.clone()),
            Some(vec!["robin@example.com".to_string()])
        );
    }

    #[test]
    fn rsvp_fail_fails_the_next_rsvp_and_parks_a_failed_outbox_row() {
        let (f, rx) = fixture();
        f.set_rsvp_delay(Duration::ZERO);
        f.simulate("rsvp_fail").expect("armed");
        let started = f
            .call(
                "calendar.rsvp",
                json!({"account": "work", "row_id": INVITE_ROW, "response": "accept"}),
            )
            .expect("started");
        let id = started["operation_id"].as_str().expect("id").to_string();
        assert_eq!(next_event(&rx).payload["resource"], "outbox:work");
        let finished = next_event(&rx);
        assert_eq!(finished.payload["operation_id"], id.as_str());
        assert_eq!(finished.payload["state"], "failed");
        assert_eq!(finished.payload["error"]["message"], SEND_FAIL_REASON);
        let rows = f.outbox_rows("work");
        let parked = rows.last().expect("a row");
        assert_eq!(parked.state, "failed");
        assert_eq!(parked.outstanding, vec!["chair@example.com".to_string()]);
        let events = f.state().calendar["work"].clone();
        let row = events.iter().find(|e| e.row_id == INVITE_ROW).expect("row");
        assert_eq!(
            row.event.rsvp, "needs-action",
            "a failed reply changes nothing"
        );
        // Once: the next one goes out.
        f.call(
            "calendar.rsvp",
            json!({"account": "work", "row_id": INVITE_ROW, "response": "accept"}),
        )
        .expect("started");
        assert_eq!(next_event(&rx).payload["resource"], "mailbox:work/sent");
    }

    #[test]
    fn contact_search_matches_address_and_name_in_score_order_up_to_the_limit() {
        let (f, _rx) = fixture();
        let search = |params: Value| f.call("contact.search", params).expect("searched");
        let all = search(json!({"account": "work", "query": "", "limit": 1000}));
        assert_eq!(all["account"], "work");
        assert_eq!(all["contacts"].as_array().expect("rows").len(), 25);
        let first = &all["contacts"][0];
        for key in [
            "address",
            "display_name",
            "sent_to",
            "sent_cc",
            "received",
            "score",
        ] {
            assert!(!first[key].is_null(), "{key}");
        }
        let default = search(json!({"account": "work", "query": ""}));
        assert_eq!(default["contacts"].as_array().expect("rows").len(), 20);
        let hits = search(json!({"account": "work", "query": "EXAMPLE.com", "limit": 1000}));
        let scores: Vec<u64> = hits["contacts"]
            .as_array()
            .expect("rows")
            .iter()
            .map(|r| r["score"].as_u64().expect("score"))
            .collect();
        assert!(scores.windows(2).all(|w| w[0] >= w[1]), "{scores:?}");
        let by_name = search(json!({"account": "work", "query": "doe, j", "limit": 5}));
        assert_eq!(by_name["contacts"][0]["address"], "jane.doe@example.com");
        assert_eq!(by_name["query"], "doe, j");
        let home = search(json!({"account": "home", "query": "", "limit": 1000}));
        assert_eq!(home["contacts"].as_array().expect("rows").len(), 3);
        assert!(f
            .call("contact.search", json!({"account": "work", "q": "x"}))
            .is_err());
        assert!(f
            .call("contact.search", json!({"account": "nobody", "query": ""}))
            .is_err());
    }

    #[test]
    fn contact_rebuild_reports_its_phase_then_settles_written() {
        let (f, rx) = fixture();
        f.set_rebuild_delay(Duration::ZERO);
        let started = f
            .call("contact.rebuild", json!({"account": "work"}))
            .expect("started");
        let id = started["operation_id"].as_str().expect("id").to_string();
        let progress = next_event(&rx);
        assert_eq!(progress.kind, KIND_OPERATION_PROGRESS);
        assert_eq!(
            progress.payload,
            json!({
                "operation_id": id, "phase": "contacts", "done": 0,
                "total": null, "message": "work"
            })
        );
        // A written index is announced to every client before the settle.
        let changed = next_event(&rx);
        assert_eq!(changed.kind, "contact.changed");
        assert_eq!(changed.payload, json!({"account": "work", "contacts": 25}));
        let finished = next_event(&rx);
        assert_eq!(finished.kind, KIND_OPERATION_FINISHED);
        assert_eq!(finished.payload["state"], "succeeded");
        let result = &finished.payload["result"];
        assert_eq!(result["account"], "work");
        assert_eq!(result["contacts"], 25);
        assert_eq!(result["kept"], 0);
        assert_eq!(result["saved"], "written");
        assert!(result["cache_path"]
            .as_str()
            .expect("path")
            .ends_with("work/contacts-cache.json"));
    }

    #[test]
    fn rebuild_refused_settles_the_next_rebuild_refused_shrunk_once() {
        let (f, rx) = fixture();
        f.set_rebuild_delay(Duration::ZERO);
        f.simulate("rebuild_refused").expect("armed");
        f.call("contact.rebuild", json!({"account": "work"}))
            .expect("started");
        next_event(&rx);
        let result = next_event(&rx).payload["result"].clone();
        assert_eq!(result["saved"], "refused_shrunk");
        assert_eq!(result["contacts"], REFUSED_REBUILD_FOUND);
        assert_eq!(result["kept"], 25);
        f.call("contact.rebuild", json!({"account": "work"}))
            .expect("started");
        next_event(&rx);
        assert_eq!(
            next_event(&rx).kind,
            "contact.changed",
            "a written index is announced"
        );
        assert_eq!(next_event(&rx).payload["result"]["saved"], "written");
    }

    /// `new_mail` delivers a message to `work`'s inbox, announces its counts,
    /// and then the new mail itself as the daemon's `mail.arrived` would,
    /// presented by this app (PERSO-186).
    #[test]
    fn simulated_new_mail_is_announced_for_this_app_to_present() {
        let (f, rx) = fixture();
        f.simulate("new_mail").expect("new mail");
        assert_eq!(next_event(&rx).kind, "state.invalidate");
        let arrived = next_event(&rx);
        assert_eq!(arrived.kind, "mail.arrived");
        let arrived: mp_protocol::events::MailArrived =
            serde_json::from_value(arrived.payload).expect("a MailArrived");
        assert_eq!(arrived.account, "work");
        assert_eq!(arrived.presenter_connection, Some(CONNECTION));
        assert_eq!(arrived.arrivals.len(), 1);
        assert!(arrived.arrivals[0]
            .subject
            .starts_with("New fixture message "));
    }

    /// `reminder` fires the first timed server event's reminder as the
    /// daemon would, presented by this app; `calendar.reminders` lists it
    /// and a dismissal takes it off with `calendar.reminders_changed`.
    #[test]
    fn a_simulated_reminder_is_listed_and_dismissed() {
        let (f, rx) = fixture();
        let listed = f.call("calendar.reminders", json!({})).expect("reminders");
        assert_eq!(listed["reminders"], json!([]));
        f.simulate("reminder").expect("a reminder");
        let fired = next_event(&rx);
        assert_eq!(fired.kind, "calendar.reminder");
        assert_eq!(fired.payload["presenter"], "gui");
        assert_eq!(fired.payload["presenter_connection"], CONNECTION);
        assert_eq!(
            f.call("state.bootstrap", json!({})).unwrap()["connection"],
            CONNECTION
        );
        let (account, event) = (
            fired.payload["account"].as_str().unwrap().to_string(),
            fired.payload["event"].as_str().unwrap().to_string(),
        );
        let listed = f.call("calendar.reminders", json!({})).expect("reminders");
        assert_eq!(listed["reminders"][0]["event"], event.as_str());
        f.call(
            "calendar.dismiss_reminder",
            json!({"account": account, "event": event}),
        )
        .expect("dismissed");
        assert_eq!(next_event(&rx).kind, "calendar.reminders_changed");
        let listed = f.call("calendar.reminders", json!({})).expect("reminders");
        assert_eq!(listed["reminders"], json!([]));
        let e = f
            .call(
                "calendar.snooze_reminder",
                json!({"account": account, "event": "nope", "minutes": 5}),
            )
            .expect_err("no such event");
        assert_eq!(crate::error::rpc_code(&format!("{e:#}")), Some(-32602));
    }

    /// The next event, within five seconds.
    fn next_event(rx: &std::sync::mpsc::Receiver<Incoming>) -> EventEnvelope {
        match rx.recv_timeout(Duration::from_secs(5)).expect("an event") {
            Incoming::Event(e) => e,
            other => panic!("expected an event, got {other:?}"),
        }
    }

    fn inbox_ids(f: &Arc<Fixture>, account: &str, mailbox: &str) -> Vec<i64> {
        f.state().messages[account]
            .get(mailbox)
            .map(|rows| rows.iter().filter_map(|r| r["id"].as_i64()).collect())
            .unwrap_or_default()
    }

    #[test]
    fn a_queued_mutation_answers_first_and_drains_the_counts_after() {
        let (f, rx) = fixture();
        f.set_drain_delay(Duration::from_millis(50));
        let answer = f
            .call(
                "message.archive",
                json!({"account": "work", "row_id": 1001, "settle": false}),
            )
            .expect("archived");
        assert_eq!(answer["mailbox"], "inbox");
        assert_eq!(answer["id"], "inbox/1");
        assert_eq!(answer["moved_to"]["mailbox"], "archive");
        assert_eq!(
            answer["moved_to"]["selector"],
            "mp://work/archive/quarterly-ledger-review-1001@fixture.example",
            "the canonical selector, the bare Message-ID, as the daemon answers (PERSO-210)"
        );
        assert!(
            rx.try_recv().is_err(),
            "the mutation itself publishes nothing"
        );
        let mut resources = vec![
            next_event(&rx).payload["resource"].clone(),
            next_event(&rx).payload["resource"].clone(),
        ];
        resources.sort_by_key(|r| r.to_string());
        assert_eq!(resources, ["mailbox:work/archive", "mailbox:work/inbox"]);
        assert!(!inbox_ids(&f, "work", "inbox").contains(&1001));
        assert!(inbox_ids(&f, "work", "archive").contains(&1001));
    }

    #[test]
    fn a_burst_of_mutations_is_one_drain() {
        let (f, rx) = fixture();
        f.set_drain_delay(Duration::from_millis(100));
        for row in [1001, 1002, 1003] {
            f.call(
                "message.set_read",
                json!({"account": "work", "row_id": row, "read": false, "settle": false}),
            )
            .expect("set");
        }
        let e = next_event(&rx);
        assert_eq!(
            (e.kind.as_str(), &e.payload["resource"]),
            ("state.invalidate", &json!("mailbox:work/inbox"))
        );
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
    }

    #[test]
    fn mutations_refuse_like_the_daemon() {
        let (f, _rx) = fixture();
        let code = |method: &str, params: Value| {
            let e = f.call(method, params).expect_err("refused");
            crate::error::rpc_code(&format!("{e:#}"))
        };
        assert_eq!(
            code(
                "message.archive",
                json!({"account": "work", "row_id": 424242})
            ),
            Some(-32602)
        );
        assert_eq!(
            code(
                "message.archive",
                json!({"account": "work", "row_id": 1015})
            ),
            Some(-32602),
            "a row of another account"
        );
        assert_eq!(
            code(
                "message.archive",
                json!({"account": "nobody", "row_id": 1001})
            ),
            Some(-32005)
        );
        assert_eq!(
            code(
                "message.move",
                json!({"account": "work", "row_id": 1001, "destination": "drafts"})
            ),
            Some(-32602)
        );
        let e = f
            .call(
                "message.move",
                json!({"account": "work", "row_id": 1001, "destination": "inbox"}),
            )
            .expect_err("a move into the row's own mailbox");
        assert_eq!(crate::error::rpc_code(&format!("{e:#}")), Some(-32602));
        assert!(format!("{e:#}").contains(" is already in inbox"), "{e:#}");
        assert_eq!(
            code(
                "message.set_flag",
                json!({"account": "work", "row_id": 1001})
            ),
            Some(-32602),
            "the new state is required"
        );
        assert_eq!(inbox_ids(&f, "work", "inbox").len(), 8, "nothing moved");
    }

    #[test]
    fn a_rollback_restores_the_rows_and_says_how_many() {
        let (f, rx) = fixture();
        f.set_drain_delay(Duration::from_secs(60));
        let before = f.state().messages.clone();
        for (method, params) in [
            ("message.archive", json!({"row_id": 1001})),
            ("message.delete", json!({"row_id": 1003})),
            (
                "message.move",
                json!({"row_id": 1004, "destination": "Sent"}),
            ),
            ("message.set_flag", json!({"row_id": 1005, "flagged": true})),
            ("message.set_read", json!({"row_id": 1002, "read": false})),
        ] {
            let mut params = params;
            params["account"] = json!("work");
            params["settle"] = json!(false);
            f.call(method, params).expect(method);
        }
        f.call(
            "message.set_read",
            json!({"account": "home", "row_id": 1015, "read": false, "settle": false}),
        )
        .expect("home");
        assert_ne!(f.state().messages, before);

        f.simulate("rollback:1").expect("one");
        let e = next_event(&rx);
        assert_eq!(e.kind, KIND_MUTATIONS_ROLLED_BACK);
        assert_eq!(e.payload, json!({"account": "home", "failed": 1}));

        f.simulate("rollback").expect("the rest");
        assert_eq!(f.state().messages, before, "every row is back where it was");
        let rolled: Vec<Value> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|i| match i {
                Incoming::Event(e) if e.kind == KIND_MUTATIONS_ROLLED_BACK => Some(e.payload),
                _ => None,
            })
            .collect();
        assert_eq!(rolled, [json!({"account": "work", "failed": 5})]);
        assert!(f.simulate("rollback").is_err(), "nothing is left");
    }

    #[test]
    fn a_discarded_draft_is_removed_and_an_approved_one_refused() {
        let (f, rx) = fixture();
        let answer = f
            .call(
                "draft.discard",
                json!({"account": "work", "id": "offsite-note"}),
            )
            .expect("discarded");
        assert_eq!(answer["selector"], "mp://work/drafts/offsite-note");
        assert_eq!(answer["status"], "draft");
        let e = next_event(&rx);
        assert_eq!(e.kind, "state.remove");
        assert_eq!(e.payload["resource"], "draft:work/offsite-note");
        let listed = f
            .call("draft.list", json!({"account": "work"}))
            .expect("list");
        assert_eq!(listed["drafts"].as_array().map(Vec::len), Some(1));
        let b: Bootstrap =
            serde_json::from_value(f.call("state.bootstrap", json!({})).expect("b")).expect("b");
        assert_eq!(b.snapshot.drafts["work"].len(), 1);

        let path = f.state().drafts["work"].drafts[0].path.clone();
        mp_core::draft::mark_as_approved(Path::new(&path)).expect("approved");
        let e = f
            .call(
                "draft.discard",
                json!({"account": "work", "id": "angebot-antwort"}),
            )
            .expect_err("approved");
        assert!(format!("{e:#}").contains("is approved"));
    }

    #[test]
    fn the_seeded_hold_is_in_the_bootstrap_and_the_status() {
        let (f, _rx) = fixture();
        let b: Bootstrap =
            serde_json::from_value(f.call("state.bootstrap", json!({})).expect("b")).expect("b");
        assert_eq!(b.snapshot.holds.len(), 1);
        let seed = &b.snapshot.holds[0];
        assert_eq!(seed.operation_id, "fixture-hold-seed");
        assert!(seed.remaining_secs > 0 && seed.remaining_secs <= 60);
        assert!(seed.fires_at.ends_with('Z') && seed.fires_at.len() == 20);
        let work = f
            .call("send.hold_status", json!({"account": "work"}))
            .expect("status");
        assert_eq!(work["holds"].as_array().map(Vec::len), Some(1));
        let home = f
            .call("send.hold_status", json!({"account": "home"}))
            .expect("status");
        assert_eq!(home["holds"], json!([]));
        assert!(f
            .call("send.hold_status", json!({"account": "work", "x": 1}))
            .is_err());
    }

    #[test]
    fn a_simulated_hold_counts_down_and_fires() {
        let (f, rx) = fixture();
        f.set_hold_second(Duration::from_millis(50));
        f.simulate("hold").expect("hold");
        let started = next_event(&rx);
        assert_eq!(started.kind, KIND_SEND_HOLD_STARTED);
        assert_eq!(started.payload["remaining_secs"], SIMULATED_HOLD_SECS);
        let id = started.payload["operation_id"].clone();
        let mut ticks = Vec::new();
        loop {
            let e = next_event(&rx);
            assert_eq!(e.payload["operation_id"], id);
            match e.kind.as_str() {
                KIND_SEND_HOLD_TICK => ticks.push(e.payload["remaining_secs"].as_u64()),
                KIND_SEND_HOLD_FIRED => {
                    assert_eq!(e.payload["remaining_secs"], 0);
                    break;
                }
                other => panic!("unexpected {other}"),
            }
        }
        // Off the deadline, so a late wake skips a second rather than
        // drifting: strictly down, never 0, never the full window.
        let ticks: Vec<u64> = ticks.into_iter().map(Option::unwrap_or_default).collect();
        assert!(!ticks.is_empty());
        assert!(ticks.windows(2).all(|w| w[0] > w[1]), "{ticks:?}");
        assert!(
            ticks.iter().all(|t| (1..SIMULATED_HOLD_SECS).contains(t)),
            "{ticks:?}"
        );
        let listing = f.call("send.hold_status", json!({})).expect("status");
        let ids: Vec<&Value> = listing["holds"]
            .as_array()
            .expect("holds")
            .iter()
            .map(|h| &h["operation_id"])
            .collect();
        assert_eq!(ids, [&json!("fixture-hold-seed")], "the fired hold is gone");
    }

    #[test]
    fn a_cancelled_hold_stops_and_cannot_be_cancelled_twice() {
        let (f, rx) = fixture();
        // The fire is ten of these away, far past the cancel below.
        f.set_hold_second(Duration::from_millis(100));
        f.simulate("hold").expect("hold");
        let id = next_event(&rx).payload["operation_id"]
            .as_str()
            .expect("id")
            .to_string();
        assert_eq!(next_event(&rx).kind, KIND_SEND_HOLD_TICK);
        let answer = f
            .call("send.cancel_hold", json!({"operation_id": id}))
            .expect("cancelled");
        assert_eq!(answer["cancelled"], true);
        // A tick posted between the first one and the cancel is still queued.
        let cancelled = loop {
            let e = next_event(&rx);
            if e.kind != KIND_SEND_HOLD_TICK {
                break e;
            }
        };
        assert_eq!(cancelled.kind, KIND_SEND_HOLD_CANCELLED);
        assert_eq!(cancelled.payload["remaining_secs"], 0);
        assert_eq!(answer["revision"], cancelled.revision);
        assert!(
            rx.recv_timeout(Duration::from_millis(500)).is_err(),
            "no tick and no fire after the cancel"
        );
        let e = f
            .call("send.cancel_hold", json!({"operation_id": id}))
            .expect_err("gone");
        assert_eq!(crate::error::rpc_code(&format!("{e:#}")), Some(-32602));
    }

    #[test]
    fn a_sync_pass_drains_completes_and_settles() {
        let (f, rx) = fixture();
        f.set_sync_delay(Duration::ZERO);
        f.set_drain_delay(Duration::from_secs(60));
        f.call(
            "message.delete",
            json!({"account": "work", "row_id": 1009, "settle": false}),
        )
        .expect("deleted");
        let op = f
            .call("sync.quick", json!({"account": "work"}))
            .expect("started")["operation_id"]
            .clone();
        let kinds: Vec<String> = (0..3).map(|_| next_event(&rx).kind).collect();
        assert_eq!(
            kinds,
            [
                "state.invalidate",
                KIND_SYNC_COMPLETED,
                KIND_OPERATION_FINISHED
            ]
        );
        let status = f
            .call("operation.status", json!({"operation_id": op}))
            .expect("status");
        assert_eq!(status["state"], "succeeded");

        f.call("sync.full", json!({"account": "home"}))
            .expect("started");
        let completed = next_event(&rx);
        assert_eq!(completed.payload["severity"], "error");
        let finished = next_event(&rx);
        assert_eq!(finished.payload["state"], "failed");
        assert!(f
            .call("sync.full", json!({"account": "work", "limit": 5}))
            .is_err());
    }

    #[test]
    fn the_seeded_drafts_are_files_with_frontmatter_in_a_per_run_dir() {
        let (f, _rx) = fixture();
        let listed = f
            .call("draft.list", json!({"account": "work"}))
            .expect("list");
        let listing: DraftListing = serde_json::from_value(listed).expect("decodes");
        let ids: Vec<&str> = listing.drafts.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["angebot-antwort", "offsite-note"], "the seed order");
        let root = f.state().root.clone();
        assert!(root
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("mp-desktop-fixture-")));
        for draft in &listing.drafts {
            assert!(Path::new(&draft.path).starts_with(root.join("drafts/work")));
            let text = fs::read_to_string(&draft.path).expect("a real file");
            assert!(
                text.starts_with(&format!("---\nid: {}\n", draft.id)),
                "{text}"
            );
        }
        let angebot = &listing.drafts[0];
        assert_eq!(angebot.to.as_deref(), Some("robin@example.com"));
        assert!(angebot.valid && angebot.ready);
        assert!(!listing.drafts[1].ready, "no recipient, no subject");
        let b: Bootstrap =
            serde_json::from_value(f.call("state.bootstrap", json!({})).expect("b")).expect("b");
        assert_eq!(b.snapshot.drafts["work"][0].path, angebot.path);
    }

    #[test]
    fn a_broken_draft_is_published_invalid_skipped_and_refused() {
        let (f, rx) = fixture();
        assert!(
            f.simulate("editor_save").is_err(),
            "nothing was opened in the editor yet"
        );
        let path = f.state().drafts["work"].drafts[1].path.clone();
        f.record_editor(&path, vec!["zed".into(), path.clone()]);
        f.simulate("editor_invalid").expect("broken");
        let e = next_event(&rx);
        assert_eq!(e.kind, KIND_DRAFT_INVALID);
        let invalid: DraftInvalid = serde_json::from_value(e.payload).expect("decodes");
        assert_eq!(
            (
                invalid.account.as_str(),
                invalid.id.as_str(),
                invalid.path.as_str()
            ),
            ("work", "offsite-note", path.as_str())
        );
        assert!(!invalid.diagnostics.is_empty());

        let listed = f
            .call("draft.list", json!({"account": "work"}))
            .expect("list");
        assert_eq!(listed["drafts"].as_array().map(Vec::len), Some(1));
        assert_eq!(listed["skipped"][0]["path"], path.as_str());
        let b: Bootstrap =
            serde_json::from_value(f.call("state.bootstrap", json!({})).expect("b")).expect("b");
        let row = b.snapshot.drafts["work"]
            .iter()
            .find(|d| d.id == "offsite-note")
            .expect("the invalid row");
        assert_eq!((row.status.as_str(), row.valid), ("invalid", false));
        for method in ["draft.approve", "draft.preview", "draft.html"] {
            let e = f
                .call(method, json!({"account": "work", "id": "offsite-note"}))
                .expect_err("unparseable");
            assert_eq!(
                crate::error::rpc_code(&format!("{e:#}")),
                Some(-32010),
                "{method}"
            );
        }
        f.simulate("editor_save").expect("saved, still broken");
        assert_eq!(next_event(&rx).kind, KIND_DRAFT_INVALID);
    }

    #[test]
    fn a_created_draft_takes_its_name_and_a_discard_removes_the_file() {
        let (f, rx) = fixture();
        let created = f
            .call("draft.create", json!({"account": "home", "name": "note"}))
            .expect("created");
        let path = created["path"].as_str().expect("path").to_string();
        assert!(path.ends_with("/drafts/home/note.md"));
        assert_eq!(next_event(&rx).kind, KIND_DRAFT_CHANGED);
        let id = created["id"].as_str().expect("id");
        let discarded = f
            .call("draft.discard", json!({"account": "home", "id": id}))
            .expect("discarded");
        assert_eq!(discarded["status"], "draft");
        assert!(!Path::new(&path).exists());
        assert_eq!(next_event(&rx).kind, "state.remove");
    }

    /// `draft.create` records a signature it was asked for in the draft's
    /// `signature:` frontmatter, as the daemon does, and records none for the
    /// account default or for `no_signature`.
    #[test]
    fn a_created_draft_records_the_signature_it_was_asked_for() {
        let (f, _rx) = fixture();
        let frontmatter = |name: &str, params: Value| {
            let mut params = params;
            params["account"] = json!("work");
            params["name"] = json!(name);
            let created = f.call("draft.create", params).expect("created");
            let text = fs::read_to_string(created["path"].as_str().expect("path")).unwrap();
            text.split("\n---").next().unwrap().to_string()
        };
        let named = frontmatter("named", json!({"signature": "short"}));
        assert!(named.contains("signature: \"short\""), "{named}");
        let default = frontmatter("default", json!({}));
        assert!(!default.contains("signature:"), "{default}");
        let none = frontmatter("none", json!({"signature": "short", "no_signature": true}));
        assert!(!none.contains("signature:"), "{none}");
    }

    #[test]
    fn a_restart_forgets_holds_and_the_journal() {
        let (f, _rx) = fixture();
        f.call(
            "message.set_flag",
            json!({"account": "work", "row_id": 1001, "flagged": true}),
        )
        .expect("flagged");
        f.simulate("restart").expect("restart");
        let b = f.call("state.bootstrap", json!({})).expect("b");
        assert_eq!(b["snapshot"]["holds"], json!([]));
        assert!(f.simulate("rollback").is_err());
    }

    // -- Sends --------------------------------------------------------------

    /// A fixture whose sends run at once and whose hold seconds are short.
    fn sending() -> (Arc<Fixture>, std::sync::mpsc::Receiver<Incoming>) {
        let (f, rx) = fixture();
        f.set_send_delay(Duration::ZERO);
        f.set_hold_second(Duration::from_millis(20));
        (f, rx)
    }

    /// Approve `id` of `work`, and drop the watcher event it publishes.
    fn approve(f: &Arc<Fixture>, rx: &std::sync::mpsc::Receiver<Incoming>, id: &str) {
        f.call("draft.approve", json!({"account": "work", "id": id}))
            .expect("approved");
        assert_eq!(next_event(rx).kind, KIND_DRAFT_CHANGED);
    }

    /// Every event up to and including `op`'s `operation.finished`.
    fn until_finished(rx: &std::sync::mpsc::Receiver<Incoming>, op: &Value) -> Vec<EventEnvelope> {
        let mut out = Vec::new();
        loop {
            let e = next_event(rx);
            let done = e.kind == KIND_OPERATION_FINISHED && e.payload["operation_id"] == *op;
            out.push(e);
            if done {
                return out;
            }
        }
    }

    fn kinds(events: &[EventEnvelope]) -> Vec<String> {
        events
            .iter()
            .map(|e| match e.kind.as_str() {
                "state.invalidate" | "state.remove" => {
                    format!(
                        "{} {}",
                        e.kind,
                        e.payload["resource"].as_str().unwrap_or_default()
                    )
                }
                other => other.to_string(),
            })
            .collect()
    }

    fn angebot_path(f: &Arc<Fixture>) -> String {
        let listing = f
            .call("draft.list", json!({"account": "work"}))
            .expect("list");
        listing["drafts"]
            .as_array()
            .and_then(|d| d.iter().find(|x| x["id"] == "angebot-antwort"))
            .and_then(|d| d["path"].as_str())
            .expect("the angebot draft")
            .to_string()
    }

    #[test]
    fn a_held_send_counts_down_then_sends_files_and_settles() {
        let (f, rx) = sending();
        approve(&f, &rx, "angebot-antwort");
        let path = angebot_path(&f);
        let answer = f
            .call(
                "send.draft",
                json!({"account": "work", "id": "angebot-antwort", "hold": true}),
            )
            .expect("started");
        assert_eq!(answer["held"], true);
        let op = answer["operation_id"].clone();
        let events = until_finished(&rx, &op);
        let k = kinds(&events);
        assert_eq!(k[0], KIND_SEND_HOLD_STARTED);
        assert_eq!(events[0].payload["draft_id"], "angebot-antwort");
        assert_eq!(events[0].payload["hold_secs"], SIMULATED_HOLD_SECS);
        assert_eq!(events[0].payload["origin"], "gui");
        let fired = k
            .iter()
            .position(|x| x == KIND_SEND_HOLD_FIRED)
            .expect("fired");
        assert!(
            k[1..fired].iter().all(|x| x == KIND_SEND_HOLD_TICK),
            "{k:?}"
        );
        assert_eq!(
            k[fired + 1..],
            [
                "state.remove draft:work/angebot-antwort",
                "state.invalidate outbox:work",
                "state.invalidate mailbox:work/sent",
                "operation.finished",
            ],
            "{k:?}"
        );
        let finished = events.last().expect("finished");
        assert_eq!(finished.payload["state"], "succeeded");
        let outcome: SendOutcome =
            serde_json::from_value(finished.payload["result"].clone()).expect("a SendOutcome");
        assert_eq!(
            outcome.selector.as_deref(),
            Some("mp://work/drafts/angebot-antwort")
        );
        assert_eq!(outcome.sent_copy, SentCopy::Filed);
        assert_eq!(outcome.recipients.len(), 1);
        assert!(outcome.recipients.iter().all(|r| r.delivered));
        assert!(!Path::new(&path).exists(), "the draft file is retired");
        let sent = f
            .call(
                "message.list",
                json!({"account": "work", "mailbox": "sent"}),
            )
            .expect("sent");
        assert_eq!(
            sent["messages"][0]["message_id"],
            outcome.message_id.as_str()
        );
        let listing = f
            .call("send.outbox_list", json!({"account": "work"}))
            .expect("outbox");
        assert_eq!(listing["ever_used"], true);
        assert_eq!(listing["rows"], json!([]), "a done row is not listed");
        let status = f
            .call("operation.status", json!({"operation_id": op}))
            .expect("status");
        assert_eq!(status["state"], "succeeded");
    }

    #[test]
    fn a_cancelled_send_settles_cancelled_and_leaves_the_draft() {
        let (f, rx) = fixture();
        f.set_hold_second(Duration::from_millis(200));
        approve(&f, &rx, "angebot-antwort");
        let answer = f
            .call(
                "send.draft",
                json!({"account": "work", "id": "angebot-antwort", "hold": true}),
            )
            .expect("started");
        let op = answer["operation_id"].clone();
        assert_eq!(next_event(&rx).kind, KIND_SEND_HOLD_STARTED);
        f.call("send.cancel_hold", json!({"operation_id": op}))
            .expect("cancelled");
        let k = kinds(&until_finished(&rx, &op));
        let k: Vec<&String> = k.iter().filter(|x| *x != KIND_SEND_HOLD_TICK).collect();
        assert_eq!(k, [KIND_SEND_HOLD_CANCELLED, KIND_OPERATION_FINISHED]);
        let status = f
            .call("operation.status", json!({"operation_id": op}))
            .expect("status");
        assert_eq!(status["state"], "cancelled");
        assert!(Path::new(&angebot_path(&f)).exists());
        // Nothing fires later.
        std::thread::sleep(Duration::from_millis(400));
        assert!(rx
            .try_iter()
            .all(|i| !matches!(i, Incoming::Event(e) if e.kind == "state.remove")));
    }

    #[test]
    fn with_no_window_a_send_answers_unheld_and_arms_nothing() {
        let (f, rx) = sending();
        f.simulate("send_hold:0").expect("no window");
        approve(&f, &rx, "angebot-antwort");
        let answer = f
            .call(
                "send.draft",
                json!({"account": "work", "id": "angebot-antwort", "hold": true}),
            )
            .expect("started");
        assert!(answer.get("held").is_none(), "{answer}");
        let k = kinds(&until_finished(&rx, &answer["operation_id"]));
        assert!(k.iter().all(|x| !x.starts_with("send.hold_")), "{k:?}");
        assert_eq!(k.last().map(String::as_str), Some(KIND_OPERATION_FINISHED));
        assert!(f.simulate("send_hold:soon").is_err());
        assert!(f
            .call(
                "send.draft",
                json!({"account": "work", "id": "x", "hold": 20})
            )
            .is_err_and(|e| e.to_string().contains("-32602")));
    }

    #[test]
    fn send_fail_fails_the_operation_and_parks_a_failed_row() {
        let (f, rx) = sending();
        f.simulate("send_fail").expect("armed");
        approve(&f, &rx, "angebot-antwort");
        let answer = f
            .call(
                "send.draft",
                json!({"account": "work", "id": "angebot-antwort"}),
            )
            .expect("started");
        let events = until_finished(&rx, &answer["operation_id"]);
        assert_eq!(
            kinds(&events),
            ["state.invalidate outbox:work", "operation.finished"]
        );
        let finished = events.last().expect("finished");
        assert_eq!(finished.payload["state"], "failed");
        assert_eq!(finished.payload["error"]["message"], SEND_FAIL_REASON);
        assert!(Path::new(&angebot_path(&f)).exists(), "the draft stays");
        let listing: OutboxListing = serde_json::from_value(
            f.call("send.outbox_list", json!({"account": "work"}))
                .expect("outbox"),
        )
        .expect("a listing");
        assert_eq!(listing.rows.len(), 1);
        assert_eq!(listing.rows[0].state, "failed");
        assert_eq!(
            listing.rows[0].last_error.as_deref(),
            Some(SEND_FAIL_REASON)
        );
        assert_eq!(listing.counts.failed, 1);
        let b = f.call("state.bootstrap", json!({})).expect("b");
        assert_eq!(
            b["snapshot"]["outbox"]["work"],
            json!({"queued": 0, "failed": 1})
        );
    }

    #[test]
    fn send_partial_refuses_one_recipient_and_keeps_a_partial_row() {
        let (f, rx) = sending();
        f.simulate("send_partial").expect("armed");
        approve(&f, &rx, "angebot-antwort");
        let answer = f
            .call(
                "send.draft",
                json!({"account": "work", "id": "angebot-antwort"}),
            )
            .expect("started");
        let events = until_finished(&rx, &answer["operation_id"]);
        let outcome: SendOutcome =
            serde_json::from_value(events.last().expect("f").payload["result"].clone())
                .expect("outcome");
        let refused: Vec<&RecipientOutcome> =
            outcome.recipients.iter().filter(|r| !r.delivered).collect();
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].address, SEND_REFUSED_EXTRA);
        assert_eq!(refused[0].error.as_deref(), Some(SEND_REFUSED_REASON));
        assert!(outcome.recipients.iter().any(|r| r.delivered));
        assert!(outcome.status_line.starts_with("partly delivered"));
        let listing: OutboxListing = serde_json::from_value(
            f.call("send.outbox_list", json!({"account": "work"}))
                .expect("outbox"),
        )
        .expect("a listing");
        assert_eq!(listing.rows.len(), 1);
        assert!(listing.rows[0].partial);
        assert_eq!(listing.rows[0].state, "done");
        assert_eq!(listing.counts.partial, 1);
        // The next send has no simulation left.
        assert!(f.state().send_next.is_none());
    }

    #[test]
    fn send_pending_append_owes_the_sent_copy() {
        let (f, rx) = sending();
        f.simulate("send_pending_append").expect("armed");
        approve(&f, &rx, "angebot-antwort");
        let answer = f
            .call(
                "send.draft",
                json!({"account": "work", "id": "angebot-antwort"}),
            )
            .expect("started");
        let events = until_finished(&rx, &answer["operation_id"]);
        let k = kinds(&events);
        assert!(
            !k.contains(&"state.invalidate mailbox:work/sent".to_string()),
            "{k:?}"
        );
        let outcome: SendOutcome =
            serde_json::from_value(events.last().expect("f").payload["result"].clone())
                .expect("outcome");
        assert_eq!(outcome.sent_copy, SentCopy::Pending);
        let listing: OutboxListing = serde_json::from_value(
            f.call("send.outbox_list", json!({"account": "work"}))
                .expect("outbox"),
        )
        .expect("a listing");
        assert_eq!(listing.rows[0].state, "sent_pending_append");
        assert_eq!(listing.counts.open, 1);
    }

    #[test]
    fn an_unapproved_draft_fails_at_send_time_as_the_daemon_does() {
        let (f, rx) = sending();
        let answer = f
            .call(
                "send.draft",
                json!({"account": "work", "id": "angebot-antwort"}),
            )
            .expect("started");
        let events = until_finished(&rx, &answer["operation_id"]);
        let finished = events.last().expect("f");
        assert_eq!(finished.payload["state"], "failed");
        assert_eq!(
            finished.payload["error"]["message"],
            "Email not approved for sending"
        );
        assert!(f
            .call("send.draft", json!({"account": "work", "id": "missing"}))
            .is_err_and(|e| e.to_string().contains("-32602")));
    }

    #[test]
    fn send_approved_sends_every_approved_draft_behind_one_hold() {
        let (f, rx) = sending();
        // Nothing approved: no window, and a batch of none.
        let none = f
            .call("send.approved", json!({"account": "work", "hold": true}))
            .expect("started");
        assert!(none.get("held").is_none());
        let finished = until_finished(&rx, &none["operation_id"]);
        let outcome: ApprovedOutcome =
            serde_json::from_value(finished.last().expect("f").payload["result"].clone())
                .expect("outcome");
        assert_eq!((outcome.sent, outcome.failed), (0, 0));

        // A rewrite moves a draft to the top of the listing: the newest
        // approved is the first the batch sends.
        approve(&f, &rx, "offsite-note");
        approve(&f, &rx, "angebot-antwort");
        let answer = f
            .call("send.approved", json!({"account": "work", "hold": true}))
            .expect("started");
        assert_eq!(answer["held"], true);
        let events = until_finished(&rx, &answer["operation_id"]);
        assert_eq!(events[0].kind, KIND_SEND_HOLD_STARTED);
        assert_eq!(events[0].payload["draft_id"], "angebot-antwort");
        let progress = events
            .iter()
            .filter(|e| e.kind == KIND_OPERATION_PROGRESS)
            .count();
        assert_eq!(progress, 2);
        let outcome: ApprovedOutcome =
            serde_json::from_value(events.last().expect("f").payload["result"].clone())
                .expect("outcome");
        // `offsite-note` has no recipient, so it fails validation and stays.
        assert_eq!((outcome.sent, outcome.failed), (1, 1));
        assert_eq!(outcome.results.len(), 2);
        assert!(outcome.results[1].recipients.is_empty());
    }

    // -- The outbox ---------------------------------------------------------

    /// Send `angebot-antwort` of `work` under `simulation`, and answer the
    /// outbox row it left.
    fn parked_row(
        f: &Arc<Fixture>,
        rx: &std::sync::mpsc::Receiver<Incoming>,
        simulation: &str,
    ) -> OutboxRow {
        f.simulate(simulation).expect("armed");
        approve(f, rx, "angebot-antwort");
        let answer = f
            .call(
                "send.draft",
                json!({"account": "work", "id": "angebot-antwort"}),
            )
            .expect("started");
        until_finished(rx, &answer["operation_id"]);
        outbox_of(f, "work").rows.pop().expect("a parked row")
    }

    fn outbox_of(f: &Arc<Fixture>, account: &str) -> OutboxListing {
        serde_json::from_value(
            f.call("send.outbox_list", json!({"account": account}))
                .expect("outbox"),
        )
        .expect("a listing")
    }

    fn retry(
        f: &Arc<Fixture>,
        rx: &std::sync::mpsc::Receiver<Incoming>,
        row_id: i64,
    ) -> (Vec<String>, OutboxRetryOutcome) {
        let answer = f
            .call(
                "send.outbox_retry",
                json!({"account": "work", "row_id": row_id}),
            )
            .expect("started");
        let events = until_finished(rx, &answer["operation_id"]);
        let finished = events.last().expect("finished");
        assert_eq!(finished.payload["state"], "succeeded");
        let outcome = serde_json::from_value(finished.payload["result"].clone())
            .expect("an OutboxRetryOutcome");
        (kinds(&events), outcome)
    }

    #[test]
    fn a_retried_failed_row_is_rearmed_delivered_and_gone() {
        let (f, rx) = sending();
        let row = parked_row(&f, &rx, "send_fail");
        assert_eq!(row.state, "failed");
        let (k, outcome) = retry(&f, &rx, row.id);
        assert_eq!(
            k,
            [
                "state.invalidate outbox:work",
                "state.invalidate outbox:work",
                "operation.finished"
            ]
        );
        assert_eq!(
            outcome,
            OutboxRetryOutcome {
                row_id: row.id,
                state: None,
                completed: 1,
                deduped: 0,
                partial: false
            }
        );
        let listing = outbox_of(&f, "work");
        assert!(listing.rows.is_empty());
        assert_eq!(listing.counts, OutboxCounts::default());
        let b = f.call("state.bootstrap", json!({})).expect("b");
        assert_eq!(
            b["snapshot"]["outbox"]["work"],
            json!({"queued": 0, "failed": 0})
        );
    }

    #[test]
    fn a_retry_under_send_fail_leaves_the_row_failed() {
        let (f, rx) = sending();
        let row = parked_row(&f, &rx, "send_fail");
        f.simulate("send_fail").expect("armed again");
        let (_, outcome) = retry(&f, &rx, row.id);
        assert_eq!(outcome.state.as_deref(), Some("failed"));
        assert_eq!(outcome.completed, 0);
        let listing = outbox_of(&f, "work");
        assert_eq!(listing.rows.len(), 1);
        assert_eq!(listing.rows[0].state, "failed");
        assert_eq!(
            listing.rows[0].last_error.as_deref(),
            Some(SEND_FAIL_REASON)
        );
        assert_eq!(listing.counts.failed, 1);
    }

    #[test]
    fn a_retried_pending_append_row_files_its_copy() {
        let (f, rx) = sending();
        let row = parked_row(&f, &rx, "send_pending_append");
        assert_eq!(row.state, "sent_pending_append");
        let (_, outcome) = retry(&f, &rx, row.id);
        assert_eq!((outcome.state, outcome.completed), (None, 1));
        assert!(outbox_of(&f, "work").rows.is_empty());
    }

    #[test]
    fn a_retry_refuses_what_the_daemon_refuses() {
        let (f, rx) = sending();
        // `home`'s seeded row is queued: nothing for a retry to do.
        let queued = outbox_of(&f, "home").rows[0].id;
        let refused = f
            .call(
                "send.outbox_retry",
                json!({"account": "home", "row_id": queued}),
            )
            .expect_err("refused");
        assert!(
            refused
                .to_string()
                .contains("is pending_send, and only a failed row"),
            "{refused}"
        );
        assert!(refused.to_string().contains("-32602"));
        let partial = parked_row(&f, &rx, "send_partial");
        assert!(partial.partial);
        assert!(f
            .call(
                "send.outbox_retry",
                json!({"account": "work", "row_id": partial.id}),
            )
            .is_err_and(|e| e.to_string().contains("is done")));
        assert!(f
            .call(
                "send.outbox_retry",
                json!({"account": "work", "row_id": 999}),
            )
            .is_err_and(|e| e.to_string().contains("no outbox row 999")));
        assert!(f
            .call("send.outbox_retry", json!({"account": "work"}))
            .is_err_and(|e| e.to_string().contains("-32602")));
        // Nothing moved: no invalidate was published for a refusal.
        assert!(rx.try_iter().all(|i| !matches!(i, Incoming::Event(_))));
    }

    #[test]
    fn a_discard_drops_the_row_and_publishes_the_outbox() {
        let (f, rx) = fixture();
        let row = outbox_of(&f, "home").rows[0].clone();
        let answer = f
            .call(
                "send.outbox_discard",
                json!({"account": "home", "row_id": row.id}),
            )
            .expect("discarded");
        let event = next_event(&rx);
        assert_eq!(
            kinds(std::slice::from_ref(&event)),
            ["state.invalidate outbox:home"]
        );
        assert_eq!(
            answer,
            json!({
                "discarded": true, "row_id": row.id, "message_id": row.message_id,
                "revision": event.revision
            })
        );
        let listing = outbox_of(&f, "home");
        assert!(listing.ever_used, "a discard does not forget the outbox");
        assert!(listing.rows.is_empty());
        let b = f.call("state.bootstrap", json!({})).expect("b");
        assert_eq!(
            b["snapshot"]["outbox"]["home"],
            json!({"queued": 0, "failed": 0})
        );
        assert!(f
            .call(
                "send.outbox_discard",
                json!({"account": "home", "row_id": row.id}),
            )
            .is_err_and(|e| e.to_string().contains("-32602")));
    }

    #[test]
    fn the_outbox_is_seeded_from_the_bootstrap_and_a_restart_drops_held_sends() {
        let (f, rx) = fixture();
        let home: OutboxListing = serde_json::from_value(
            f.call("send.outbox_list", json!({"account": "home"}))
                .expect("outbox"),
        )
        .expect("a listing");
        assert_eq!(home.rows.len(), 1);
        assert_eq!(home.rows[0].state, "pending_send");
        assert!(home.rows[0].never_submitted);
        assert_eq!(home.counts.open, 1);
        let work = f
            .call("send.outbox_list", json!({"account": "work"}))
            .expect("outbox");
        assert_eq!(work["ever_used"], false);
        assert!(f
            .call("send.outbox_list", json!({"account": "nobody"}))
            .is_err());

        approve(&f, &rx, "angebot-antwort");
        let answer = f
            .call(
                "send.draft",
                json!({"account": "work", "id": "angebot-antwort", "hold": true}),
            )
            .expect("started");
        f.simulate("restart").expect("restart");
        assert!(f.state().held_sends.is_empty());
        assert!(f
            .call(
                "operation.status",
                json!({"operation_id": answer["operation_id"]})
            )
            .is_err());
    }
}
