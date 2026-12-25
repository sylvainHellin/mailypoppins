//! The `calendar.*` and `event.*` families: the iMIP agenda's rebuild, the
//! attendee's reply (P4-U14), and the server calendar (PERSO-200).
//!
//! ```text
//! calendar.list           {account?}
//!                             -> {calendars:[CalendarInfo]}
//! calendar.view           {start, end, accounts?, calendars?, include_hidden?, zone?}
//!                             -> {range, zone, window, events:[CalendarEvent]}
//! calendar.set_visibility {account, calendar, visible}
//!                             -> {account, calendar, visible}
//! calendar.rebuild        {account}
//!                             -> {operation_id}
//!                             settles {account, resolved, invites_seen,
//!                                      replies_seen, cancelled,
//!                                      server?: {calendars, upserts, removed,
//!                                                baselines, failed} | {error}}
//! calendar.rsvp           {account, selector|row_id, mailbox?, response}
//!                             -> {operation_id}
//!                             settles {account, selector, response, subject,
//!                                      organizer, message_id, delivered}
//! event.create            {account, calendar?, transaction_id?, event: EventInputParams}
//!                             -> {operation_id, transaction_id}
//!                             settles EventWriteResult
//! event.get               {account, event}
//!                             -> {account, event: CalendarEvent, series?}
//! event.respond           {account, event, response, comment?, send_response?,
//!                          proposed_time?: EventProposedTime}
//!                             -> {operation_id}
//!                             settles EventRespondResult
//! event.update            {account, event, scope?, fields: EventPatchParams}
//!                             -> {operation_id}
//!                             settles EventUpdateResult {account, event, scope?, refused?,
//!                             queued?, parked?}
//! event.cancel            {account, event, scope?, comment?, occurrence?}
//!                             -> {operation_id}
//!                             settles EventCancelResult {account, event, notified, scope?,
//!                             refused?, queued?, parked?, nobody_invited?}
//! event.delete            {account, event, scope?}
//!                             -> {operation_id}
//!                             settles EventDeleteResult {account, event, scope?}
//! ```
//!
//! `calendar.rebuild`, `calendar.rsvp` and every `event.*` but `event.get`
//! are operations. A
//! rebuild folds every stored `METHOD:REPLY` onto every stored invitation, and
//! drops and resyncs the server cache of an account with a backend; an answer
//! *sends*, over SMTP through the durable outbox or to the server's calendar
//! API, which is an unbounded network round trip. All three are
//! [`super::super::dispatch::CancelScope::Durable`]: an RSVP abandoned half
//! way is exactly the ambiguous submission
//! [`crate::outbox::sweep_pending_sends`] exists to park for a human.
//!
//! An answer observes its cancel token at its commit point, after the reply
//! is built and immediately before the submission, through [`commit_point`]: a
//! reply cancelled before then is dropped unsent. A cancel that lands once the
//! submission has started cannot recall it; the operation still reads
//! `cancelled`, which is why a client words that end as having stopped waiting.
//!
//! `event.respond` answers through the account's calendar backend when the
//! event is a server event, and through the iMIP reply of `calendar.rsvp` when
//! it is an invitation mail's (`imip:<row_id>`); `calendar.rsvp` stays as the
//! iMIP path's own address, though every client answers through `event.respond`.
//! An answer through the backend is followed by an immediate calendar sync,
//! and every answer that went through announces `calendar.changed`.
//!
//! A tentative or a decline may propose a new time (`proposed_time`), read
//! against the cached event ([`crate::calendar_write::resolve_proposal`]) and
//! sent with the answer. It is refused before an operation starts, `-32602`:
//! with an accept, with `send_response: false`, on an invitation mail's event
//! (mp builds no iCalendar `COUNTER`), on an event the cache does not hold,
//! one that was cancelled, one the user organizes, one whose organizer
//! accepts no proposals, and on a backend that cannot propose. A comment
//! with `send_response: false` is refused the same way on every backend,
//! since Graph takes no comment on an answer it does not send.
//!
//! `event.create` (PERSO-255) resolves the event a client typed and its
//! calendar before an operation exists, and answers the operation id with
//! the transaction id the create carries (the client's, or one it mints),
//! so a client whose operation vanished retries with the same id and the
//! server makes one event. The operation settles at once with an event the
//! cache already holds under that transaction id when the event matches the
//! input, and patches that event with the input's fields when the retry
//! changed them; otherwise it creates the event. A written event goes into
//! the cache under the account's calendar lock before the account syncs and
//! `calendar.changed` is announced. The cache is written only once the server
//! answered.
//!
//! A create with a `recurrence` makes a series: the server answers with its
//! master, which goes into the series cache and settles the operation, and
//! the sync right after brings its occurrences. Its retry looks for the
//! series by the master's transaction id, its rule compared too.
//!
//! Its refusals, all before an operation starts and `-32602` unless named:
//! an account without a calendar backend, the sign-in without the calendar
//! scope (the re-login prompt, `-32603`), an event the client typed wrong
//! (the sentence names the field), a calendar the account does not list, or
//! one the user may not write to.
//!
//! `event.update`, `event.cancel` and `event.delete` (PERSO-255) address a
//! server event the cache holds, read before an operation exists. An update
//! is a patch of the fields the client names, read against the cached event
//! ([`crate::calendar_write::resolve_patch`]); a cancel tells every attendee,
//! with an optional comment; a delete tells nobody. The server's answer goes
//! into the cache under the account's calendar lock, the updated event
//! upserted and the cancelled or deleted one removed, before the account
//! syncs and `calendar.changed` is announced. A cancel or a delete of an
//! event the server no longer holds counts as done, and so does a retry of
//! the same cancel or delete once the cache dropped the event: the removal
//! is remembered with it ([`cache::remove_event`]), so the retry settles as
//! the first call did without reaching the server.
//!
//! An occurrence's id needs a `scope`: `occurrence` writes to that
//! occurrence's own id, `series` to its master's, read from the series
//! cache, the change read against the master. A series master's id is the
//! series. The write-through follows what the server's delta does not say
//! (`.agents/research/2026-11-04-graph-recurrence-probes.md`): an
//! occurrence cancelled or deleted leaves the cache, a series cancelled or
//! deleted leaves it with every occurrence and its series row, and a series
//! updated goes into the series cache with its calendar's sync token
//! dropped, so the sync right after is a baseline of the calendar's window,
//! which brings the occurrences the change moved, renamed, reset or ended.
//!
//! An update or a cancel of an invitation mail's event (`imip:<row_id>`)
//! the account organised goes out by iMIP instead (PERSO-204): the sent
//! copy's `invite.ics` read back, the next `SEQUENCE` over every version
//! the account holds, and the messages submitted through the durable
//! outbox ([`plan_imip_update`], [`plan_imip_cancel`]); `occurrence` names
//! the one occurrence of such a series a cancel reaches.
//!
//! Their refusals, all `-32602` before an operation starts but the re-login
//! prompt: an invitation mail's event to a delete, an account without a
//! backend, an event the cache does not hold (and mp did not just cancel or
//! delete through the same call in the same scope), an occurrence without a
//! scope, the `occurrence` scope on an event that is no occurrence or on a
//! whole series, the `series` scope on a single event, the `series` scope of
//! an occurrence whose master the series cache does not hold, a read-only
//! calendar; for an update, a `recurrence` outside the `series` scope, an empty
//! change, a change by an attendee to anything but the reminder and the
//! show-as ([`ORGANIZER_ONLY_REFUSAL`]), turning a Teams meeting's link off,
//! a Teams meeting on a calendar that offers none, and a new description on a
//! Teams meeting, whose join details the server would drop; for a cancel, an
//! event the user does not organize or one without attendees; for a delete,
//! a live meeting, which the organizer cancels and an attendee declines.
//!
//! `calendar.set_visibility` is a command: a local preference, but one
//! `calendar.list` and `calendar.view` observe, so it answers with the
//! revision its `calendar.changed` moved the daemon to, as `signature.set_default`
//! does for its own preference.
//!
//! ## The refusals, and their order
//!
//! `ANO-4` first on the iMIP path: a Graph account is refused in the sentence
//! the invitation answer has always printed, **before** anything about the selector is
//! examined, so a GUI can show the RSVP buttons disabled with their reason
//! without naming a resolvable message. Then the response word, then the
//! selector's account, then the row, then the invitation on it. Every one of
//! them is `-32602`: the caller's parameters were wrong, not the store. On the
//! server path, a sign-in without the calendar scope is refused before an
//! operation starts, with the re-login prompt and `-32603`.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use chrono::{DateTime, SecondsFormat, Utc};
use futures::future::BoxFuture;
use log::warn;
use serde_json::{json, Value};

use mp_protocol::calendar::{
    CalendarChanged, CalendarEvent, CalendarInfo, CalendarListResult, CalendarRange,
    CalendarTimeSlot, CalendarViewParams, CalendarViewResult, EventCancelParams, EventCancelResult,
    EventCreateParams, EventDeleteParams, EventDeleteResult, EventGetResult, EventProposedTime,
    EventRespondParams, EventRespondResult, EventUpdateParams, EventUpdateResult, EventWriteResult,
    IMIP_CALENDAR_ID,
};
use mp_protocol::events::KIND_CALENDAR_CHANGED;
use mp_protocol::send::RecipientOutcome;
use mp_protocol::RpcError;

use crate::calendar_backend::{
    backend_for, calendar_features, choose_backend, has_backend, preflight_scope, AccountBackend,
    BackendChoice, CalendarBackend, CalendarBackendError, OwedItip, Response, Written,
};
use crate::calendar_model::{
    window_for, Calendar, CalendarFeature, Event as CachedEvent, EventKind,
};
use crate::calendar_view::{
    imip_row_id, local_zone, parse_zone, Sourced, ViewFilter, IMIP_CALENDAR_NAME,
};
use crate::calendar_write::{
    resolve_input, resolve_patch, resolve_proposal, EventInput, EventPatch, EventScope,
    ProposedTime,
};
use crate::config::{AccountConfig, AuthMethod};
use crate::invite::Rsvp;
use crate::reconcile::reconcile_account;
use crate::store::calendar::Removal;
use crate::store::{calendar as cache, BlobStore, Store};

use super::super::config::ConfigStore;
use super::super::dispatch::{
    CancelToken, ClientCtx, Dispatcher, DomainError, Method, MethodKind, MethodSpec, Outcome,
    ResourceId,
};
use super::super::operations::{OperationHandle, OperationRegistry};
use super::super::runtime::account::off_thread;
use super::super::state::events::Event;
use super::super::state::{commit_point, CanonicalState, ConnectionId};
use super::{internal, invalid_params, only_params, server_error, string_param, INTERNAL_ERROR};

/// `ANO-4`, in the sentence `src/main.rs` has printed for an RSVP since #0036.
pub const GRAPH_RSVP_REFUSAL: &str =
    "RSVP is not supported for Graph accounts yet (#0036, blocked on #0035)";

/// The refusal of `send_response: false` on an invitation mail's event: the
/// iMIP path keeps no answer of its own, it reads the user's answer back from
/// the reply mail it sent, so an answer that sends nothing would record
/// nothing either.
pub const IMIP_SILENT_REFUSAL: &str =
    "send_response: false needs a calendar backend: an invitation mail is answered by the reply \
     mail itself, and without one nothing would record the answer";

/// The two *operations* of the iMIP family, in method-name order.
pub const CALENDAR_METHOD_SPECS: [MethodSpec; 2] = [
    MethodSpec::new("calendar.rebuild", MethodKind::Operation, 1),
    MethodSpec::new("calendar.rsvp", MethodKind::Operation, 1),
];

/// The server calendar's reads and its one preference (PERSO-200), in
/// method-name order, an array of their own for the reason
/// [`super::message::MESSAGE_QUEUE_METHOD_SPECS`] is one (P5-U6):
/// `tests/daemon_admin_slice.rs` holds
/// `const _: () = assert!(CALENDAR_METHOD_SPECS.len() == CALENDAR_METHODS.len());`
/// over a two-name list, and growing that array would edit a pinned test to say
/// something it was not written to say. The split is a Rust-side fact: the
/// wire, the capability list and the dispatcher see one family.
pub const CALENDAR_VIEW_METHOD_SPECS: [MethodSpec; 3] = [
    MethodSpec::new("calendar.list", MethodKind::Query, 1),
    MethodSpec::new("calendar.set_visibility", MethodKind::Command, 1),
    MethodSpec::new("calendar.view", MethodKind::Query, 1),
];

/// The `event.*` family (PERSO-200, PERSO-255), in method-name order.
pub const EVENT_METHOD_SPECS: [MethodSpec; 6] = [
    MethodSpec::new("event.cancel", MethodKind::Operation, 1),
    MethodSpec::new("event.create", MethodKind::Operation, 1),
    MethodSpec::new("event.delete", MethodKind::Operation, 1),
    MethodSpec::new("event.get", MethodKind::Query, 1),
    MethodSpec::new("event.respond", MethodKind::Operation, 1),
    MethodSpec::new("event.update", MethodKind::Operation, 1),
];

/// Register both families on `dispatcher`.
pub fn register(
    dispatcher: &mut Dispatcher,
    config: Arc<ConfigStore>,
    operations: Arc<OperationRegistry>,
    canonical: Arc<CanonicalState>,
) {
    let operation_specs = CALENDAR_METHOD_SPECS
        .into_iter()
        .chain(EVENT_METHOD_SPECS)
        .filter(|spec| spec.kind == MethodKind::Operation);
    for spec in operation_specs {
        dispatcher.register(Arc::new(CalendarMethod {
            spec,
            config: Arc::clone(&config),
            operations: Arc::clone(&operations),
        }));
    }
    let read_specs = CALENDAR_VIEW_METHOD_SPECS
        .into_iter()
        .chain(EVENT_METHOD_SPECS)
        .filter(|spec| spec.kind != MethodKind::Operation);
    for spec in read_specs {
        dispatcher.register(Arc::new(CalendarQueryMethod {
            spec,
            config: Arc::clone(&config),
            canonical: Arc::clone(&canonical),
        }));
    }
}

/// The `calendar.changed` an account's calendar change publishes.
pub fn calendar_changed(account: &str) -> Event {
    Event::Lifecycle {
        kind: KIND_CALENDAR_CHANGED,
        payload: serde_json::to_value(CalendarChanged {
            account: account.to_string(),
        })
        .unwrap_or_else(|_| json!({"account": account})),
    }
}

/// The reads (`calendar.list`, `calendar.view`, `event.get`) and the
/// visibility command, selected by their own [`MethodSpec`].
///
/// The reads are one indexed query per account plus one blob read per
/// invitation row, paid on the blocking pool. What they are *not* is a rebuild: none writes, because
/// attendee statuses are derived where they are displayed and the server
/// cache is written by the syncs alone.
pub struct CalendarQueryMethod {
    spec: MethodSpec,
    config: Arc<ConfigStore>,
    canonical: Arc<CanonicalState>,
}

impl Method for CalendarQueryMethod {
    fn spec(&self) -> MethodSpec {
        self.spec
    }

    fn call<'a>(
        &'a self,
        _ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(async move {
            let accounts = self.config.accounts();
            if self.spec.name == "calendar.set_visibility" {
                return set_visibility(&params, &accounts, &self.canonical)
                    .map_err(DomainError::from);
            }
            read(self.spec.name, params, accounts)
                .await
                .map(Outcome::query)
                .map_err(DomainError::from)
        })
    }
}

/// `calendar.list`, `calendar.view` or `event.get`, named by `method`, on
/// the blocking pool: each borrows its accounts' read pools, which may wait.
async fn read(
    method: &'static str,
    params: Value,
    accounts: Arc<Vec<AccountConfig>>,
) -> Result<Value, RpcError> {
    super::read_off_thread(method, move || match method {
        "calendar.list" => list(&params, &accounts),
        "calendar.view" => view(&params, &accounts),
        _ => event_get(&params, &accounts),
    })
    .await
}

/// The `result` of `calendar.list`: the server calendars of every account
/// with a backend, in the server's order, and the virtual invitation calendar
/// of every account holding an invitation mail, accounts in configuration
/// order. Without `account`, the accounts with no store yet are left out.
pub fn list(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    only_params("calendar.list", params, &["account"])?;
    let selected: Vec<&AccountConfig> = match params.get("account") {
        None | Some(Value::Null) => ready_accounts(accounts),
        Some(_) => vec![super::account::ready_account(
            accounts,
            &string_param(params, "account")?,
        )?],
    };
    let mut calendars = Vec::new();
    for account in selected {
        let name = account.name.as_str();
        let store = super::read_store(name)?;
        if has_backend(account) {
            let backend = account.calendar_backend().as_str();
            let listed = cache::list_calendars(&store, name).map_err(|e| server_error(name, &e))?;
            calendars.extend(listed.into_iter().map(|calendar| {
                let features = calendar_features(account, &calendar)
                    .into_iter()
                    .map(|feature| feature.as_str().to_string())
                    .collect();
                CalendarInfo {
                    account: calendar.account,
                    id: calendar.id,
                    name: calendar.name,
                    color: calendar.color,
                    is_default: calendar.is_default,
                    can_edit: calendar.can_edit,
                    visible: calendar.visible,
                    backend: backend.to_string(),
                    features,
                }
            }));
        }
        if crate::calendar_view::has_invitations(&store, name) {
            calendars.push(CalendarInfo {
                account: name.to_string(),
                id: IMIP_CALENDAR_ID.to_string(),
                name: IMIP_CALENDAR_NAME.to_string(),
                color: None,
                is_default: false,
                can_edit: false,
                visible: cache::calendar_visible(&store, name, IMIP_CALENDAR_ID)
                    .map_err(|e| server_error(name, &e))?,
                backend: crate::config::CalendarBackendKind::None
                    .as_str()
                    .to_string(),
                features: Vec::new(),
            });
        }
    }
    to_value(&CalendarListResult { calendars })
}

/// The `result` of `calendar.view`, merged by [`crate::calendar_view::view`].
pub fn view(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    only_params(
        "calendar.view",
        params,
        &[
            "accounts",
            "calendars",
            "end",
            "include_hidden",
            "start",
            "zone",
        ],
    )?;
    let request: CalendarViewParams = serde_json::from_value(params.clone())
        .map_err(|e| invalid_params(format!("calendar.view: {e}")))?;
    let start = instant_param("start", &request.start)?;
    let end = instant_param("end", &request.end)?;
    let range = crate::calendar_view::range(start, end).map_err(invalid_params)?;
    let zone = match request.zone.as_deref() {
        Some(name) => parse_zone(name)
            .ok_or_else(|| invalid_params(format!("zone {name:?} is not an IANA time zone")))?,
        None => local_zone(),
    };
    let selected: Vec<&AccountConfig> = match &request.accounts {
        Some(names) => names
            .iter()
            .map(|name| super::account::ready_account(accounts, name))
            .collect::<Result<_, _>>()?,
        None => ready_accounts(accounts),
    };
    let filter = ViewFilter {
        calendars: request.calendars.clone(),
        include_hidden: request.include_hidden.unwrap_or(false),
    };
    let events = crate::calendar_view::view(&selected, range, zone, &filter)
        .map_err(|e| internal(format!("{e:#}")))?;
    let window = window_for(Utc::now());
    to_value(&CalendarViewResult {
        range: CalendarRange {
            start: rfc3339(range.start),
            end: rfc3339(range.end),
        },
        zone: zone.name().to_string(),
        window: CalendarRange {
            start: rfc3339(window.start),
            end: rfc3339(window.end),
        },
        events: wire(&events)?,
    })
}

/// The `result` of `event.get`: a cached server event, or an invitation
/// mail's (`imip:<row_id>`), whose floating times are read in the daemon's
/// zone, with the series of an occurrence.
pub fn event_get(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    only_params("event.get", params, &["account", "event"])?;
    let name = string_param(params, "account")?;
    let id = string_param(params, "event")?;
    let account = super::account::ready_account(accounts, &name)?;
    let found = crate::calendar_view::get(account, &id, local_zone())
        .map_err(|e| server_error(&name, &e))?
        .ok_or_else(|| invalid_params(format!("{name} has no event {id}")))?;
    let series =
        crate::calendar_view::series(account, &found.event).map_err(|e| server_error(&name, &e))?;
    let event = found.to_wire().map_err(|e| internal(format!("{e:#}")))?;
    to_value(&EventGetResult {
        account: name,
        event,
        series,
    })
}

/// `calendar.set_visibility`: show or hide one calendar of an account, a
/// server calendar it lists or its invitation calendar, and announce it.
fn set_visibility(
    params: &Value,
    accounts: &[AccountConfig],
    canonical: &CanonicalState,
) -> Result<Outcome, RpcError> {
    only_params(
        "calendar.set_visibility",
        params,
        &["account", "calendar", "visible"],
    )?;
    let name = string_param(params, "account")?;
    let calendar = string_param(params, "calendar")?;
    let visible = params
        .get("visible")
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid_params("visible is a required boolean parameter"))?;
    super::account::ready_account(accounts, &name)?;
    let store = open_store(&name)?;
    let known = calendar == IMIP_CALENDAR_ID
        || cache::list_calendars(&store, &name)
            .map_err(|e| server_error(&name, &e))?
            .iter()
            .any(|listed| listed.id == calendar);
    if !known {
        return Err(invalid_params(format!(
            "{name} has no calendar {calendar}; calendar.list names them"
        )));
    }
    cache::set_calendar_visible(&store, &name, &calendar, visible)
        .map_err(|e| server_error(&name, &e))?;
    let revision = canonical.publish(calendar_changed(&name));
    Ok(Outcome::command(
        json!({"account": name, "calendar": calendar, "visible": visible}),
        revision.get(),
        vec![ResourceId::new(format!("calendar:{name}/{calendar}"))],
    ))
}

/// One of the operations, selected by its own [`MethodSpec`].
pub struct CalendarMethod {
    spec: MethodSpec,
    config: Arc<ConfigStore>,
    operations: Arc<OperationRegistry>,
}

/// The work one operation of this family performs, decided before an operation
/// id exists so a refusal never arrives after one.
enum Work {
    /// The fold of the account's invitation mails, and the resync of its
    /// server cache when it has a backend. Boxed, as the two below, for the
    /// account configuration it carries.
    Rebuild {
        account: String,
        server: Option<Box<AccountConfig>>,
    },
    /// An iMIP reply.
    Rsvp(Box<RsvpWork>),
    /// An answer through the calendar backend.
    Respond(Box<RespondWork>),
    /// A new event through the calendar backend.
    Create(Box<CreateWork>),
    /// A change to, a cancellation or a deletion of a cached server event.
    Change(Box<ChangeWork>),
    /// An organizer's update or cancellation of an invitation mail it sent,
    /// by iMIP (PERSO-204).
    Imip(Box<ImipChangeWork>),
    /// A retried cancel or delete of an event the same call already took
    /// off the server and out of the cache, which settles as that call did.
    Removed {
        account: String,
        event: String,
        removal: Removal,
    },
}

/// What one change does to its event.
enum Change {
    /// Boxed: a patch is ten times the size of the other changes.
    Update(Box<EventPatch>),
    Cancel {
        comment: Option<String>,
    },
    Delete,
}

/// Everything one update, cancel or delete needs, resolved before the
/// operation id exists: the event the change writes to as the cache holds
/// it (the series master in the `series` scope), the scope, and the id the
/// client named, which the result names back.
struct ChangeWork {
    account: AccountConfig,
    event: CachedEvent,
    change: Change,
    scope: Option<EventScope>,
    named: String,
    /// What the iTIP mail a server that does not schedule leaves to mp is
    /// built with ([`mail_owed`]).
    email: crate::config::EmailSettings,
}

/// Everything an organizer's change of an invitation mail needs, resolved
/// before the operation id exists: the messages it sends, built down to
/// their `VCALENDAR`s, and what it settles with.
struct ImipChangeWork {
    account: AccountConfig,
    /// `event.update` or `event.cancel`, the commit point's name.
    method: &'static str,
    /// The `imip:<row_id>` the client named, which a cancellation's result
    /// names back.
    named: String,
    row_id: i64,
    /// The invitation's `UID` and summary, and the `SEQUENCE` the messages
    /// were built at, which [`imip_change`] checks again under the
    /// account's lock before the first of them is enqueued.
    planned: Planned,
    /// The scope a cancellation was made in: `series` for a whole series,
    /// `occurrence` for one occurrence.
    scope: Option<String>,
    messages: Vec<crate::invite::ItipMessage>,
    /// The new version an update sends, read back from the agenda once it
    /// went out; `None` for a cancellation.
    update: Option<SentVersion>,
    /// A cancellation of an invitation that names nobody but its organizer
    /// ([`crate::invite::nobody_invited`]): its one message is filed in
    /// Sent and submitted to nobody (PERSO-389).
    nobody_invited: bool,
    email: crate::config::EmailSettings,
    secrets: crate::secrets::SecretsBackendKind,
}

/// What an organizer's change was planned on: the invitation's `UID` and
/// summary, and the `SEQUENCE` its messages take
/// ([`crate::invite::OrganizedRow::next_sequence`]).
struct Planned {
    uid: String,
    summary: String,
    next_sequence: u32,
}

impl Planned {
    fn of(row: &crate::invite::OrganizedRow, summary: &str) -> Self {
        Planned {
            uid: row.invite.uid.clone(),
            summary: summary.to_string(),
            next_sequence: row.next_sequence,
        }
    }
}

/// An update's new version: its `UID`, its `VCALENDAR` and its summary.
struct SentVersion {
    uid: String,
    ics: String,
    summary: String,
}

/// Everything one create needs, resolved before the operation id exists.
struct CreateWork {
    account: AccountConfig,
    calendar: Calendar,
    input: EventInput,
    transaction_id: String,
    /// The other configured accounts, one of which may hold the event a
    /// first try with this transaction id made.
    others: Vec<String>,
    email: crate::config::EmailSettings,
}

/// What a settled iMIP reply reports: `calendar.rsvp`'s own shape, or
/// `event.respond`'s.
enum ReplyShape {
    Rsvp,
    Event { event: String },
}

/// Everything one iMIP reply needs, read before the operation id exists.
struct RsvpWork {
    account: AccountConfig,
    selector: String,
    rsvp: Rsvp,
    response: String,
    comment: Option<String>,
    ics: Vec<u8>,
    /// The invitation mail's `Message-ID`, which the reply threads under.
    request_message_id: String,
    secrets: crate::secrets::SecretsBackendKind,
    shape: ReplyShape,
}

/// Everything one answer through the backend needs.
struct RespondWork {
    account: AccountConfig,
    event: String,
    response: Response,
    word: String,
    comment: Option<String>,
    send_response: bool,
    proposed: Option<ProposedTime>,
    email: crate::config::EmailSettings,
}

impl Method for CalendarMethod {
    fn spec(&self) -> MethodSpec {
        self.spec
    }

    fn call<'a>(
        &'a self,
        ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(async move {
            let snapshot = self.config.snapshot();
            let name = self.spec.name;
            // The plan of an invitation's update or cancel reads the
            // organizer's copy from the read pool ([`organised`]).
            let work = super::read_off_thread(name, move || plan(name, &params, &snapshot)).await?;
            let transaction_id = match &work {
                Work::Create(create) => Some(create.transaction_id.clone()),
                _ => None,
            };
            let (id, handle) = self.operations.start(
                ConnectionId(ctx.connection_id),
                self.spec.cancel_scope,
                self.spec.name,
            );
            tokio::spawn(run(work, handle));
            let mut started = json!({"operation_id": id.as_str()});
            if let Some(transaction_id) = transaction_id {
                started["transaction_id"] = transaction_id.into();
            }
            Ok(Outcome::query(started))
        })
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Validate one call and read everything the operation needs off disk.
fn plan(
    method: &str,
    params: &Value,
    snapshot: &super::super::config::Snapshot,
) -> Result<Work, RpcError> {
    match method {
        "calendar.rebuild" => {
            only_params(method, params, &["account"])?;
            let name = string_param(params, "account")?;
            let account = super::account::ready_account(&snapshot.accounts, &name)?;
            let server = has_backend(account).then(|| Box::new(account.clone()));
            // A resync the user starts asks the server even about an EWS
            // login it refused and still holds (PERSO-296).
            crate::login_gate::forget_calendar(account);
            Ok(Work::Rebuild {
                account: name,
                server,
            })
        }
        "event.respond" => plan_respond(params, snapshot),
        "event.create" => plan_create(params, snapshot),
        "event.update" => plan_update(params, snapshot),
        "event.cancel" => plan_cancel(params, snapshot),
        "event.delete" => plan_delete(params, snapshot),
        _ => plan_rsvp(method, params, snapshot),
    }
}

/// The account and store of the server event an update, a cancel or a
/// delete addresses, each refused before an operation starts: an invitation
/// mail's event (which only a delete still reaches here), an account
/// without a backend, and a sign-in without the calendar scope.
fn change_store(
    method: &str,
    name: &str,
    id: &str,
    snapshot: &super::super::config::Snapshot,
) -> Result<(AccountConfig, Store), RpcError> {
    let account = super::account::configured_account(&snapshot.accounts, name)?.clone();
    if imip_row_id(id).is_some() {
        return Err(invalid_params(format!(
            "{id} is an invitation mail's event, which {method} does not reach: its organizer \
             cancels it (event.cancel) and an attendee answers it (event.respond)"
        )));
    }
    match choose_backend(&account) {
        Ok(BackendChoice::None) => {
            return Err(invalid_params(format!(
                "{name} has no calendar backend, so {id} names no server event to change"
            )))
        }
        Ok(_) => {}
        Err(CalendarBackendError::Other(e)) => return Err(invalid_params(format!("{e:#}"))),
        Err(e) => return Err(backend_error(name, e)),
    }
    super::account::ready_account(&snapshot.accounts, name)?;
    preflight_scope(&account).map_err(|e| backend_error(name, e))?;
    let store = open_store(name)?;
    Ok((account, store))
}

/// The scope a change names, or the sentence naming the two. A scope
/// present but blank is refused rather than read as none, which on a series
/// reaches every occurrence.
fn scope_param(scope: Option<&str>) -> Result<Option<EventScope>, RpcError> {
    match scope.map(str::trim) {
        None => Ok(None),
        Some("") => Err(invalid_params(
            "The scope is blank: name it, occurrence or series, or leave it out",
        )),
        Some(word) => EventScope::from_word(word)
            .map(Some)
            .map_err(invalid_params),
    }
}

/// The master of the series `master_id`, as the series cache holds it.
fn cached_master(
    store: &Store,
    name: &str,
    master_id: &str,
) -> Result<Option<CachedEvent>, RpcError> {
    Ok(cache::get_series(store, name, master_id)
        .map_err(|e| server_error(name, &e))?
        .and_then(|series| series.master)
        .map(|master| *master))
}

/// The cached server event `id` of `name` a change addresses in `scope`:
/// the event the change writes to (the single event, the occurrence, or
/// the series master in the `series` scope), its calendar, and the scope the
/// change is made in, a series master's id being the series. Each refused
/// before an operation starts: an event the cache does not hold, an
/// occurrence without a scope, a scope that does not fit the event, a series
/// whose master the series cache lacks, and a read-only calendar.
fn addressed_event(
    store: &Store,
    name: &str,
    id: &str,
    scope: Option<EventScope>,
) -> Result<(CachedEvent, Calendar, Option<EventScope>), RpcError> {
    let cached = match cache::get_event(store, name, id).map_err(|e| server_error(name, &e))? {
        Some(event) => Some(event),
        None => cached_master(store, name, id)?,
    };
    let event = cached.ok_or_else(|| {
        invalid_params(format!(
            "{name} has no event {id} (cancelled or deleted already, or not synced yet)"
        ))
    })?;
    let summary = event.summary.clone();
    let (event, scope) = if event.kind == EventKind::SeriesMaster {
        if scope == Some(EventScope::Occurrence) {
            return Err(invalid_params(format!(
                "{summary} is a whole series; the occurrence scope names one of its occurrences"
            )));
        }
        (event, Some(EventScope::Series))
    } else if event.kind.is_instance() || event.series_master_id.is_some() {
        match scope {
            None => {
                return Err(invalid_params(format!(
                    "{summary} is one occurrence of a series: name the scope, occurrence or \
                     series"
                )))
            }
            Some(EventScope::Occurrence) => (event, scope),
            Some(EventScope::Series) => {
                let master = event
                    .series_master_id
                    .as_deref()
                    .map(|master_id| cached_master(store, name, master_id))
                    .transpose()?
                    .flatten()
                    .ok_or_else(|| {
                        invalid_params(format!(
                            "mp has not read the series of {summary} yet; try again after the \
                             next sync"
                        ))
                    })?;
                (master, scope)
            }
        }
    } else {
        match scope {
            None => (event, None),
            Some(EventScope::Occurrence) => {
                return Err(invalid_params(format!(
                    "{summary} is not an occurrence of a series"
                )))
            }
            Some(EventScope::Series) => {
                return Err(invalid_params(format!("{summary} is not part of a series")))
            }
        }
    };
    let calendar = cache::list_calendars(store, name)
        .map_err(|e| server_error(name, &e))?
        .into_iter()
        .find(|calendar| calendar.id == event.calendar)
        .ok_or_else(|| {
            invalid_params(format!(
                "{name} has no calendar {} for {id}; calendar.list names them",
                event.calendar
            ))
        })?;
    if !calendar.can_edit {
        return Err(invalid_params(format!(
            "The calendar {} of {name} is read-only",
            calendar.name
        )));
    }
    Ok((event, calendar, scope))
}

/// A cancel or a delete of an event the cache no longer holds because the
/// same call of mp already took it off the server: a retry of an operation
/// that vanished, which counts as done ([`Work::Removed`]): the same method
/// in the same scope, or with none named. `None` when the cache holds the
/// event or mp never made that call, which [`addressed_event`] then reads
/// or refuses, so an id the cache never held is still refused rather than
/// reported done.
fn retried_removal(
    method: &str,
    store: &Store,
    name: &str,
    id: &str,
    scope: Option<EventScope>,
) -> Result<Option<Work>, RpcError> {
    if cache::get_event(store, name, id)
        .map_err(|e| server_error(name, &e))?
        .is_some()
        || cached_master(store, name, id)?.is_some()
    {
        return Ok(None);
    }
    let removal =
        cache::removal(store, name, id, Utc::now()).map_err(|e| server_error(name, &e))?;
    Ok(removal
        .filter(|removal| removal.method == method)
        .filter(|removal| {
            scope.is_none_or(|scope| removal.scope.as_deref() == Some(scope.as_str()))
        })
        .map(|removal| Work::Removed {
            account: name.to_string(),
            event: id.to_string(),
            removal,
        }))
}

/// `event.update`: the change the client typed, read against the cached
/// event, and refused when the user may not make it.
fn plan_update(
    params: &Value,
    snapshot: &super::super::config::Snapshot,
) -> Result<Work, RpcError> {
    only_params(
        "event.update",
        params,
        &["account", "event", "fields", "scope"],
    )?;
    let request: EventUpdateParams = serde_json::from_value(params.clone())
        .map_err(|e| invalid_params(format!("event.update: {e}")))?;
    if let Some(row_id) = imip_row_id(&request.event) {
        return plan_imip_update(request, row_id, snapshot);
    }
    let name = request.account.as_str();
    let scope = scope_param(request.scope.as_deref())?;
    let (account, store) = change_store("event.update", name, &request.event, snapshot)?;
    let (event, calendar, scope) = addressed_event(&store, name, &request.event, scope)?;
    if request.fields.recurrence.is_some() && scope != Some(EventScope::Series) {
        return Err(invalid_params(match scope {
            Some(_) => "An occurrence repeats by its series' rule; change the rule in the series \
                        scope"
                .to_string(),
            None => format!(
                "{} does not repeat, and mp cannot turn it into a series; create a recurring \
                 event instead",
                event.summary
            ),
        }));
    }
    let mut patch = resolve_patch(&request.fields, &event, local_zone()).map_err(invalid_params)?;
    // Turning off a meeting that is not online changes nothing.
    if patch.online_meeting == Some(false) && !event.is_online_meeting {
        patch.online_meeting = None;
    }
    if patch.is_empty() {
        return Err(invalid_params(
            "Nothing to change: name at least one field of the event",
        ));
    }
    // An attendee changes only their own copy's reminder and show-as.
    if !event.is_organizer && !patch.only_own_copy() {
        return Err(invalid_params(ORGANIZER_ONLY_REFUSAL));
    }
    if patch.online_meeting == Some(false) {
        return Err(invalid_params(format!(
            "{} stays a Teams meeting: the server keeps its link once it exists",
            event.summary
        )));
    }
    if patch.online_meeting == Some(true)
        && !event.is_online_meeting
        && !calendar_features(&account, &calendar).contains(&CalendarFeature::OnlineMeeting)
    {
        return Err(no_teams_refusal(&account, &calendar));
    }
    if patch.body.is_some() && event.is_online_meeting {
        return Err(invalid_params(format!(
            "The description of {} cannot be changed from mp yet: the server would drop its \
             Teams join details; change it in Outlook",
            event.summary
        )));
    }
    Ok(Work::Change(Box::new(ChangeWork {
        account,
        event,
        change: Change::Update(Box::new(patch)),
        scope,
        named: request.event,
        email: snapshot.config.email.clone(),
    })))
}

/// The refusal of an attendee's change to anything but their own copy's
/// reminder and show-as.
pub const ORGANIZER_ONLY_REFUSAL: &str = "Only the organizer can change this event";

/// The refusal of a Teams meeting on `calendar`, which offers none.
fn no_teams_refusal(account: &AccountConfig, calendar: &Calendar) -> RpcError {
    let name = &account.name;
    invalid_params(if calendar.offers_teams() {
        format!("The calendar backend of {name} offers no Teams meetings")
    } else {
        format!(
            "The calendar {} of {name} offers no Teams meetings (the mailbox has no Teams \
             licence)",
            calendar.name
        )
    })
}

/// `event.cancel`: a meeting the user organizes, which tells its attendees.
fn plan_cancel(
    params: &Value,
    snapshot: &super::super::config::Snapshot,
) -> Result<Work, RpcError> {
    only_params(
        "event.cancel",
        params,
        &["account", "comment", "event", "occurrence", "scope"],
    )?;
    let request: EventCancelParams = serde_json::from_value(params.clone())
        .map_err(|e| invalid_params(format!("event.cancel: {e}")))?;
    if let Some(row_id) = imip_row_id(&request.event) {
        return plan_imip_cancel(request, row_id, snapshot);
    }
    if request.occurrence.is_some() {
        return Err(invalid_params(format!(
            "occurrence names an occurrence of an invitation mail's series; an occurrence of \
             the server's series {} is cancelled by its own id, with the occurrence scope",
            request.event
        )));
    }
    let scope = scope_param(request.scope.as_deref())?;
    let (account, store) =
        change_store("event.cancel", &request.account, &request.event, snapshot)?;
    if let Some(retry) =
        retried_removal("event.cancel", &store, &account.name, &request.event, scope)?
    {
        return Ok(retry);
    }
    let (event, _, scope) = addressed_event(&store, &account.name, &request.event, scope)?;
    if !event.is_organizer {
        return Err(invalid_params(format!(
            "Only the organizer can cancel {}; decline it instead",
            event.summary
        )));
    }
    if event.attendees.is_empty() {
        return Err(invalid_params(format!(
            "{} invites nobody, so there is nobody to tell; delete it instead",
            event.summary
        )));
    }
    let comment = request.comment.filter(|comment| !comment.trim().is_empty());
    Ok(Work::Change(Box::new(ChangeWork {
        account,
        event,
        change: Change::Cancel { comment },
        scope,
        named: request.event,
        email: snapshot.config.email.clone(),
    })))
}

/// The refusal of an organizer's change of an invitation mail on a Graph
/// account, which sends no SMTP (`ANO-4`, as for its first send).
pub const GRAPH_IMIP_CHANGE_REFUSAL: &str =
    "Changing or cancelling an invitation by mail is not supported for Graph accounts yet \
     (#0036, blocked on #0035)";

/// The account, the agenda event and the sent invitation of the invitation
/// mail `row_id` an organizer's change addresses, each refused before an
/// operation starts: a Graph account, an event the agenda does not list (an
/// older version, or no invitation), an invitation the account did not
/// organise, one cancelled already, and one with an earlier change the
/// outbox holds with no final verdict ([`crate::invite::unsettled_change`]),
/// which a change built now on the agenda's version would contradict.
///
/// That last check runs first, before the agenda and the stored versions
/// are read: a sync pass that settles the earlier change files its copy
/// before it marks the row `done` (`outbox::finish_done` ingests, then
/// writes the state, each committed in turn), so once the check finds no
/// row unsettled every read after it sees the version that row carried. Run
/// after those reads, a row settling between them and the check would let
/// through a change built on the version before it.
fn organised(
    name: &str,
    id: &str,
    row_id: i64,
    snapshot: &super::super::config::Snapshot,
) -> Result<(AccountConfig, Sourced, crate::invite::OrganizedRow), RpcError> {
    let account = super::account::configured_account(&snapshot.accounts, name)?.clone();
    if account.auth_method == AuthMethod::Graph {
        return Err(RpcError {
            code: super::INVALID_PARAMS,
            message: GRAPH_IMIP_CHANGE_REFUSAL.to_string(),
            data: Some(json!({"account": name, "event": id})),
        });
    }
    super::account::ready_account(&snapshot.accounts, name)?;
    let store = open_store(name)?;
    let blobs = BlobStore::for_account(name);
    refuse_while_unsettled(&store, &blobs, name, row_id)?;
    let found = crate::calendar_view::get(&account, id, local_zone())
        .map_err(|e| server_error(name, &e))?
        .ok_or_else(|| {
            invalid_params(format!(
                "{name} has no event {id} (an older version of an invitation, or no invitation \
                 at all)"
            ))
        })?;
    let row = crate::invite::organized_row(&store, &blobs, &account, row_id)
        .map_err(|e| invalid_params(format!("{e:#}")))?;
    if found.event.cancelled {
        return Err(invalid_params(format!(
            "{} is cancelled already; there is nothing left to change",
            found.event.summary
        )));
    }
    Ok((account, found, row))
}

/// The guard's refusal of a change of the invitation on row `row_id` of
/// `name` while the outbox holds an earlier change of its `UID` with no
/// final verdict ([`crate::invite::unsettled_change`]), read from the row's
/// own `invite.ics`; a row that carries no invitation passes, and the reads
/// after it refuse it in their own words.
fn refuse_while_unsettled(
    store: &Store,
    blobs: &BlobStore,
    name: &str,
    row_id: i64,
) -> Result<(), RpcError> {
    let Some(invite) = crate::store::read::load_invite_ics(store, blobs, row_id)
        .and_then(|ics| crate::calendar::parse_ics(&ics))
    else {
        return Ok(());
    };
    let Some(uid) = invite.uid.as_deref() else {
        return Ok(());
    };
    let waiting = crate::invite::unsettled_change(store, blobs, name, uid)
        .map_err(|e| server_error(name, &e))?;
    match waiting {
        Some(waiting) => Err(invalid_params(unsettled_refusal(
            invite.summary.as_deref().unwrap_or(uid),
            name,
            &waiting,
        ))),
        None => Ok(()),
    }
}

/// Whether the change planned as `planned` on row `row_id` of `account` can
/// still go out as built, checked under the account's lock before its first
/// message is enqueued: no earlier change of the `UID` waits in the outbox
/// (the guard's refusal, as at plan time), and none was filed since the plan
/// (the version it was built on is still the newest, so its `SEQUENCE` is).
fn still_as_planned(account: &AccountConfig, row_id: i64, planned: &Planned) -> anyhow::Result<()> {
    let store = Store::open(crate::config::store_path(&account.name))?;
    let blobs = BlobStore::for_account(&account.name);
    if let Some(waiting) =
        crate::invite::unsettled_change(&store, &blobs, &account.name, &planned.uid)?
    {
        anyhow::bail!(
            "{}; nothing was sent",
            unsettled_refusal(&planned.summary, &account.name, &waiting)
        );
    }
    let now = crate::invite::organized_row(&store, &blobs, account, row_id)?;
    if now.next_sequence != planned.next_sequence {
        anyhow::bail!(
            "{} changed while this change waited to go out, so it was built on the version \
             before; nothing was sent, so change {} again as the agenda now shows it",
            planned.summary,
            planned.summary
        );
    }
    Ok(())
}

/// The refusal of a change of `summary` while an earlier one waits in
/// `name`'s outbox: what holds it, then the way out.
fn unsettled_refusal(
    summary: &str,
    name: &str,
    waiting: &crate::invite::UnsettledChange,
) -> String {
    let id = waiting.row_id;
    let lead = format!("{summary} has an earlier change waiting in the outbox (row {id})");
    let stale = "a change made now would be built on the version before it";
    // A discard keeps on the agenda a version some attendee may hold
    // (`outbox::discard`), so it is a way out in every stage; said only when
    // someone may hold it.
    let kept = if waiting.held {
        " (a version some attendee may already hold stays on the agenda)"
    } else {
        ""
    };
    match waiting.stage {
        crate::invite::Unsettled::Queued => match waiting.retry_until {
            // The listing's words for the end of the retries (PERSO-330).
            Some(until) => format!(
                "{lead} that has not reached every attendee yet, and {stale}; the server could \
                 not be reached, and the outbox retries it on its own with a later sync of \
                 {name} {}, so change {summary} once it has gone out, or drop it first with mp \
                 outbox discard -A {name} {id}{kept}",
                mp_client::format::retry_until_phrase(until)
            ),
            None => format!(
                "{lead} that has not reached every attendee yet, and {stale}; it goes out on its \
                 own with a later sync of {name}, so change {summary} once it has, or drop it \
                 first with mp outbox discard -A {name} {id}{kept}"
            ),
        },
        crate::invite::Unsettled::Filing => format!(
            "{lead}: it was sent and its copy is not filed in Sent yet, where the agenda reads \
             it, so {stale}; it is filed on its own with a later sync of {name}, so change \
             {summary} once it is, or file it locally at once with mp outbox discard -A \
             {name} {id}, which leaves its copy in Sent to a later sync"
        ),
        crate::invite::Unsettled::Unsent if waiting.held => format!(
            "{lead}: it reached some attendees and never reached the server for the rest, so \
             {stale}; send it to the rest with mp outbox retry -A {name} {id} or drop it with \
             mp outbox discard -A {name} {id}{kept}, and change {summary} after"
        ),
        crate::invite::Unsettled::Unsent => format!(
            "{lead}: it never reached the server, so nothing was sent, and {stale}; send it \
             with mp outbox retry -A {name} {id} or drop it with mp outbox discard -A {name} \
             {id}, and change {summary} after"
        ),
        crate::invite::Unsettled::Unconfirmed => format!(
            "{lead}: the server gave no verdict for some of its attendees, who may have it, so \
             {stale}; check whether it arrived, then send it again with mp outbox retry -A \
             {name} {id} or drop it with mp outbox discard -A {name} {id}{kept}, and change \
             {summary} after"
        ),
    }
}

/// `event.update` of an invitation mail the account organised: the new
/// version, at the next `SEQUENCE`, to the attendees it invites, and a
/// cancellation to the ones it drops.
fn plan_imip_update(
    request: EventUpdateParams,
    row_id: i64,
    snapshot: &super::super::config::Snapshot,
) -> Result<Work, RpcError> {
    let (account, found, row) = organised(&request.account, &request.event, row_id, snapshot)?;
    let scope = scope_param(request.scope.as_deref())?;
    let event = &found.event;
    if event.kind == EventKind::Single {
        match scope {
            Some(EventScope::Occurrence) => {
                return Err(invalid_params(format!(
                    "{} is not an occurrence of a series",
                    event.summary
                )))
            }
            Some(EventScope::Series) => {
                return Err(invalid_params(format!(
                    "{} is not part of a series",
                    event.summary
                )))
            }
            None => {}
        }
    }
    let patch = resolve_patch(&request.fields, event, local_zone()).map_err(invalid_params)?;
    let (spec, messages) =
        crate::invite::update_messages(&row.invite, &event.time, &patch, row.next_sequence)
            .map_err(invalid_params)?;
    let ics = messages
        .first()
        .map(|message| message.ics.clone())
        .ok_or_else(|| internal("an update built no message"))?;
    Ok(Work::Imip(Box::new(ImipChangeWork {
        account,
        method: "event.update",
        named: request.event,
        row_id,
        planned: Planned::of(&row, &event.summary),
        scope: None,
        messages,
        update: Some(SentVersion {
            uid: spec.uid,
            ics,
            summary: spec.summary,
        }),
        nobody_invited: false,
        email: snapshot.config.email.clone(),
        secrets: snapshot.config.secrets_backend,
    })))
}

/// `event.cancel` of an invitation mail the account organised, told to
/// every attendee: the whole event, a whole series, one occurrence of a
/// series named by its start, or an occurrence the account changed on its
/// own (an override), in the scope the client names. One that names nobody
/// but its organizer is cancelled without mail (PERSO-389).
fn plan_imip_cancel(
    request: EventCancelParams,
    row_id: i64,
    snapshot: &super::super::config::Snapshot,
) -> Result<Work, RpcError> {
    let scope = scope_param(request.scope.as_deref())?;
    let occurrence = request.occurrence.as_deref().map(str::trim);
    // A blank occurrence (an unset shell variable) names none; read as
    // absent, it would cancel the whole series.
    if occurrence == Some("") {
        return Err(invalid_params(
            "The occurrence is blank: name the occurrence to cancel by its start \
             (2026-12-21T09:00), or leave it out to cancel the whole invitation",
        ));
    }
    let (account, found, row) = organised(&request.account, &request.event, row_id, snapshot)?;
    let title = found.event.summary.as_str();
    let named = |when: &str| {
        crate::invite::occurrence_recurrence_id(
            &row.invite,
            when,
            local_zone(),
            &row.cancelled_occurrences,
        )
        .map_err(|e| invalid_params(format!("{e:#}")))
    };
    let (recurrence_id, scope) = if let Some(own) = &row.invite.recurrence_id {
        if occurrence.is_some() {
            return Err(invalid_params(format!(
                "{title} is one occurrence already; cancel it in the occurrence scope, naming no \
                 other"
            )));
        }
        match scope {
            None => {
                return Err(invalid_params(format!(
                    "{title} is one occurrence of a series: name the scope, occurrence or series"
                )))
            }
            Some(EventScope::Occurrence) => (Some(own.clone()), Some(EventScope::Occurrence)),
            Some(EventScope::Series) => (None, Some(EventScope::Series)),
        }
    } else if row.invite.recurring {
        match (scope, occurrence) {
            (Some(EventScope::Series), Some(_)) => {
                return Err(invalid_params(format!(
                    "An occurrence is cancelled in the occurrence scope; the series scope \
                     cancels all of {title}"
                )))
            }
            (Some(EventScope::Occurrence), None) => {
                return Err(invalid_params(format!(
                    "To cancel one occurrence of {title}, name the occurrence (its start)"
                )))
            }
            (_, Some(when)) => (Some(named(when)?), Some(EventScope::Occurrence)),
            (_, None) => (None, Some(EventScope::Series)),
        }
    } else {
        if let Some(when) = occurrence {
            named(when)?;
        }
        match scope {
            None => (None, None),
            Some(EventScope::Occurrence) => {
                return Err(invalid_params(format!(
                    "{title} is not an occurrence of a series"
                )))
            }
            Some(EventScope::Series) => {
                return Err(invalid_params(format!("{title} is not part of a series")))
            }
        }
    };
    let comment = request.comment.filter(|comment| !comment.trim().is_empty());
    let message = crate::invite::cancel_message(
        &row.invite,
        row.next_sequence,
        recurrence_id.as_ref(),
        comment.as_deref(),
    )
    .map_err(|e| invalid_params(format!("{e:#}")))?;
    Ok(Work::Imip(Box::new(ImipChangeWork {
        account,
        method: "event.cancel",
        planned: Planned::of(&row, title),
        named: request.event,
        row_id,
        scope: scope.map(|scope| scope.as_str().to_string()),
        messages: vec![message],
        update: None,
        nobody_invited: crate::invite::nobody_invited(&row.invite),
        email: snapshot.config.email.clone(),
        secrets: snapshot.config.secrets_backend,
    })))
}

/// `event.delete`: an event that tells nobody, one without attendees or
/// the user's copy of a meeting its organizer cancelled.
fn plan_delete(
    params: &Value,
    snapshot: &super::super::config::Snapshot,
) -> Result<Work, RpcError> {
    only_params("event.delete", params, &["account", "event", "scope"])?;
    let request: EventDeleteParams = serde_json::from_value(params.clone())
        .map_err(|e| invalid_params(format!("event.delete: {e}")))?;
    let scope = scope_param(request.scope.as_deref())?;
    let (account, store) =
        change_store("event.delete", &request.account, &request.event, snapshot)?;
    if let Some(retry) =
        retried_removal("event.delete", &store, &account.name, &request.event, scope)?
    {
        return Ok(retry);
    }
    let (event, _, scope) = addressed_event(&store, &account.name, &request.event, scope)?;
    if !event.cancelled {
        if event.is_organizer && !event.attendees.is_empty() {
            return Err(invalid_params(format!(
                "{} is a meeting with attendees; cancel it to tell them",
                event.summary
            )));
        }
        if !event.is_organizer && (event.organizer.is_some() || !event.attendees.is_empty()) {
            return Err(invalid_params(format!(
                "{} is a meeting you were invited to; decline it to tell the organizer",
                event.summary
            )));
        }
    }
    Ok(Work::Change(Box::new(ChangeWork {
        account,
        event,
        change: Change::Delete,
        scope,
        named: request.event,
        email: snapshot.config.email.clone(),
    })))
}

/// `event.create`: the account's backend and scope, the event the client
/// typed, and the calendar it goes to, each refused before an operation
/// starts.
fn plan_create(
    params: &Value,
    snapshot: &super::super::config::Snapshot,
) -> Result<Work, RpcError> {
    only_params(
        "event.create",
        params,
        &["account", "calendar", "event", "transaction_id"],
    )?;
    let request: EventCreateParams = serde_json::from_value(params.clone())
        .map_err(|e| invalid_params(format!("event.create: {e}")))?;
    let name = request.account.clone();
    let account = super::account::configured_account(&snapshot.accounts, &name)?.clone();
    match choose_backend(&account) {
        Ok(BackendChoice::None) => {
            return Err(invalid_params(format!(
                "{name} has no calendar backend, so it has no server calendar to create the \
                 event in; an invitation from it goes out by mail (send.invite, which \
                 mp event create sends for such an account)"
            )))
        }
        Ok(_) => {}
        Err(CalendarBackendError::Other(e)) => return Err(invalid_params(format!("{e:#}"))),
        Err(e) => return Err(backend_error(&name, e)),
    }
    super::account::ready_account(&snapshot.accounts, &name)?;
    preflight_scope(&account).map_err(|e| backend_error(&name, e))?;
    let input = resolve_input(&request.event, local_zone()).map_err(invalid_params)?;

    let store = open_store(&name)?;
    let calendars = cache::list_calendars(&store, &name).map_err(|e| server_error(&name, &e))?;
    let calendar = match request
        .calendar
        .as_deref()
        .filter(|id| !id.trim().is_empty())
    {
        Some(id) => calendars
            .into_iter()
            .find(|calendar| calendar.id == id)
            .ok_or_else(|| {
                invalid_params(format!(
                    "{name} has no calendar {id}; calendar.list names them"
                ))
            })?,
        None => calendars
            .into_iter()
            .find(|calendar| calendar.is_default)
            .ok_or_else(|| {
                invalid_params(format!(
                    "{name} has no default calendar yet: its calendars have not synced \
                     ({})",
                    mp_core::mp_command::here(&["calendar", "rebuild", "-A", &name])
                ))
            })?,
    };
    if !calendar.can_edit {
        return Err(invalid_params(format!(
            "The calendar {} of {name} is read-only",
            calendar.name
        )));
    }
    if input.online_meeting
        && !calendar_features(&account, &calendar).contains(&CalendarFeature::OnlineMeeting)
    {
        return Err(no_teams_refusal(&account, &calendar));
    }
    let transaction_id = match request.transaction_id.as_deref().map(str::trim) {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => mp_core::request_id::mint(),
    };
    let others = snapshot
        .accounts
        .iter()
        .map(|other| other.name.clone())
        .filter(|other| *other != name)
        .collect();
    Ok(Work::Create(Box::new(CreateWork {
        account,
        calendar,
        input,
        transaction_id,
        others,
        email: snapshot.config.email.clone(),
    })))
}

/// `calendar.rsvp`: the iMIP reply to a message addressed by selector or row.
fn plan_rsvp(
    method: &str,
    params: &Value,
    snapshot: &super::super::config::Snapshot,
) -> Result<Work, RpcError> {
    only_params(
        method,
        params,
        &["account", "mailbox", "response", "row_id", "selector"],
    )?;
    let name = string_param(params, "account")?;
    let account = super::account::configured_account(&snapshot.accounts, &name)?.clone();

    // `ANO-4` before anything else: the refusal must not depend on a selector
    // resolving, because the surface that shows it has no message in hand.
    refuse_graph_rsvp(&account)?;

    let response = string_param(params, "response")?;
    let (rsvp, _) = parse_response(&response)?;

    let addressed = |key: &str| !matches!(params.get(key), None | Some(Value::Null));
    if addressed("row_id") && addressed("selector") {
        return Err(invalid_params(
            "row_id and selector are two addresses; send exactly one",
        ));
    }
    if !addressed("row_id") {
        // Read before the store is opened, so a selector naming another
        // account is refused in the same order it always was.
        bound_to(&string_param(params, "selector")?, &account)?;
    }
    super::account::ready_account(&snapshot.accounts, &name)?;

    let store = open_store(&name)?;
    // `row_id` is the `messages.id` a `message.list` row carries, the address
    // P5-U4 gave `message.get` and P5-U6 gives this method: the TUI's agenda
    // row holds a `MessageRef` and nothing else (#0050), and re-deriving a
    // selector for it would be a whole-message read to answer a keypress.
    let (row, canonical) = if addressed("row_id") {
        let row_id = params
            .get("row_id")
            .and_then(Value::as_i64)
            .ok_or_else(|| invalid_params("row_id is a messages.id, which is an integer"))?;
        row_by_id(&store, &name, row_id)?
    } else {
        let selector = string_param(params, "selector")?;
        let query = crate::selector::parse_in(
            &selector,
            crate::selector::Namespace::Received,
            &name,
            params.get("mailbox").and_then(Value::as_str),
        )
        .map_err(|e| invalid_params(format!("{e:#}")))?;
        crate::selector::resolve_received(&store, &query)
            .map_err(|e| invalid_params(format!("{e:#}")))?
    };
    rsvp_work(
        account,
        &store,
        &row,
        canonical,
        rsvp,
        response,
        None,
        snapshot.config.secrets_backend,
        ReplyShape::Rsvp,
    )
    .map(|work| Work::Rsvp(Box::new(work)))
}

/// `event.respond`: an answer through the backend for a server event, the
/// iMIP reply for an invitation mail's event.
fn plan_respond(
    params: &Value,
    snapshot: &super::super::config::Snapshot,
) -> Result<Work, RpcError> {
    only_params(
        "event.respond",
        params,
        &[
            "account",
            "comment",
            "event",
            "proposed_time",
            "response",
            "send_response",
        ],
    )?;
    let request: EventRespondParams = serde_json::from_value(params.clone())
        .map_err(|e| invalid_params(format!("event.respond: {e}")))?;
    let name = request.account.clone();
    let account = super::account::configured_account(&snapshot.accounts, &name)?.clone();
    let (rsvp, response) = parse_response(&request.response)?;
    let send_response = request.send_response.unwrap_or(true);
    let comment = request
        .comment
        .clone()
        .filter(|comment| !comment.trim().is_empty());
    if request.proposed_time.is_some() && response == Response::Accept {
        return Err(invalid_params(PROPOSAL_WITH_ACCEPT_REFUSAL));
    }

    if let Some(row_id) = imip_row_id(&request.event) {
        refuse_graph_rsvp(&account)?;
        if request.proposed_time.is_some() {
            return Err(invalid_params(IMIP_PROPOSAL_REFUSAL));
        }
        if !send_response {
            return Err(RpcError {
                code: super::INVALID_PARAMS,
                message: IMIP_SILENT_REFUSAL.to_string(),
                data: Some(json!({"account": name, "event": request.event})),
            });
        }
        super::account::ready_account(&snapshot.accounts, &name)?;
        let store = open_store(&name)?;
        let (row, canonical) = row_by_id(&store, &name, row_id)?;
        return rsvp_work(
            account,
            &store,
            &row,
            canonical,
            rsvp,
            request.response,
            comment,
            snapshot.config.secrets_backend,
            ReplyShape::Event {
                event: request.event,
            },
        )
        .map(|work| Work::Rsvp(Box::new(work)));
    }

    match choose_backend(&account) {
        Ok(BackendChoice::None) => {
            return Err(invalid_params(format!(
                "{name} has no calendar backend, so {} names no server event; an invitation \
                 mail's event is answered as imip:<row_id>",
                request.event
            )))
        }
        Ok(_) => {}
        Err(CalendarBackendError::Other(e)) => return Err(invalid_params(format!("{e:#}"))),
        Err(e) => return Err(backend_error(&name, e)),
    }
    super::account::ready_account(&snapshot.accounts, &name)?;
    // A sign-in without the calendar scope is refused here, before an
    // operation exists, and without a call to the server.
    preflight_scope(&account).map_err(|e| backend_error(&name, e))?;
    if !send_response && request.proposed_time.is_some() {
        return Err(invalid_params(SILENT_PROPOSAL_REFUSAL));
    }
    // Graph refuses a comment on an answer it does not send (HTTP 400), and
    // an answer nobody is told of has no one to read one.
    if !send_response && comment.is_some() {
        return Err(invalid_params(SILENT_COMMENT_REFUSAL));
    }
    let proposed = match &request.proposed_time {
        Some(proposal) => Some(planned_proposal(&account, &request.event, proposal)?),
        None => None,
    };
    Ok(Work::Respond(Box::new(RespondWork {
        account,
        event: request.event,
        response,
        word: request.response,
        comment,
        send_response,
        proposed,
        email: snapshot.config.email.clone(),
    })))
}

/// The refusal of a proposed time with an accept, which Graph takes no
/// proposal on and which would agree to the time it proposes to move.
pub const PROPOSAL_WITH_ACCEPT_REFUSAL: &str =
    "A new time is proposed with tentative or decline, not with accept";

/// The refusal of a proposed time that would not reach the organizer.
pub const SILENT_PROPOSAL_REFUSAL: &str =
    "A proposed time goes to the organizer, so it needs send_response; drop the proposal to \
     answer without telling them";

/// The refusal of a comment on an answer that would not reach the
/// organizer.
pub const SILENT_COMMENT_REFUSAL: &str =
    "A comment goes to the organizer, so it needs send_response; drop the comment to answer \
     without telling them";

/// The refusal of a proposed time on an invitation mail's event: the iMIP
/// path builds no iCalendar `COUNTER`.
pub const IMIP_PROPOSAL_REFUSAL: &str =
    "mp cannot propose a new time by mail yet (no iCalendar COUNTER); answer tentative or \
     decline with a comment naming the time you suggest";

/// The new time `proposal` names for the cached server event `id` of
/// `account`, refused before an operation starts: an event the cache does
/// not hold, one that was cancelled, one the user organizes, one whose
/// organizer accepts no proposals, and a calendar whose backend cannot
/// propose.
fn planned_proposal(
    account: &AccountConfig,
    id: &str,
    proposal: &EventProposedTime,
) -> Result<ProposedTime, RpcError> {
    let name = account.name.as_str();
    let store = open_store(name)?;
    let event = cache::get_event(&store, name, id)
        .map_err(|e| server_error(name, &e))?
        .ok_or_else(|| {
            invalid_params(format!(
                "{name} has no event {id} to propose a new time for (not synced yet, or gone)"
            ))
        })?;
    if event.cancelled {
        return Err(invalid_params(format!(
            "{} was cancelled by its organizer; there is no time to move",
            event.summary
        )));
    }
    if event.is_organizer {
        return Err(invalid_params(format!(
            "You organize {}; change its time with event.update instead of proposing one",
            event.summary
        )));
    }
    if !event.allow_new_time_proposals {
        return Err(invalid_params(format!(
            "The organizer of {} does not accept new time proposals",
            event.summary
        )));
    }
    let proposes = cache::list_calendars(&store, name)
        .map_err(|e| server_error(name, &e))?
        .into_iter()
        .find(|calendar| calendar.id == event.calendar)
        .is_some_and(|calendar| {
            calendar_features(account, &calendar).contains(&CalendarFeature::ProposeTime)
        });
    if !proposes {
        return Err(invalid_params(format!(
            "The calendar backend of {name} cannot propose a new time"
        )));
    }
    resolve_proposal(proposal, &event, local_zone()).map_err(invalid_params)
}

/// `ANO-4`: no iMIP reply from a Graph account, which sends no SMTP.
fn refuse_graph_rsvp(account: &AccountConfig) -> Result<(), RpcError> {
    if account.auth_method == AuthMethod::Graph {
        return Err(RpcError {
            code: super::INVALID_PARAMS,
            message: GRAPH_RSVP_REFUSAL.to_string(),
            data: Some(json!({"account": account.name})),
        });
    }
    Ok(())
}

/// The answer a response word names, in both vocabularies.
fn parse_response(word: &str) -> Result<(Rsvp, Response), RpcError> {
    match word {
        "accept" => Ok((Rsvp::Accepted, Response::Accept)),
        "tentative" => Ok((Rsvp::Tentative, Response::Tentative)),
        "decline" => Ok((Rsvp::Declined, Response::Decline)),
        other => Err(invalid_params(format!(
            "response is one of \"accept\", \"tentative\", \"decline\", not {other:?}"
        ))),
    }
}

/// The row `row_id` of `account`'s store and its own copy's selector, UID
/// included when its mailbox holds a twin (PERSO-340), as a row addressed by
/// selector is answered.
fn row_by_id(
    store: &Store,
    name: &str,
    row_id: i64,
) -> Result<(crate::store::read::MessageRow, crate::selector::Selector), RpcError> {
    let row = crate::store::read::find_by_id(store, row_id)
        .map_err(|e| server_error(name, &e))?
        .ok_or_else(|| invalid_params(format!("{name} holds no message with row id {row_id}")))?;
    let canonical =
        crate::selector::of_row(store, name, &row).map_err(|e| server_error(name, &e))?;
    Ok((row, canonical))
}

/// One iMIP reply to the invitation on `row`, whose own payload is the source
/// of truth for the reply (#0038 item 6).
#[allow(clippy::too_many_arguments)]
fn rsvp_work(
    account: AccountConfig,
    store: &Store,
    row: &crate::store::read::MessageRow,
    canonical: crate::selector::Selector,
    rsvp: Rsvp,
    response: String,
    comment: Option<String>,
    secrets: crate::secrets::SecretsBackendKind,
    shape: ReplyShape,
) -> Result<RsvpWork, RpcError> {
    let blobs = BlobStore::for_account(&account.name);
    let ics = crate::store::read::load_invite_ics(store, &blobs, row.id)
        .ok_or_else(|| invalid_params(format!("{canonical} carries no invitation to reply to")))?;
    Ok(RsvpWork {
        account,
        selector: canonical.to_string(),
        rsvp,
        response,
        comment,
        ics,
        request_message_id: row.message_id.clone(),
        secrets,
        shape,
    })
}

/// A selector naming another account is refused rather than answered from the
/// wrong address: the reply goes out over *this* account's transport.
fn bound_to(selector: &str, account: &AccountConfig) -> Result<(), RpcError> {
    let parts = crate::selector::parse(selector).map_err(|e| invalid_params(format!("{e:#}")))?;
    match parts.account {
        Some(named) if named != account.name => Err(invalid_params(format!(
            "selector names account '{named}', but this reply is bound to '{}'",
            account.name
        ))),
        _ => Ok(()),
    }
}

/// A backend failure as the error a client shows: the re-login prompt for a
/// missing scope, the refusal's sentence for a refused login, the failure
/// itself otherwise.
pub(super) fn backend_error(account: &str, error: CalendarBackendError) -> RpcError {
    match error {
        CalendarBackendError::MissingScope { scope } => RpcError {
            code: INTERNAL_ERROR,
            message: crate::oauth2::calendar_relogin_prompt(account),
            data: Some(json!({"account": account, "missing_scopes": [scope]})),
        },
        CalendarBackendError::LoginRefused(sentence) => RpcError {
            code: INTERNAL_ERROR,
            message: sentence,
            data: Some(json!({"account": account})),
        },
        CalendarBackendError::Other(e) => server_error(account, &e),
    }
}

// ---------------------------------------------------------------------------
// The operations
// ---------------------------------------------------------------------------

/// Run one operation to its terminal state.
async fn run(work: Work, handle: OperationHandle) {
    handle.set_running();
    match work {
        Work::Rebuild { account, server } => rebuild(account, server, handle).await,
        Work::Rsvp(work) => reply(*work, handle).await,
        Work::Respond(work) => respond(*work, handle).await,
        Work::Create(work) => create(*work, handle).await,
        Work::Change(work) => change(*work, handle).await,
        Work::Imip(work) => imip_change(*work, handle).await,
        Work::Removed {
            account,
            event,
            removal,
        } => {
            handle.announce(calendar_changed(&account));
            settle_removal(&handle, account, event, removal, Reached::default());
        }
    }
}

/// What a change left on the server, for the cache and the settle.
enum Changed {
    /// The event as the server holds it after an update.
    Updated(Box<CachedEvent>),
    /// The series as the server holds it after an update of the whole
    /// series.
    SeriesUpdated(Box<crate::calendar_backend::SeriesInfo>),
    /// The event is gone: cancelled or deleted.
    Removed(Removal),
}

/// Settle a cancel or a delete with its own result shape, a cancel with
/// the recipients the cancellation mp mailed did not reach ([`mail_owed`]).
fn settle_removal(
    handle: &OperationHandle,
    account: String,
    event: String,
    removal: Removal,
    unreached: Reached,
) {
    if removal.method == "event.cancel" {
        settle(
            handle,
            EventCancelResult {
                account,
                event,
                notified: removal.notified,
                scope: removal.scope,
                refused: unreached.refused,
                queued: unreached.queued,
                parked: unreached.parked,
                nobody_invited: false,
            },
        );
    } else {
        settle(
            handle,
            EventDeleteResult {
                account,
                event,
                scope: removal.scope,
            },
        );
    }
}

/// The series master a series write answered with, or the failure of an
/// answer that carried none readable.
fn written_master(
    series: &crate::calendar_backend::SeriesInfo,
) -> Result<CachedEvent, CalendarBackendError> {
    series.master.as_deref().cloned().ok_or_else(|| {
        anyhow::anyhow!(
            "the server wrote the series {} but answered with no readable master",
            series.master_id
        )
        .into()
    })
}

/// An update, a cancel or a delete: the server's answer, written into the
/// cache under the account's calendar lock (the updated event upserted, the
/// cancelled or deleted one removed, a series with every occurrence, an
/// updated series into the series cache with its calendar's token dropped),
/// then the sync that confirms it.
async fn change(work: ChangeWork, handle: OperationHandle) {
    let ChangeWork {
        account,
        event,
        change,
        scope,
        named,
        email,
    } = work;
    let series_scope = scope == Some(EventScope::Series);
    let scope_word = scope.map(|scope| scope.as_str().to_string());
    let removed_id = named.clone();
    let name = account.name.clone();
    let token = handle.token.clone();
    let method = match &change {
        Change::Update(_) => "event.update",
        Change::Cancel { .. } => "event.cancel",
        Change::Delete => "event.delete",
    };
    let (id, calendar) = (event.id.clone(), event.calendar.clone());
    let notified: Vec<String> = event.attendees.into_iter().map(|a| a.email).collect();
    let removal_scope = scope_word.clone();
    let changed = off_thread("the event change", move || async move {
        let backend = backend_for(&account)
            .await?
            .ok_or_else(|| anyhow::anyhow!("{} has no calendar backend", account.name))?;
        if !commit_point(method, &token).await {
            return Ok(None);
        }
        let (changed, mailed) = match change {
            Change::Update(patch) => {
                // What the write owes is mailed before any failure of the
                // backend after it is passed on: it went out only once the
                // server held the write.
                let written = backend.update_event(&calendar, &id, &patch).await;
                let mailed = mail_owed(&account, &backend, &email).await;
                let changed = match written? {
                    Written::Event(event) if !series_scope => Changed::Updated(event),
                    Written::Series(series) if series_scope => Changed::SeriesUpdated(series),
                    Written::Event(event) => {
                        return Err(anyhow::anyhow!(
                            "the server answered the change to the series with the event {}",
                            event.id
                        )
                        .into())
                    }
                    Written::Series(series) => {
                        return Err(anyhow::anyhow!(
                            "the server answered the change with the series {}",
                            series.master_id
                        )
                        .into())
                    }
                };
                (changed, mailed)
            }
            Change::Cancel { comment } => {
                let cancelled = backend.cancel_event(&id, comment).await;
                let mailed = mail_owed(&account, &backend, &email).await;
                cancelled?;
                // Who the cancellation mp mailed reached, when mp mails for
                // the server.
                let notified = mailed.told().map_or(notified, <[String]>::to_vec);
                let removal = Removal {
                    method: method.to_string(),
                    notified,
                    scope: removal_scope,
                };
                (Changed::Removed(removal), mailed)
            }
            Change::Delete => {
                backend.delete_event(&id).await?;
                let removal = Removal {
                    method: method.to_string(),
                    notified: Vec::new(),
                    scope: removal_scope,
                };
                (Changed::Removed(removal), Mailed::default())
            }
        };
        let store = Store::open(crate::config::store_path(&account.name))?;
        let lock = crate::calendar_sync::account_lock(&account.name);
        let _held = lock.lock().await;
        let now = Utc::now();
        match &changed {
            Changed::Updated(event) => cache::upsert_event(&store, &account.name, event)?,
            Changed::SeriesUpdated(series) => {
                // The token goes first: a failure after it leaves a baseline
                // to come rather than a delta that cannot clean the series.
                cache::forget_sync_state(&store, &account.name, &calendar)?;
                cache::upsert_series(&store, &account.name, series)?;
            }
            Changed::Removed(removal) if series_scope => {
                cache::remove_series(&store, &account.name, &id, &removed_id, removal, now)?;
            }
            Changed::Removed(removal) => {
                cache::remove_event(&store, &account.name, &id, removal, now)?;
            }
        }
        if let Err(e) =
            crate::calendar_sync::sync_account(&store, &backend, &account.name, Utc::now()).await
        {
            warn!(
                "[calendar] {}: the sync after {method} failed: {e}",
                account.name
            );
        }
        Ok::<_, CalendarBackendError>(Some((changed, mailed)))
    })
    .await;
    match changed {
        // Cancelled at the commit point: nothing was sent, and the registry
        // has already settled the operation.
        Ok(Ok(None)) => {}
        Ok(Ok(Some((changed, mailed)))) => {
            handle.announce(calendar_changed(&name));
            if let Some(contacts) = mailed.contacts {
                handle.announce(super::contact::contact_changed(&name, contacts));
            }
            let unreached = mailed.unreached();
            let updated = match changed {
                Changed::Updated(updated) => *updated,
                Changed::SeriesUpdated(series) => match written_master(&series) {
                    Ok(master) => master,
                    Err(e) => return handle.fail(DomainError::from(backend_error(&name, e))),
                },
                Changed::Removed(removal) => {
                    return settle_removal(&handle, name, named, removal, unreached);
                }
            };
            match (Sourced {
                event: updated,
                source: None,
                cancelled_instances: Vec::new(),
            })
            .to_wire()
            {
                Ok(event) => settle(
                    &handle,
                    EventUpdateResult {
                        account: name,
                        event,
                        scope: scope_word,
                        refused: unreached.refused,
                        queued: unreached.queued,
                        parked: unreached.parked,
                    },
                ),
                Err(e) => handle.fail(DomainError::internal(format!("{e:#}"))),
            }
        }
        Ok(Err(e)) => handle.fail(DomainError::from(backend_error(&name, e))),
        Err(e) => handle.fail(DomainError::internal(format!("{e:#}"))),
    }
}

/// `calendar.rebuild`: the fold of the stored replies onto the stored
/// invitations, which every account's invitation mails feed into its view,
/// and on an account with a backend the resync of its server cache, reported
/// under `server`.
///
/// The fold settles the operation: a resync that failed is the `server`
/// member's `error`, with the re-login prompt for a sign-in without the
/// calendar scope, so `mp calendar rebuild` over every account still reports
/// each account's fold.
async fn rebuild(account: String, server: Option<Box<AccountConfig>>, handle: OperationHandle) {
    let name = account.clone();
    let folded = match tokio::task::spawn_blocking(move || fold(&account)).await {
        Ok(Ok(result)) => result,
        Ok(Err(e)) => return handle.fail(DomainError::internal(format!("{e:#}"))),
        Err(e) => {
            return handle.fail(DomainError::internal(format!(
                "the calendar fold of {name} {e}"
            )))
        }
    };
    let mut result = folded;
    if let Some(account) = server {
        let resynced = resync(*account).await;
        if resynced.get("error").is_none() {
            handle.announce(calendar_changed(&name));
        }
        result["server"] = resynced;
    }
    handle.succeed(result);
}

/// The fold: what the stored replies resolve on the stored invitations. It
/// writes nothing; attendee statuses are derived where they are displayed
/// (#0038 scope item 6).
fn fold(account: &str) -> anyhow::Result<Value> {
    let store = Store::open(crate::config::store_path(account))?;
    let blobs = BlobStore::for_account(account);
    let report = reconcile_account(&store, &blobs, account);
    Ok(json!({
        "account": account,
        "resolved": report.resolved,
        "invites_seen": report.invites_seen,
        "replies_seen": report.replies_seen,
        "cancelled": report.cancelled,
    }))
}

/// The resync: drop the account's server cache, keeping which calendars are
/// hidden, and sync it afresh. `{calendars, upserts, removed, baselines,
/// failed}`, or `{error}` with the `{code, message, data}` of the failure.
async fn resync(account: AccountConfig) -> Value {
    let name = account.name.clone();
    let rebuilt = off_thread("the calendar rebuild", move || async move {
        let backend = backend_for(&account)
            .await?
            .ok_or_else(|| anyhow::anyhow!("{} has no calendar backend", account.name))?;
        let store = Store::open(crate::config::store_path(&account.name))?;
        let lock = crate::calendar_sync::account_lock(&account.name);
        let _held = lock.lock().await;
        crate::calendar_sync::rebuild_account(&store, &backend, &account.name, Utc::now()).await
    })
    .await;
    let error = match rebuilt {
        Ok(Ok(report)) => {
            let failed: Vec<Value> = report
                .failed
                .iter()
                .map(|(calendar, error)| json!({"calendar": calendar, "error": error}))
                .collect();
            return json!({
                "calendars": report.calendars,
                "upserts": report.upserts,
                "removed": report.removed,
                "baselines": report.baselines,
                "failed": failed,
            });
        }
        Ok(Err(e)) => backend_error(&name, e),
        Err(e) => internal(format!("{e:#}")),
    };
    warn!(
        "[calendar] {name}: the calendar rebuild failed: {}",
        error.message
    );
    let mut object = json!({"code": error.code, "message": error.message});
    if let Some(data) = error.data {
        object["data"] = data;
    }
    json!({ "error": object })
}

/// An answer through the backend, then the immediate sync that brings the
/// answer back into the cache.
async fn respond(work: RespondWork, handle: OperationHandle) {
    let RespondWork {
        account,
        event,
        response,
        word,
        comment,
        send_response,
        proposed,
        email,
    } = work;
    let name = account.name.clone();
    let token = handle.token.clone();
    let (answer_event, answer_comment) = (event.clone(), comment.clone());
    let proposed_time = proposed.as_ref().map(|proposed| CalendarTimeSlot {
        start: rfc3339(proposed.slot.start),
        end: rfc3339(proposed.slot.end),
    });
    let answered = off_thread("the event response", move || async move {
        let backend = backend_for(&account)
            .await?
            .ok_or_else(|| anyhow::anyhow!("{} has no calendar backend", account.name))?;
        if !commit_point("event.respond", &token).await {
            return Ok(None);
        }
        let answered = backend
            .respond(
                &answer_event,
                response,
                answer_comment,
                send_response,
                proposed,
            )
            .await;
        let mailed = mail_owed(&account, &backend, &email).await;
        answered?;
        let synced = async {
            let store = Store::open(crate::config::store_path(&account.name))?;
            let lock = crate::calendar_sync::account_lock(&account.name);
            let _held = lock.lock().await;
            crate::calendar_sync::sync_account(&store, &backend, &account.name, Utc::now())
                .await
                .map(|_| ())
        };
        if let Err(e) = synced.await {
            warn!(
                "[calendar] {}: the sync after an answer failed: {e}",
                account.name
            );
        }
        Ok::<_, CalendarBackendError>(Some(mailed))
    })
    .await;
    match answered {
        // Cancelled at the commit point: nothing was sent, and the registry
        // has already settled the operation.
        Ok(Ok(None)) => {}
        Ok(Ok(Some(mailed))) => {
            handle.announce(calendar_changed(&name));
            if let Some(contacts) = mailed.contacts {
                handle.announce(super::contact::contact_changed(&name, contacts));
            }
            // The reply mp mailed for a server that does not schedule, when
            // the answer sends one.
            let (via, delivered) = match mailed.told() {
                Some(told) if send_response => ("imip", !told.is_empty()),
                _ => ("server", send_response),
            };
            let unreached = mailed.unreached();
            settle(
                &handle,
                EventRespondResult {
                    account: name,
                    event,
                    response: word,
                    comment,
                    send_response,
                    via: via.into(),
                    delivered,
                    proposed_time,
                    refused: unreached.refused,
                    queued: unreached.queued,
                    parked: unreached.parked,
                },
            );
        }
        Ok(Err(e)) => handle.fail(DomainError::from(backend_error(&name, e))),
        Err(e) => handle.fail(DomainError::internal(format!("{e:#}"))),
    }
}

/// The creates running now, one lock per transaction id: a second try that
/// comes while the first still waits for its server looks for the event only
/// once the first has settled.
static CREATING: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// The lock of `transaction_id`'s create, dropping those nobody holds.
fn create_lock(transaction_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = CREATING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.retain(|_, lock| Arc::strong_count(lock) > 1);
    Arc::clone(locks.entry(transaction_id.to_string()).or_default())
}

/// The event a create with `transaction_id` made in `account`, and whether
/// it already carries `input`: a single event, or a series by its master.
fn made_by(
    store: &Store,
    account: &str,
    transaction_id: &str,
    input: &EventInput,
) -> anyhow::Result<Option<(CachedEvent, bool)>> {
    if let Some(event) = cache::event_by_transaction(store, account, transaction_id)? {
        let same = input.matches(&event) && input.matches_rule(None);
        return Ok(Some((event, same)));
    }
    let series = cache::series_by_transaction(store, account, transaction_id)?;
    Ok(series.and_then(|series| {
        let master = *series.master?;
        let same = input.matches(&master) && input.matches_rule(series.recurrence.as_ref());
        Some((master, same))
    }))
}

/// The refusal of a retry that names another calendar than the one its first
/// try made the event in: no server moves an event for a create, and a
/// second event would invite the attendees twice.
fn made_elsewhere(store: &Store, account: &str, event: &CachedEvent) -> CalendarBackendError {
    let calendar = cache::list_calendars(store, account)
        .unwrap_or_default()
        .into_iter()
        .find(|calendar| calendar.id == event.calendar)
        .map_or_else(|| event.calendar.clone(), |calendar| calendar.name);
    CalendarBackendError::Other(anyhow::anyhow!(
        "{} is already in the calendar {calendar} of {account}: the first try made it there. \
         Change or cancel it there",
        event.summary
    ))
}

/// A new event: the one the cache already holds under the transaction id
/// when it matches the input, that one patched with the input's fields when
/// the retry changed them, else the server's answer to the create; a written
/// event goes into the cache before the sync that confirms it. A recurring
/// input is a series, found by its master and written into the series cache,
/// whose occurrences the sync brings.
async fn create(work: CreateWork, handle: OperationHandle) {
    let CreateWork {
        account,
        calendar,
        input,
        transaction_id,
        others,
        email,
    } = work;
    let name = account.name.clone();
    let token = handle.token.clone();
    let tx = transaction_id.clone();
    let created = off_thread("the new event", move || async move {
        let creating = create_lock(&tx);
        let _alone = creating.lock().await;
        let store = Store::open(crate::config::store_path(&account.name))?;
        for other in &others {
            let path = crate::config::store_path(other);
            if !path.exists() {
                continue;
            }
            // An account whose store does not open blocks no other's event.
            let looked = Store::open(path).and_then(|store| {
                Ok(made_by(&store, other, &tx, &input)?
                    .map(|(event, _)| made_elsewhere(&store, other, &event)))
            });
            match looked {
                Ok(None) => {}
                Ok(Some(refusal)) => return Err(refusal),
                Err(e) => warn!("[calendar] {other}: looking for transaction {tx}: {e:#}"),
            }
        }
        // What a first try with this transaction id made, and whether it
        // already carries the input.
        let made = made_by(&store, &account.name, &tx, &input)?;
        if let Some((event, _)) = &made {
            if event.calendar != calendar.id {
                return Err(made_elsewhere(&store, &account.name, event));
            }
        }
        let connect = || async {
            backend_for(&account).await?.ok_or_else(|| {
                CalendarBackendError::from(anyhow::anyhow!(
                    "{} has no calendar backend",
                    account.name
                ))
            })
        };
        let mut connected = None;
        if let Some((event, true)) = &made {
            // Graph and EWS schedule, so their server invited every
            // attendee, which the configuration tells without signing in;
            // only a CalDAV server, or the fake standing in for one, may
            // have left the invitation to mp.
            let may_leave = matches!(
                choose_backend(&account)?,
                BackendChoice::Caldav(_) | BackendChoice::Fake(_)
            );
            if event.attendees.is_empty() || !may_leave {
                return Ok::<_, CalendarBackendError>(Some((event.clone(), Mailed::default())));
            }
            let backend = connect().await?;
            if let Some(mailed) = invitation_made(&store, &account, &backend, &tx).await? {
                return Ok(Some((event.clone(), mailed)));
            }
            connected = Some(backend);
        }
        let backend = match connected {
            Some(backend) => backend,
            None => connect().await?,
        };
        if !commit_point("event.create", &token).await {
            return Ok(None);
        }
        // A retry that changed the event a first try made patches it, as the
        // backend adopts it on Graph's ErrorDuplicateTransactionId; one that
        // did not, and whose invitation no outbox row holds, creates it
        // again, which adopts the event and owes the invitation anew.
        let written = match &made {
            Some((event, false)) => {
                backend
                    .update_event(&event.calendar, &event.id, &input.as_patch())
                    .await
            }
            _ => backend.create_event(&calendar, &input, &tx).await,
        };
        // Mailed before the cache holds the event, and before a failure of
        // the backend after its write is passed on: a retry that finds the
        // event there, or adopts the resource, finds the invitation's
        // outbox row.
        let mailed = mail_owed(&account, &backend, &email).await;
        let written = written?;
        let lock = crate::calendar_sync::account_lock(&account.name);
        let _held = lock.lock().await;
        let event = match written {
            Written::Event(event) => {
                cache::upsert_event(&store, &account.name, &event)?;
                *event
            }
            Written::Series(series) => {
                // A retry that patched the series may have dropped some of
                // its occurrences, which the delta never names: the sync
                // after it is a baseline of the calendar, as after a series
                // update.
                if let Some((master, _)) = &made {
                    cache::forget_sync_state(&store, &account.name, &master.calendar)?;
                }
                cache::upsert_series(&store, &account.name, &series)?;
                written_master(&series)?
            }
        };
        if let Err(e) =
            crate::calendar_sync::sync_account(&store, &backend, &account.name, Utc::now()).await
        {
            warn!(
                "[calendar] {}: the sync after a new event failed: {e}",
                account.name
            );
        }
        Ok(Some((event, mailed)))
    })
    .await;
    match created {
        // Cancelled at the commit point: nothing was sent, and the registry
        // has already settled the operation.
        Ok(Ok(None)) => {}
        Ok(Ok(Some((event, mailed)))) => {
            handle.announce(calendar_changed(&name));
            if let Some(contacts) = mailed.contacts {
                handle.announce(super::contact::contact_changed(&name, contacts));
            }
            // Who took the invitation mp mailed for a server that does not
            // schedule, else every attendee, whom the server invites.
            let invited = mailed.told().map_or_else(
                || event.attendees.iter().map(|a| a.email.clone()).collect(),
                <[String]>::to_vec,
            );
            let unreached = mailed.unreached();
            let wired = Sourced {
                event,
                source: None,
                cancelled_instances: Vec::new(),
            }
            .to_wire();
            match wired {
                Ok(event) => settle(
                    &handle,
                    EventWriteResult {
                        account: name,
                        event,
                        transaction_id,
                        invited,
                        refused: unreached.refused,
                        queued: unreached.queued,
                        parked: unreached.parked,
                    },
                ),
                Err(e) => handle.fail(DomainError::internal(format!("{e:#}"))),
            }
        }
        Ok(Err(e)) => handle.fail(DomainError::from(backend_error(&name, e))),
        Err(e) => handle.fail(DomainError::internal(format!("{e:#}"))),
    }
}

/// An iMIP reply, built from the invitation's own payload and submitted
/// durably.
async fn reply(work: RsvpWork, handle: OperationHandle) {
    let RsvpWork {
        account,
        selector,
        rsvp,
        response,
        comment,
        ics,
        request_message_id,
        secrets,
        shape,
    } = work;
    super::send::user_started_send(&account);
    if let Err(e) = super::open_secrets(&account.name, secrets) {
        return handle.fail(DomainError::from(e));
    }
    let name = account.name.clone();
    let token = handle.token.clone();
    let method = match shape {
        ReplyShape::Rsvp => "calendar.rsvp",
        ReplyShape::Event { .. } => "event.respond",
    };
    let body_comment = comment.clone();
    let sent = off_thread("the RSVP", move || async move {
        submit(
            &account,
            &ics,
            &request_message_id,
            rsvp,
            body_comment.as_deref(),
            method,
            &token,
        )
        .await
    })
    .await
    .and_then(|inner| inner);
    match sent {
        // Cancelled at the commit point: nothing went out, and the registry
        // has already settled the operation.
        Ok(None) => {}
        Ok(Some(outcome)) => {
            if let Some(contacts) = outcome.contacts {
                handle.announce(super::contact::contact_changed(&name, contacts));
            }
            // Whether the reply reached the organizer, waits in the outbox
            // for them, is parked there or was refused.
            let reached = Reached::verdicts(&outcome.send_result, outcome.outbox_state);
            match shape {
                ReplyShape::Rsvp => {
                    let mut settled = json!({
                        "account": name,
                        "selector": selector,
                        "response": response,
                        "subject": outcome.subject,
                        "organizer": outcome.organizer,
                        "message_id": outcome.message_id.unwrap_or_default(),
                        "delivered": outcome.send_result.any_succeeded(),
                    });
                    for (key, unreached) in [
                        ("refused", &reached.refused),
                        ("queued", &reached.queued),
                        ("parked", &reached.parked),
                    ] {
                        if !unreached.is_empty() {
                            settled[key] = json!(unreached);
                        }
                    }
                    handle.succeed(settled)
                }
                ReplyShape::Event { event } => {
                    handle.announce(calendar_changed(&name));
                    settle(
                        &handle,
                        EventRespondResult {
                            account: name,
                            event,
                            response,
                            comment,
                            send_response: true,
                            via: "imip".into(),
                            delivered: outcome.send_result.any_succeeded(),
                            proposed_time: None,
                            refused: reached.refused,
                            queued: reached.queued,
                            parked: reached.parked,
                        },
                    );
                }
            }
        }
        Err(e) => handle.fail(DomainError::internal(format!("{e:#}"))),
    }
}

/// An organizer's update or cancellation of an invitation mail: its first
/// message, the change itself, submitted durably and judging the
/// operation, then, unless that one can reach no attendee at all, the
/// cancellation of the attendees an update drops.
async fn imip_change(work: ImipChangeWork, handle: OperationHandle) {
    let ImipChangeWork {
        account,
        method,
        named,
        row_id,
        planned,
        scope,
        messages,
        update,
        nobody_invited,
        email,
        secrets,
    } = work;
    if nobody_invited {
        let filing = ImipFiling {
            account,
            method,
            named,
            row_id,
            planned,
            scope,
            messages,
            email,
        };
        return imip_file_unsent(filing, handle).await;
    }
    super::send::user_started_send(&account);
    if let Err(e) = super::open_secrets(&account.name, secrets) {
        return handle.fail(DomainError::from(e));
    }
    let name = account.name.clone();
    let token = handle.token.clone();
    let sent = off_thread("the invitation change", move || async move {
        // The plan checked the outbox, and the first message is enqueued
        // only now, so a second change of the account planned in between
        // would go out on the same version at the same `SEQUENCE`. One
        // change of the account's invitations at a time, each checking
        // again under the lock that nothing was enqueued or filed since its
        // plan; the lock is the one calendar writes hold.
        let lock = crate::calendar_sync::account_lock(&account.name);
        let _held = lock.lock().await;
        still_as_planned(&account, row_id, &planned)?;
        let Some(sent) = send_itip(&account, &messages, &email, method, &token).await? else {
            return Ok(None);
        };
        let event = match &update {
            Some(version) if !sent.change.told.is_empty() => {
                Some(sent_version(&account, row_id, version)?)
            }
            _ => None,
        };
        Ok(Some((sent, event)))
    })
    .await
    .and_then(|inner| inner);
    match sent {
        // Cancelled at the commit point: nothing went out, and the registry
        // has already settled the operation.
        Ok(None) => {}
        Ok(Some((sent, event))) => {
            if let Some(contacts) = sent.contacts {
                handle.announce(super::contact::contact_changed(&name, contacts));
            }
            handle.announce(calendar_changed(&name));
            if sent.change.told.is_empty() {
                return handle.fail(DomainError::internal(unreached(&name, &sent)));
            }
            let ItipSent {
                change, dropped, ..
            } = sent;
            // Each recipient a message did not reach yet under what became
            // of it: refused for good, waiting in the outbox, or parked.
            let Reached {
                told: notified,
                mut refused,
                mut queued,
                mut parked,
            } = change;
            refused.extend(dropped.refused);
            queued.extend(dropped.queued);
            parked.extend(dropped.parked);
            match event {
                Some(event) => settle(
                    &handle,
                    EventUpdateResult {
                        account: name,
                        event,
                        scope: None,
                        refused,
                        queued,
                        parked,
                    },
                ),
                None => settle(
                    &handle,
                    EventCancelResult {
                        account: name,
                        event: named,
                        notified,
                        scope,
                        refused,
                        queued,
                        parked,
                        nobody_invited: false,
                    },
                ),
            }
        }
        Err(e) => handle.fail(DomainError::internal(format!("{e:#}"))),
    }
}

/// What [`imip_file_unsent`] files: the cancellation of an invitation that
/// names nobody but its organizer, as [`ImipChangeWork`] planned it.
struct ImipFiling {
    account: AccountConfig,
    method: &'static str,
    named: String,
    row_id: i64,
    planned: Planned,
    scope: Option<String>,
    messages: Vec<crate::invite::ItipMessage>,
    email: crate::config::EmailSettings,
}

/// The cancellation of an invitation that names nobody but its organizer
/// (PERSO-389): nobody to tell, so nothing is submitted and no SMTP
/// password is needed. Its copy is filed in Sent instead, locally at once,
/// in the server's Sent folder by the outbox's drain unless the account
/// says `save_to_sent = "never"`, and kept by an outbox row until then or,
/// with `never`, for good ([`crate::send::file_without_sending`]); that
/// copy is what marks the event cancelled on the organizer's agenda, as a
/// sent cancellation's copy does, through a sync pass, a restart and a
/// store rebuild. A Graph account is refused before this ([`organised`]).
/// Taken under the account's calendar lock and past the commit point, as
/// [`imip_change`] sends.
async fn imip_file_unsent(filing: ImipFiling, handle: OperationHandle) {
    let ImipFiling {
        account,
        method,
        named,
        row_id,
        planned,
        scope,
        messages,
        email,
    } = filing;
    let name = account.name.clone();
    let token = handle.token.clone();
    let filed = off_thread("the invitation cancellation", move || async move {
        let lock = crate::calendar_sync::account_lock(&account.name);
        let _held = lock.lock().await;
        still_as_planned(&account, row_id, &planned)?;
        let [message] = messages.as_slice() else {
            anyhow::bail!("a cancellation to nobody built {} messages", messages.len());
        };
        let built =
            crate::invite::itip_built(&account, &account.default_from, &email, None, message)?;
        if !commit_point(method, &token).await {
            return Ok(false);
        }
        crate::send::file_without_sending(&account, &built).await?;
        Ok(true)
    })
    .await
    .and_then(|inner| inner);
    match filed {
        // Cancelled at the commit point: nothing was filed, and the
        // registry has already settled the operation.
        Ok(false) => {}
        Ok(true) => {
            handle.announce(calendar_changed(&name));
            settle(
                &handle,
                EventCancelResult {
                    account: name,
                    event: named,
                    notified: Vec::new(),
                    scope,
                    refused: Vec::new(),
                    queued: Vec::new(),
                    parked: Vec::new(),
                    nobody_invited: true,
                },
            );
        }
        Err(e) => handle.fail(DomainError::internal(format!("{e:#}"))),
    }
}

/// The failure of an organizer's change no attendee accepted yet: one
/// that goes nowhere, naming the addresses the server refused and why, or
/// one the outbox still holds, saying so, apart from the recipients the
/// server refused for good, which no later pass reaches, and what became
/// of the cancellation of the attendees it drops.
fn unreached(name: &str, sent: &ItipSent) -> String {
    let listed = |list: &[RecipientOutcome]| {
        list.iter()
            .map(|recipient| match recipient.error.as_deref() {
                Some(error) => format!("{} ({error})", recipient.address),
                None => recipient.address.clone(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let for_good = &sent.change.refused;
    let waiting: Vec<RecipientOutcome> = sent
        .change
        .queued
        .iter()
        .chain(&sent.change.parked)
        .cloned()
        .collect();
    let held = |lead: &str, detail: &Option<String>| match (waiting.is_empty(), detail) {
        (false, _) => format!(": the server {lead} {}", listed(&waiting)),
        (true, Some(detail)) => format!(": {detail}"),
        (true, None) => String::new(),
    };
    let lost = if for_good.is_empty() {
        String::new()
    } else {
        format!(
            "; the server refused it for good for {}, who will not get it",
            listed(for_good)
        )
    };
    let mut told = Vec::new();
    let dropped = &sent.dropped;
    if !dropped.told.is_empty() {
        told.push(format!("told {}", dropped.told.join(", ")));
    }
    if !dropped.refused.is_empty() {
        told.push(format!("was not taken for {}", listed(&dropped.refused)));
    }
    if !dropped.queued.is_empty() {
        told.push(format!(
            "waits in the outbox for {}",
            listed(&dropped.queued)
        ));
    }
    if !dropped.parked.is_empty() {
        told.push(format!(
            "is parked in the outbox for {}, which mp does not send again on its own",
            listed(&dropped.parked)
        ));
    }
    let dropped = if told.is_empty() {
        String::new()
    } else {
        format!(
            "; the cancellation to the attendees it drops {}",
            told.join(" and ")
        )
    };
    match &sent.reach {
        Reach::Queued(detail) => format!(
            "No attendee has the message yet{}; it waits in the outbox and goes out on its \
             own, so do not send the change again{lost}{dropped}; mp outbox list -A {name} \
             shows it",
            held("did not take it for", detail)
        ),
        Reach::Unsent { detail, row } => format!(
            "No attendee has the message{}; it never reached the server, so nothing was sent, \
             and mp does not send it again on its own{lost}{dropped}; {}",
            match (waiting.is_empty(), detail) {
                (false, _) => format!(": not sent to {}", listed(&waiting)),
                (true, Some(detail)) => format!(": {detail}"),
                (true, None) => String::new(),
            },
            match row {
                Some(id) => format!(
                    "mp outbox retry -A {name} {id} sends it, and mp outbox list -A {name} shows it"
                ),
                None => format!(
                    "find its row with mp outbox list -A {name}, then mp outbox retry -A {name} \
                     <id> sends it"
                ),
            }
        ),
        Reach::Unconfirmed(detail) => format!(
            "No attendee is known to have the message{}; the server gave no verdict for some, \
             who may have it, and mp does not send it again on its own{lost}{dropped}; mp \
             outbox list -A {name} shows it",
            held("did not confirm it for", detail)
        ),
        Reach::Delivered | Reach::Nowhere => format!(
            "No attendee accepted the message{}; nothing else was sent, and mp outbox list \
             -A {name} shows it",
            if sent.change.unreached().is_empty() {
                String::new()
            } else {
                format!(": the server refused {}", listed(&sent.change.unreached()))
            }
        ),
    }
}

/// Where the first message of an organizer's change, the change itself,
/// stands once submitted.
enum Reach {
    /// An attendee accepted it.
    Delivered,
    /// No attendee accepted it and none will: every recipient refused it
    /// for good, or it holds no outbox row a later pass could submit.
    Nowhere,
    /// No attendee has it yet, and the outbox submits it again on a later
    /// pass: the server deferred its recipients, the transport failed
    /// before any could take it, with the error it gave, or it never
    /// reached the server, which the drains retry for a day (PERSO-330).
    Queued(Option<String>),
    /// The server gave no verdict for a recipient, who may hold it: the
    /// outbox keeps the row for a human and never submits it again on its
    /// own, with the error the transport gave. A recipient the transport
    /// never reached beside it does not change that.
    Unconfirmed(Option<String>),
    /// The transport never reached the server for any recipient left (the
    /// lookup, the connect or the TLS handshake failed), so nothing was
    /// sent, and the outbox parked the row for a human as for
    /// [`Reach::Unconfirmed`], its day of retries over, and nobody holds it
    /// (PERSO-330). A change is sent the moment it is queued, so only a row
    /// queued a day before could end here.
    Unsent {
        /// The error the transport gave.
        detail: Option<String>,
        /// The outbox row, which `mp outbox retry` names.
        row: Option<i64>,
    },
}

impl Reach {
    /// Where a submission that came back with its verdicts left the change.
    fn of(report: &crate::send::SendReport) -> Self {
        let results = &report.send_result.results;
        if results.iter().any(|result| result.success) {
            Reach::Delivered
        } else if results
            .iter()
            .any(|result| result.verdict == crate::send::RecipientVerdict::Unknown)
        {
            Reach::Unconfirmed(None)
        } else if report.state == Some(crate::outbox::OutboxState::Failed)
            && results
                .iter()
                .any(|result| result.verdict == crate::send::RecipientVerdict::Unreached)
        {
            Reach::Unsent {
                detail: None,
                row: report.row_id,
            }
        } else if report.state == Some(crate::outbox::OutboxState::PendingSend) {
            Reach::Queued(None)
        } else {
            Reach::Nowhere
        }
    }

    /// Where a submission that failed with `error` left the change `built`,
    /// read from its outbox row; `None` when it has none, so it goes
    /// nowhere.
    fn after(
        account: &AccountConfig,
        built: &crate::send::BuiltMessage,
        error: &anyhow::Error,
    ) -> Option<Self> {
        let pending = still_pending(account, built)?;
        let detail = Some(format!("{error:#}"));
        Some(if pending {
            Reach::Queued(detail)
        } else {
            Reach::Unconfirmed(detail)
        })
    }
}

/// Whether the outbox row that queued `built` waits for a later pass, still
/// pending and never handed to the server, `false` when it is parked for a
/// human; `None` when `built` has no row.
fn still_pending(account: &AccountConfig, built: &crate::send::BuiltMessage) -> Option<bool> {
    let store = Store::open(crate::config::store_path(&account.name)).ok()?;
    let row =
        crate::outbox::load_by_message_id(&store, &account.name, &built.message_id).ok()??;
    Some(
        row.state == crate::outbox::OutboxState::PendingSend && row.submission_started_at.is_none(),
    )
}

/// What messages of an organizer's change did, recipient by recipient, as
/// `EventUpdateResult` and `EventCancelResult` name them.
#[derive(Default)]
struct Reached {
    /// The addresses that accepted it.
    told: Vec<String>,
    /// The recipients it will never reach, with why: the server refused
    /// them for good (a 5xx), or no outbox row holds it for a later attempt.
    refused: Vec<RecipientOutcome>,
    /// The recipients it has not reached yet, with why: the server deferred
    /// them, the transport failed before any took it, or it never reached
    /// the server for them (`nothing_sent`, retried for a day, PERSO-330),
    /// and its outbox row goes out to them on a later pass.
    queued: Vec<RecipientOutcome>,
    /// The recipients its outbox row is parked for, with why: a recipient
    /// got no verdict and may hold it, or the transport never reached the
    /// server for it and nothing was sent (`nothing_sent`, PERSO-330), so
    /// the row waits for a human (`mp outbox retry` or `discard`) and is
    /// never sent again on its own.
    parked: Vec<RecipientOutcome>,
}

impl Reached {
    /// What a submission that came back with its verdicts did: a refusal
    /// for good is `refused`, and every other recipient not reached waits
    /// on its row, `queued` while it is pending and `parked` once it is
    /// failed; with no row at all, nothing will try them again.
    fn of(report: &crate::send::SendReport) -> Self {
        Reached::verdicts(&report.send_result, report.state)
    }

    /// What a submission whose recipients came back with `result` did, its
    /// outbox row in `state` (`None` with no row), as [`Reached::of`] reads
    /// it.
    fn verdicts(
        result: &crate::send::SendResult,
        state: Option<crate::outbox::OutboxState>,
    ) -> Self {
        use crate::outbox::OutboxState;
        let mut reached = Reached::default();
        for result in &result.results {
            if result.success {
                reached.told.push(result.address.clone());
                continue;
            }
            let outcome = unreached_outcome(result);
            match (result.verdict, state) {
                (crate::send::RecipientVerdict::Rejected, _) | (_, None) => {
                    reached.refused.push(outcome)
                }
                (_, Some(OutboxState::PendingSend)) => reached.queued.push(outcome),
                (_, Some(_)) => reached.parked.push(outcome),
            }
        }
        reached
    }

    /// What a submission of `message` that failed with `error` did, read
    /// from the outbox row of `built` as [`Reach::after`] reads the
    /// change's: every recipient `queued` when the row is still pending,
    /// `parked` when it is not, and `refused` when there is none.
    fn after(
        account: &AccountConfig,
        message: &crate::invite::ItipMessage,
        built: &crate::send::BuiltMessage,
        error: &anyhow::Error,
    ) -> Self {
        let recipients = recipients_of(message, error);
        match still_pending(account, built) {
            Some(true) => Reached {
                queued: recipients,
                ..Reached::default()
            },
            Some(false) => Reached {
                parked: recipients,
                ..Reached::default()
            },
            None => Reached {
                refused: recipients,
                ..Reached::default()
            },
        }
    }

    /// Every recipient it did not reach, refused, queued or parked.
    fn unreached(&self) -> Vec<RecipientOutcome> {
        self.refused
            .iter()
            .chain(&self.queued)
            .chain(&self.parked)
            .cloned()
            .collect()
    }

    /// Adds what another message did.
    fn extend(&mut self, other: Reached) {
        self.told.extend(other.told);
        self.refused.extend(other.refused);
        self.queued.extend(other.queued);
        self.parked.extend(other.parked);
    }
}

/// The addresses `message` goes to.
fn addresses_of(message: &crate::invite::ItipMessage) -> Vec<String> {
    message
        .to
        .iter()
        .flat_map(|to| to.split(','))
        .map(str::trim)
        .filter(|address| !address.is_empty())
        .map(str::to_string)
        .collect()
}

/// Every recipient of `message` as one it did not reach for `error`.
fn recipients_of(
    message: &crate::invite::ItipMessage,
    error: &anyhow::Error,
) -> Vec<RecipientOutcome> {
    addresses_of(message)
        .into_iter()
        .map(|address| RecipientOutcome {
            address,
            role: "To".to_string(),
            delivered: false,
            error: Some(format!("{error:#}")),
            nothing_sent: false,
        })
        .collect()
}

/// What the messages of one organizer's change did.
struct ItipSent {
    /// What the first message, the change itself, did.
    change: Reached,
    /// Where the change itself stands.
    reach: Reach,
    /// What the cancellation of the attendees an update drops did.
    dropped: Reached,
    /// How many contacts the index holds once the recipients were counted.
    contacts: Option<usize>,
}

/// The messages of one organizer's change, built and submitted through the
/// durable outbox in order, or `None` when the token was shut before the
/// first submission.
///
/// The first message is the change, which the operation is judged on; the
/// rest (an update's cancellation of the attendees it drops) go unless the
/// change can reach nobody, refused for good by every recipient or failed
/// with no outbox row left to retry, so a change nobody will receive
/// cancels nobody. A change the outbox still holds (a deferred recipient,
/// a transport that failed before any took it, a recipient with no
/// verdict) reaches its attendees later or already did, so the dropped
/// ones are told now: the update's own copy is filed in Sent only once it
/// goes out, and nothing would tell them afterwards. On the organizer's
/// agenda the cancellation, filed first, carries the uninvitation mark
/// ([`crate::invite::build_uninvite_ics`]), which the agenda reads as the
/// end of the meeting for those it names and never as the meeting's end
/// ([`crate::reconcile`]), even when the update replaces every attendee
/// and the cancellation names all those of the version it still holds.
/// Until the queued update goes out and its copy is filed, the agenda
/// holds the version before it and [`crate::reconcile::next_sequence`]
/// does not count its `SEQUENCE`, so no change of the invitation is taken
/// meanwhile: [`organised`] refuses one while the outbox holds a row of the
/// `UID` with no final verdict ([`crate::invite::unsettled_change`]), and
/// the next change is built on the filed version, above every `SEQUENCE`
/// sent. A later message the transport could not take at all leaves its
/// recipients queued, parked or refused with the reason, as its outbox row
/// holds them ([`Reached::after`]).
async fn send_itip(
    account: &AccountConfig,
    messages: &[crate::invite::ItipMessage],
    email: &crate::config::EmailSettings,
    method: &str,
    token: &CancelToken,
) -> anyhow::Result<Option<ItipSent>> {
    let smtp = crate::config::SmtpConfig::load(account)?;
    // No signature: a change carries the invitation, and the first one's
    // body was the user's to sign.
    let built = messages
        .iter()
        .map(|message| crate::invite::itip_built(account, &smtp.default_from, email, None, message))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let Some((change, rest)) = built.split_first() else {
        anyhow::bail!("an invitation change built no message");
    };
    if !commit_point(method, token).await {
        return Ok(None);
    }
    let (change_reached, reach) = match crate::send::send_durably(change, account, &smtp).await {
        Ok(report) => (Reached::of(&report), Reach::of(&report)),
        Err(e) => match Reach::after(account, change, &e) {
            Some(reach) => (Reached::default(), reach),
            None => return Err(e),
        },
    };
    let mut dropped = Reached::default();
    if !matches!(reach, Reach::Nowhere) {
        for (message, follow) in messages.iter().skip(1).zip(rest) {
            dropped.extend(
                match crate::send::send_durably(follow, account, &smtp).await {
                    Ok(report) => Reached::of(&report),
                    Err(e) => Reached::after(account, message, follow, &e),
                },
            );
        }
    }
    let contacts = if change_reached.told.is_empty() && dropped.told.is_empty() {
        None
    } else {
        crate::contacts::hooks::bump_owed_sends(account)
    };
    Ok(Some(ItipSent {
        change: change_reached,
        reach,
        dropped,
        contacts,
    }))
}

/// What mp mailed for a write to a CalDAV server that does not schedule
/// (PERSO-348), the messages it owed ([`OwedItip`]).
#[derive(Default)]
struct Mailed {
    /// Whether mp mails what the backend's writes owe, as its server
    /// leaves scheduling to the client: who was told is then who took the
    /// messages, nobody for a write that owed none. Otherwise the server
    /// told whoever it tells.
    by_mp: bool,
    /// What the message about the change itself did, the invitation, the
    /// update, the cancellation or the reply.
    change: Reached,
    /// What the cancellation to the attendees the change drops did.
    dropped: Reached,
    /// How many contacts the index holds once the recipients were counted.
    contacts: Option<usize>,
}

impl Mailed {
    /// The addresses the message about the change took, when mp mails
    /// for the server; `None` when the server tells them itself.
    fn told(&self) -> Option<&[String]> {
        self.by_mp.then_some(self.change.told.as_slice())
    }

    /// Every recipient the messages did not reach, refused, queued or
    /// parked, as the results name them.
    fn unreached(&self) -> Reached {
        let mut all = Reached::default();
        for reached in [&self.change, &self.dropped] {
            all.refused.extend(reached.refused.iter().cloned());
            all.queued.extend(reached.queued.iter().cloned());
            all.parked.extend(reached.parked.iter().cloned());
        }
        all
    }
}

/// Mail what a write of `backend` owes and its server did not send
/// ([`OwedItip`]), each message through the account's SMTP and the durable
/// outbox, once the write is on the server: past the operation's commit
/// point, so a cancel does not stop it, and judged recipient by recipient,
/// never failing the write the server holds. A message owed under a key
/// goes out once: a retry finds the outbox row the first try left
/// ([`already_mailed`]).
async fn mail_owed(
    account: &AccountConfig,
    backend: &AccountBackend,
    email: &crate::config::EmailSettings,
) -> Mailed {
    let owed = backend.take_owed();
    let mut mailed = Mailed {
        by_mp: !owed.is_empty() || matches!(backend.leaves_scheduling().await, Ok(true)),
        ..Mailed::default()
    };
    if owed.is_empty() {
        return mailed;
    }
    super::send::user_started_send(account);
    let smtp = crate::config::SmtpConfig::load(account);
    for owed in owed {
        let reached = match &smtp {
            Ok(smtp) => mail_one(account, smtp, email, &owed).await,
            Err(e) => Reached {
                refused: recipients_of(&owed.message, e),
                ..Reached::default()
            },
        };
        if owed.dropped {
            mailed.dropped.extend(reached);
        } else {
            mailed.change.extend(reached);
        }
    }
    let told = !mailed.change.told.is_empty() || !mailed.dropped.told.is_empty();
    if told {
        mailed.contacts = crate::contacts::hooks::bump_owed_sends(account);
    }
    mailed
}

/// One owed message, built and submitted durably, or what became of it
/// when a first try under its key sent it already.
async fn mail_one(
    account: &AccountConfig,
    smtp: &crate::config::SmtpConfig,
    email: &crate::config::EmailSettings,
    owed: &OwedItip,
) -> Reached {
    // No signature, as for an invitation mail's change.
    let mut built =
        match crate::invite::itip_built(account, &smtp.default_from, email, None, &owed.message) {
            Ok(built) => built,
            Err(e) => {
                return Reached {
                    refused: recipients_of(&owed.message, &e),
                    ..Reached::default()
                }
            }
        };
    if let Some(key) = &owed.once {
        if let Some(reached) = already_mailed(account, key, &owed.message) {
            return reached;
        }
        built.draft_key = Some(key.clone());
    }
    match crate::send::send_durably(&built, account, smtp).await {
        Ok(report) => Reached::of(&report),
        Err(e) => Reached::after(account, &owed.message, &built, &e),
    }
}

/// What became of `message`, owed under `key`, when a first try sent it,
/// read from the outbox row it left ([`row_reached`]); `None` when no row
/// holds it, or the one that does failed with proof that nothing went out,
/// so it is sent now.
fn already_mailed(
    account: &AccountConfig,
    key: &str,
    message: &crate::invite::ItipMessage,
) -> Option<Reached> {
    let store = Store::open(crate::config::store_path(&account.name)).ok()?;
    let row = crate::outbox::newest_for_draft(&store, &account.name, key).ok()??;
    row_reached(&row, &addresses_of(message))
}

/// What the create `tx` a first try made did with its invitation, for a
/// retry that finds the event in the cache: on a server that schedules,
/// the server invited every attendee; on one that leaves it to mp, the
/// outbox row the invitation left under its key ([`row_reached`]). `None`
/// when no row holds it, or the one that does failed with proof that
/// nothing went out: the retry then creates the event again, which adopts
/// it and owes the invitation anew.
async fn invitation_made(
    store: &Store,
    account: &AccountConfig,
    backend: &AccountBackend,
    tx: &str,
) -> Result<Option<Mailed>, CalendarBackendError> {
    if !backend.leaves_scheduling().await? {
        return Ok(Some(Mailed::default()));
    }
    let key = crate::calendar_backend::invitation_key(tx);
    let Some(row) = crate::outbox::newest_for_draft(store, &account.name, &key)? else {
        return Ok(None);
    };
    Ok(row_reached(&row, &[]).map(|change| Mailed {
        by_mp: true,
        change,
        ..Mailed::default()
    }))
}

/// What the outbox row of a message a first try sent did, recipient by
/// recipient, as its envelope records them: a recipient it delivered to
/// was told and one the server refused for good is `refused` with the
/// server's reason; any other is told once the row went out, `queued`
/// while it waits to send and `parked` once it waits for a human, who may
/// find it delivered. `recipients` stand in for an envelope the row no
/// longer reads. `None` for a row that failed with proof that nothing went
/// out, which is sent again.
fn row_reached(row: &crate::outbox::OutboxRow, recipients: &[String]) -> Option<Reached> {
    use crate::outbox::OutboxState;
    if row.state == OutboxState::Failed && row.submission_started_at.is_none() {
        return None;
    }
    let envelope = row.envelope.clone().unwrap_or_default();
    let listed: Vec<(String, String)> = if envelope.recipients.is_empty() {
        recipients
            .iter()
            .map(|address| (address.clone(), "To".to_string()))
            .collect()
    } else {
        envelope
            .recipients
            .iter()
            .map(|(address, role)| (address.clone(), role.to_string()))
            .collect()
    };
    let mut reached = Reached::default();
    for (address, role) in listed {
        let outcome = |error: String| RecipientOutcome {
            address: address.clone(),
            role: role.clone(),
            delivered: false,
            error: Some(error),
            nothing_sent: envelope.is_unsent(&address),
        };
        if envelope.is_delivered(&address) {
            reached.told.push(address);
        } else if let Some((_, reason)) = envelope
            .rejected
            .iter()
            .find(|(refused, _)| refused.trim().eq_ignore_ascii_case(address.trim()))
        {
            reached.refused.push(outcome(reason.clone()));
        } else {
            match row.state {
                OutboxState::Done | OutboxState::SentPendingAppend => reached.told.push(address),
                OutboxState::PendingSend => reached.queued.push(outcome(format!(
                    "a first try queued it as outbox row {}, which sends it",
                    row.id
                ))),
                OutboxState::Failed => reached.parked.push(outcome(format!(
                    "a first try's send of it, outbox row {}, is parked: mp outbox retry {} \
                     sends it again",
                    row.id, row.id
                ))),
            }
        }
    }
    Some(reached)
}

/// One recipient a submission did not reach, with the reason the server
/// gave, as `send.invite` names them.
fn unreached_outcome(result: &crate::send::RecipientResult) -> RecipientOutcome {
    RecipientOutcome {
        address: result.address.clone(),
        role: result.role.to_string(),
        delivered: false,
        error: result.error.clone(),
        nothing_sent: result.verdict == crate::send::RecipientVerdict::Unreached,
    }
}

/// The new version an update sent, as the agenda shows it: its sent copy's
/// row once the outbox filed it, else the version itself on the old row.
fn sent_version(
    account: &AccountConfig,
    old_row: i64,
    version: &SentVersion,
) -> anyhow::Result<CalendarEvent> {
    let zone = local_zone();
    let store = Store::open(crate::config::store_path(&account.name))?;
    let filed = crate::calendar_view::imip_events(&store, account, zone)
        .into_iter()
        .find(|sourced| {
            sourced.event.uid == version.uid
                && sourced.event.recurrence_id.is_none()
                && sourced.source.as_ref().is_some_and(|s| s.row_id != old_row)
        });
    let sourced = match filed {
        Some(sourced) => sourced,
        None => crate::calendar_view::organised_from_ics(
            version.ics.as_bytes(),
            old_row,
            &version.summary,
            &account.name,
            zone,
        )
        .ok_or_else(|| anyhow::anyhow!("the update's own VEVENT has no start"))?,
    };
    sourced.to_wire()
}

/// Settle `handle` with `result`, serialised.
fn settle<T: serde::Serialize>(handle: &OperationHandle, result: T) {
    match serde_json::to_value(result) {
        Ok(value) => handle.succeed(value),
        Err(e) => handle.fail(DomainError::internal(format!(
            "serialising an operation's result: {e}"
        ))),
    }
}

/// One reply, built from the invitation's own payload and submitted durably,
/// or `None` when the token was shut before the submission.
async fn submit(
    account: &AccountConfig,
    ics: &[u8],
    request_message_id: &str,
    rsvp: Rsvp,
    comment: Option<&str>,
    method: &str,
    token: &CancelToken,
) -> anyhow::Result<Option<crate::send::RsvpOutcome>> {
    let smtp = crate::config::SmtpConfig::load(account)?;
    let prepared = crate::send::prepare_rsvp(
        ics,
        &account.default_from,
        rsvp,
        comment,
        request_message_id,
    )?;
    if !commit_point(method, token).await {
        return Ok(None);
    }
    prepared.submit(account, &smtp).await.map(Some)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn open_store(name: &str) -> Result<Store, RpcError> {
    Store::open(crate::config::store_path(name)).map_err(|e| server_error(name, &e))
}

/// The configured accounts with a store to read, in configuration order.
fn ready_accounts(accounts: &[AccountConfig]) -> Vec<&AccountConfig> {
    accounts
        .iter()
        .filter(|account| super::account::ready_account(accounts, &account.name).is_ok())
        .collect()
}

fn instant_param(name: &str, raw: &str) -> Result<DateTime<Utc>, RpcError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|instant| instant.with_timezone(&Utc))
        .map_err(|e| invalid_params(format!("{name} is an RFC 3339 time with an offset: {e}")))
}

fn rfc3339(instant: DateTime<Utc>) -> String {
    instant.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn wire(events: &[Sourced]) -> Result<Vec<CalendarEvent>, RpcError> {
    events
        .iter()
        .map(|sourced| sourced.to_wire().map_err(|e| internal(format!("{e:#}"))))
        .collect()
}

fn to_value<T: serde::Serialize>(value: &T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|e| internal(format!("serialising an answer: {e}")))
}

#[cfg(test)]
mod tests {
    /// `calendar.list` reads every store through the runtime's read pool:
    /// once warm, a call opens no store and prepares no statement.
    #[test]
    fn calendar_list_borrows_the_pool_and_prepares_nothing() {
        let _alice = super::super::pooled::alice();
        let accounts = vec![AccountConfig {
            name: "alice".to_string(),
            ..Default::default()
        }];
        let counts = super::super::pooled::second_run(|| {
            list(&serde_json::json!({"account": "alice"}), &accounts).unwrap()
        });
        assert_eq!(counts, (0, 0), "(opens, prepares) of a warm calendar.list");
    }

    /// `calendar.list`, `calendar.view` and `event.get` wait for a busy pool
    /// on the blocking pool: another task of the runtime runs meanwhile, and
    /// the read still answers the busy pool's `-32603`.
    #[test]
    fn the_calendar_reads_wait_for_a_busy_pool_off_the_runtime_thread() {
        use super::super::pooled;
        let reads = [
            ("calendar.list", serde_json::json!({"account": "alice"})),
            (
                "calendar.view",
                serde_json::json!({
                    "accounts": ["alice"],
                    "start": "2026-12-07T00:00:00Z",
                    "end": "2026-12-14T00:00:00Z",
                }),
            ),
            (
                "event.get",
                serde_json::json!({"account": "alice", "event": "event-1"}),
            ),
        ];
        for (name, params) in reads {
            let (ran, answer) = pooled::while_busy(move || async move {
                let method = CalendarQueryMethod {
                    spec: MethodSpec::new(name, MethodKind::Query, 1),
                    config: pooled::config(vec![AccountConfig {
                        name: "alice".to_string(),
                        ..Default::default()
                    }]),
                    canonical: pooled::canonical(),
                };
                method
                    .call(&pooled::ctx(), params, CancelToken::new())
                    .await
                    .map(|_| ())
            });
            assert!(ran, "{name} held the runtime's thread while it waited");
            assert_eq!(
                answer.map_err(|e| e.code()),
                Err(-32603),
                "{name} on a busy pool"
            );
        }
    }

    /// `event.update` and `event.cancel` of an invitation mail's event read
    /// the organizer's copy from the read pool before an operation starts,
    /// and wait for a busy pool on the blocking pool as the reads above do.
    #[test]
    fn an_invitation_change_waits_for_a_busy_pool_off_the_runtime_thread() {
        use super::super::pooled;
        let changes = [
            (
                "event.update",
                serde_json::json!({
                    "account": "alice",
                    "event": "imip:1",
                    "fields": {"summary": "Renamed"},
                }),
            ),
            (
                "event.cancel",
                serde_json::json!({"account": "alice", "event": "imip:1"}),
            ),
        ];
        for (name, params) in changes {
            let (ran, answer) = pooled::while_busy(move || async move {
                let method = CalendarMethod {
                    spec: MethodSpec::new(name, MethodKind::Command, 1),
                    config: pooled::config(vec![AccountConfig {
                        name: "alice".to_string(),
                        ..Default::default()
                    }]),
                    operations: Arc::new(OperationRegistry::new()),
                };
                method
                    .call(&pooled::ctx(), params, CancelToken::new())
                    .await
                    .map(|_| ())
            });
            assert!(ran, "{name} held the runtime's thread while it waited");
            assert_eq!(
                answer.map_err(|e| e.code()),
                Err(-32603),
                "{name} on a busy pool"
            );
        }
    }

    use super::super::super::dispatch::CancelScope;
    use super::super::super::operations::OperationState;
    use super::*;

    /// PERSO-340: an invitation addressed by row, as the TUI's agenda and
    /// `event.respond` of `imip:<row_id>` address it, is named by its own
    /// copy's selector, UID included, when its mailbox holds a second copy of
    /// the Message-ID; the bare selector the reply's answer and refusals
    /// carried names both copies.
    #[test]
    fn an_invitation_row_with_a_twin_is_named_by_its_own_copy() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let raw = b"From: chair@example.org\r\nTo: me@example.org\r\n\
            Subject: Invitation: planning\r\nMessage-ID: <invite@example.org>\r\n\
            Date: Thu, 19 Nov 2026 10:00:00 +0000\r\nContent-Type: text/plain\r\n\r\n\
            Please come.\r\n";
        let email = crate::parse::parse_rfc822_to_fetched_email(raw).unwrap();
        let row_ids = [1, 2].map(|uid| {
            crate::ingest::ingest_twin(
                &store,
                &blobs,
                &crate::ingest::IngestInput {
                    account: "work",
                    mailbox: "inbox",
                    uid,
                    email: &email,
                    raw: Some(raw),
                },
            )
        });
        for (uid, row_id) in [1, 2].into_iter().zip(row_ids) {
            let (row, selector) = row_by_id(&store, "work", row_id).unwrap();
            assert_eq!(row.uid, uid);
            assert_eq!(
                selector.to_string(),
                format!("mp://work/inbox/invite@example.org/{uid}")
            );
        }
    }

    /// A failed change whose recipients ended with `verdicts`, as
    /// [`unreached`] words it.
    fn failed_change(verdicts: &[(&str, crate::send::RecipientVerdict, &str)]) -> String {
        failed_change_of(verdicts, Some(4))
    }

    fn failed_change_of(
        verdicts: &[(&str, crate::send::RecipientVerdict, &str)],
        row_id: Option<i64>,
    ) -> String {
        let report = crate::send::SendReport {
            send_result: crate::send::SendResult {
                results: verdicts
                    .iter()
                    .map(|(address, verdict, error)| crate::send::RecipientResult {
                        address: address.to_string(),
                        role: crate::send::RecipientRole::To,
                        success: false,
                        error: Some(error.to_string()),
                        verdict: *verdict,
                    })
                    .collect(),
            },
            state: Some(crate::outbox::OutboxState::Failed),
            row_id,
        };
        let sent = ItipSent {
            change: Reached::of(&report),
            reach: Reach::of(&report),
            dropped: Reached::default(),
            contacts: None,
        };
        unreached("work", &sent)
    }

    /// PERSO-330: a change refused because an earlier one is parked having
    /// never reached the server says so, not that attendees may have it.
    #[test]
    fn a_change_held_by_a_parked_one_that_was_never_sent_says_so() {
        let refusal = |stage, held| {
            unsettled_refusal(
                "Review",
                "work",
                &crate::invite::UnsettledChange {
                    row_id: 9,
                    stage,
                    retry_until: None,
                    held,
                },
            )
        };
        let unsent = refusal(crate::invite::Unsettled::Unsent, false);
        assert!(
            unsent.contains("it never reached the server, so nothing was sent")
                && unsent.contains("mp outbox retry -A work 9")
                && unsent.contains("mp outbox discard -A work 9"),
            "{unsent}"
        );
        assert!(
            !unsent.contains("no verdict") && !unsent.contains("may have it"),
            "{unsent}"
        );
        // An earlier pass delivered it to some attendees: they hold it.
        let partly = refusal(crate::invite::Unsettled::Unsent, true);
        assert!(
            partly.contains("it reached some attendees and never reached the server for the rest")
                && partly.contains("stays on the agenda")
                && !partly.contains("nothing was sent"),
            "{partly}"
        );
        let unconfirmed = refusal(crate::invite::Unsettled::Unconfirmed, true);
        assert!(
            unconfirmed.contains("the server gave no verdict")
                && unconfirmed.contains("stays on the agenda"),
            "{unconfirmed}"
        );
        // A queued change nobody holds yet keeps no version on a discard.
        let queued = refusal(crate::invite::Unsettled::Queued, false);
        assert!(!queued.contains("stays on the agenda"), "{queued}");
    }

    /// PERSO-330: a change refused because an earlier one is still queued
    /// for the outbox's own retries, having never reached the server, says
    /// that the server could not be reached and until when the outbox
    /// retries it, in the words the outbox listing uses for that time.
    #[test]
    fn a_change_held_by_one_the_outbox_retries_says_the_server_could_not_be_reached() {
        use crate::outbox::{self, SubmitOutcome};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let raw = "From: me@example.com\r\nTo: bob@example.com\r\nSubject: Review\r\n\
             Message-ID: <change@example.com>\r\nMIME-Version: 1.0\r\n\
             Content-Type: text/calendar; method=REQUEST; charset=UTF-8\r\n\r\n\
             BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nMETHOD:REQUEST\r\n\
             BEGIN:VEVENT\r\nUID:review@example.com\r\nSEQUENCE:1\r\n\
             DTSTAMP:20240101T120000Z\r\nDTSTART:20240110T090000Z\r\n\
             ORGANIZER:mailto:me@example.com\r\nATTENDEE:mailto:bob@example.com\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n";
        let id = outbox::enqueue(
            &store,
            &blobs,
            "work",
            None,
            "<change@example.com>",
            raw.as_bytes(),
            &outbox::Envelope {
                from: "me@example.com".into(),
                recipients: vec![("bob@example.com".into(), crate::send::RecipientRole::To)],
                ..Default::default()
            },
        )
        .unwrap();
        outbox::mark_submission_started(&store, id).unwrap();
        let unreached = SubmitOutcome::PerRecipient(outbox::RecipientVerdicts {
            unsent: vec![("bob@example.com".into(), REFUSED.into())],
            ..Default::default()
        });
        outbox::record_submission(&store, &blobs, id, &unreached).unwrap();
        let until = outbox::load(&store, id)
            .unwrap()
            .unwrap()
            .retry_until()
            .expect("the outbox retries it on its own");

        let waiting = crate::invite::unsettled_change(&store, &blobs, "work", "review@example.com")
            .unwrap()
            .expect("the change holds the next one back");
        let refusal = unsettled_refusal("Review", "work", &waiting);

        assert!(
            refusal.contains(&format!(
                "the server could not be reached, and the outbox retries it on its own with a \
                 later sync of work {}, so change Review once it has gone out",
                mp_client::format::retry_until_phrase(until)
            )),
            "{refusal}"
        );
        assert!(
            refusal.contains(&format!("mp outbox discard -A work {id}")),
            "{refusal}"
        );
    }

    const REFUSED: &str =
        "could not connect to smtp.example.com:587: connection refused; nothing was sent";

    /// PERSO-330: a change that never reached the server says so and that
    /// nothing was sent, not that the server gave no verdict, and its
    /// recipients are told the same on the wire.
    #[test]
    fn a_change_that_never_reached_the_server_says_nothing_was_sent() {
        use crate::send::RecipientVerdict::Unreached;
        let text = failed_change(&[("bob@x", Unreached, REFUSED), ("eve@x", Unreached, REFUSED)]);
        assert!(
            text.contains("never reached the server") && text.contains("nothing was sent"),
            "{text}"
        );
        assert!(
            !text.contains("no verdict") && !text.contains("may have it"),
            "{text}"
        );
        assert!(
            text.contains("mp outbox retry -A work 4 sends it"),
            "{text}"
        );
        // With no row id, the way to it: the listing names the id.
        let text = failed_change_of(&[("bob@x", Unreached, REFUSED)], None);
        assert!(
            text.contains("mp outbox list -A work, then mp outbox retry -A work <id>"),
            "{text}"
        );

        let report = crate::send::SendReport {
            send_result: crate::send::SendResult {
                results: vec![crate::send::RecipientResult {
                    address: "bob@x".into(),
                    role: crate::send::RecipientRole::To,
                    success: false,
                    error: Some(REFUSED.into()),
                    verdict: Unreached,
                }],
            },
            state: Some(crate::outbox::OutboxState::Failed),
            row_id: Some(4),
        };
        let parked = Reached::of(&report).parked;
        assert_eq!(parked.len(), 1);
        assert!(parked[0].nothing_sent);
    }

    /// PERSO-330, decided: a change sent while the server was out of reach
    /// stays queued, and the outbox sends it once the connection is back,
    /// so it says so: it waits in the outbox and goes out on its own, never
    /// that it is parked or that mp does not send it again.
    #[test]
    fn a_change_that_never_reached_the_server_waits_in_the_outbox() {
        let report = crate::send::SendReport {
            send_result: crate::send::SendResult {
                results: vec![crate::send::RecipientResult {
                    address: "bob@x".into(),
                    role: crate::send::RecipientRole::To,
                    success: false,
                    error: Some(REFUSED.into()),
                    verdict: crate::send::RecipientVerdict::Unreached,
                }],
            },
            state: Some(crate::outbox::OutboxState::PendingSend),
            row_id: Some(4),
        };
        let sent = ItipSent {
            change: Reached::of(&report),
            reach: Reach::of(&report),
            dropped: Reached::default(),
            contacts: None,
        };
        assert!(matches!(sent.reach, Reach::Queued(_)));
        assert_eq!(sent.change.queued.len(), 1);
        assert!(sent.change.queued[0].nothing_sent);
        assert!(sent.change.parked.is_empty());
        let text = unreached("work", &sent);
        assert!(
            text.contains("it waits in the outbox and goes out on its own"),
            "{text}"
        );
        assert!(!text.contains("does not send it again"), "{text}");
    }

    /// One recipient without a verdict keeps the no-verdict wording, though
    /// another never reached the server.
    #[test]
    fn a_change_with_one_recipient_without_a_verdict_keeps_the_no_verdict_wording() {
        use crate::send::RecipientVerdict::{Unknown, Unreached};
        let text = failed_change(&[
            ("bob@x", Unknown, "connection reset after DATA"),
            ("eve@x", Unreached, REFUSED),
        ]);
        assert!(
            text.contains("the server gave no verdict for some"),
            "{text}"
        );
    }

    /// The array is the family, in method-name order, and both of it are
    /// durable: a reply abandoned mid-submission is the state the outbox parks.
    #[test]
    fn the_family_declares_two_durable_operations_in_name_order() {
        let names: Vec<&str> = CALENDAR_METHOD_SPECS.iter().map(|spec| spec.name).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        for spec in CALENDAR_METHOD_SPECS {
            assert_eq!(spec.kind, MethodKind::Operation, "{}", spec.name);
            assert_eq!(spec.cancel_scope, CancelScope::Durable, "{}", spec.name);
            assert_eq!(spec.since, 1, "{}", spec.name);
        }
    }

    /// The server calendar's arrays are in method-name order, and its
    /// operations are durable: an answer or a write the server took cannot
    /// be recalled.
    #[test]
    fn the_server_calendar_arrays_are_in_name_order() {
        for names in [
            CALENDAR_VIEW_METHOD_SPECS
                .iter()
                .map(|spec| spec.name)
                .collect::<Vec<_>>(),
            EVENT_METHOD_SPECS.iter().map(|spec| spec.name).collect(),
        ] {
            let mut sorted = names.clone();
            sorted.sort_unstable();
            assert_eq!(names, sorted);
        }
        for spec in EVENT_METHOD_SPECS {
            if spec.name == "event.get" {
                assert_eq!(spec.kind, MethodKind::Query);
                continue;
            }
            assert_eq!(spec.kind, MethodKind::Operation, "{}", spec.name);
            assert_eq!(spec.cancel_scope, CancelScope::Durable, "{}", spec.name);
        }
    }

    #[test]
    fn a_response_word_names_one_answer() {
        assert!(matches!(
            parse_response("accept"),
            Ok((Rsvp::Accepted, Response::Accept))
        ));
        assert!(matches!(
            parse_response("decline"),
            Ok((Rsvp::Declined, Response::Decline))
        ));
        assert!(parse_response("maybe").is_err());
    }

    /// PERSO-296: an RSVP, and an answer to an event that goes out as an iMIP
    /// reply, is a send the user started, so it asks the server again about
    /// an SMTP login whose refusal is held, as every other send the user
    /// starts does. Both used to fail at once from the login gate's list.
    ///
    /// The secrets file cannot be read, so the reply fails before it builds
    /// or dials anything: what is pinned is that the hold was lifted first.
    #[tokio::test(flavor = "current_thread")]
    async fn a_reply_the_user_started_asks_again_about_a_refused_smtp_login() {
        use crate::login_gate::{self, Login};
        let dir = tempfile::tempdir().unwrap();
        let config_dir = dir.path().join(".config").join("mailypoppins");
        std::fs::create_dir_all(&config_dir).unwrap();
        std::fs::write(config_dir.join("secrets.enc"), b"not a secrets file").unwrap();
        let _config = crate::config::test_env::ConfigDirOverride::new(dir.path());
        let _data = crate::config::test_env::DataDirOverride::set(dir.path().join("data"));
        let shapes = [
            ("calendar.rsvp", ReplyShape::Rsvp),
            (
                "event.respond",
                ReplyShape::Event {
                    event: "event-1".into(),
                },
            ),
        ];
        for (method, shape) in shapes {
            let mut account = AccountConfig {
                name: format!("held-{}", method.replace('.', "-")),
                default_from: "me@example.com".into(),
                ..Default::default()
            };
            // A login of its own: the gate is one list for the whole process.
            account.smtp.host = format!("smtp.{}.test", account.name);
            account.smtp.username = "me@example.com".into();
            let login = Login::of_send(&account).unwrap();
            login_gate::refuse_for_test(login.clone());
            let registry = OperationRegistry::new();
            let (id, handle) = registry.start(ConnectionId(1), CancelScope::Durable, method);

            reply(
                RsvpWork {
                    account,
                    selector: "held:inbox/1".into(),
                    rsvp: Rsvp::Accepted,
                    response: "accept".into(),
                    comment: None,
                    ics: Vec::new(),
                    request_message_id: String::new(),
                    secrets: crate::secrets::SecretsBackendKind::EncryptedFile,
                    shape,
                },
                handle,
            )
            .await;

            assert!(!login_gate::is_refused(&login), "{method} asked again");
            let status = registry.status(&id).unwrap();
            assert_eq!(status.state, OperationState::Failed, "{method}");
            let error = format!("{:?}", status.error);
            assert!(!error.contains("asked again within the hour"), "{error}");
        }
    }

    #[test]
    fn a_missing_scope_is_the_relogin_prompt() {
        let error = backend_error(
            "evoqs",
            CalendarBackendError::MissingScope {
                scope: "Calendars.ReadWrite".into(),
            },
        );
        assert_eq!(error.code, INTERNAL_ERROR);
        assert_eq!(
            error.message,
            "calendar needs a re-login (mp config oauth2-login -A evoqs)"
        );
        assert_eq!(
            error.data,
            Some(json!({"account": "evoqs", "missing_scopes": ["Calendars.ReadWrite"]}))
        );
    }
}
