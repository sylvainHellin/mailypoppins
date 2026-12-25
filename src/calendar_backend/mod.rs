//! The seam between the calendar engine and a server calendar (PERSO-200,
//! `.agents/plans/calendar.md`, D7).
//!
//! Each backend (Graph in phase 1, EWS in phase 3, CalDAV in phase 4)
//! implements [`CalendarBackend`] over the neutral model of
//! [`crate::calendar_model`], and the engine merges the accounts, dedups and
//! serves the clients without knowing which backend an event came from.
//! [`fake::FakeCalendarBackend`] stands in for a server in tests.
//!
//! [`choose_backend`] and [`backend_for`] decide which backend serves an
//! account: the fake when [`fake::FAKE_CALENDAR_ENV`] arms it, Graph for
//! `calendar_backend = "graph"`, EWS for `"ews"` over the transport that logs
//! in over NTLM ([`ews::http::EwsHttp`]), CalDAV for `"caldav"` over the
//! transport that logs in with HTTP Basic ([`caldav::http::DavHttp`]), and
//! nothing for `none`. [`AccountBackend`] is the closed set they return,
//! dispatched statically.

pub mod caldav;
pub mod ews;
pub mod fake;
pub mod graph;
pub mod xml;

use std::fmt;
use std::future::Future;

use anyhow::anyhow;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::calendar_freebusy::{FreeBusyQuery, Schedule};
use crate::calendar_model::{
    Calendar, CalendarFeature, CalendarWindow, Event, EventId, Recurrence,
};
use crate::calendar_write::{EventInput, EventPatch, ProposedTime};
use crate::config::{AccountConfig, AuthMethod, CaldavLogin, CalendarBackendKind, EwsLogin};

use caldav::http::DavHttp;
use caldav::CaldavCalendarBackend;
use ews::http::EwsHttp;
use ews::EwsCalendarBackend;
use fake::FakeCalendarBackend;
use graph::GraphCalendarBackend;

/// An answer to an invitation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Response {
    Accept,
    Tentative,
    Decline,
}

/// What a backend learned about a recurring series while syncing its
/// occurrences, cached in the store so the next sync need not ask again.
///
/// Graph gives every occurrence an `iCalUId` of its own, so the `UID` the
/// series shares (and the invitation mails about it carry) is only on the
/// series master, which one extra request per series reads.
///
/// Graph's delta also trims an occurrence to its ids and times, so the master
/// itself is kept too: the details such an occurrence takes from it
/// ([`Event::inherit_from`]), and the zone it places the occurrence's times
/// in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeriesInfo {
    /// The server id of the series master.
    pub master_id: EventId,
    /// The iCalendar `UID` of the series.
    pub uid: String,
    /// The series rule, when the backend could express it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurrence: Option<Recurrence>,
    /// The series master as an event, when the backend read one: its
    /// summary, all-day flag, people and free/busy are what a trimmed
    /// occurrence shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master: Option<Box<Event>>,
    /// The IANA zone the series is held in (Graph's `originalStartTimeZone`),
    /// when known; an all-day master's [`EventTime`] carries none.
    ///
    /// [`EventTime`]: crate::calendar_model::EventTime
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
}

/// What one sync of a calendar's window brought.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SyncResult {
    /// Events new or changed since the token, or the whole window when
    /// `full_resync` is set.
    pub upserts: Vec<Event>,
    /// Server ids of events gone from the window since the token.
    pub removed: Vec<EventId>,
    /// The token the next sync of the same window passes; `None` when the
    /// backend has no incremental sync and every call is a full one.
    pub token: Option<String>,
    /// The result is a fresh baseline of the whole window: no token was given,
    /// or the server refused the one given (Graph's HTTP 410). The engine then
    /// replaces the calendar's cached window instead of merging into it.
    pub full_resync: bool,
    /// How the backend reached the window, recorded beside the token so the
    /// path a calendar syncs through is observable (Graph: `calendar-delta`,
    /// `default-delta` or `calendar-view`).
    pub path: Option<String>,
    /// Series the backend resolved during this sync, for the store's series
    /// cache ([`CalendarBackend::remember_series`] hands them back).
    pub series: Vec<SeriesInfo>,
    /// The upserts that carry their series master's details rather than
    /// their own (a Graph delta occurrence, trimmed to its ids and times):
    /// the store re-derives them from each master a later sync brings, since
    /// the server need not send the occurrences again when only the master
    /// changed.
    pub inheriting: Vec<EventId>,
    /// The series masters whose occurrences in the window an incremental
    /// sync brought in full, as Graph's delta re-sends a whole series when
    /// anything in it changed (or read whole, for a master it re-sent
    /// alone): the store drops each one's cached occurrences
    /// the sync did not bring, the ones deleted or ended by a new rule on
    /// the server, which the delta never names.
    pub resent_series: Vec<EventId>,
}

/// What the server holds after a create or an update, converted: the event
/// for a single event, an occurrence or an exception, and the series master
/// for a write to a whole series, which the store keeps with the series
/// rather than as an event to show.
#[derive(Debug, Clone, PartialEq)]
pub enum Written {
    /// Boxed: an event is several times the size of the series' handle.
    Event(Box<Event>),
    Series(Box<SeriesInfo>),
}

impl Written {
    /// Whether what a first try of a create made already carries `input`, so
    /// that its retry has nothing to change.
    pub fn is_as_asked(&self, input: &EventInput) -> bool {
        match self {
            Written::Event(event) => input.matches(event) && input.matches_rule(None),
            Written::Series(series) => {
                series
                    .master
                    .as_deref()
                    .is_some_and(|master| input.matches(master))
                    && input.matches_rule(series.recurrence.as_ref())
            }
        }
    }

    /// The patch that makes what a first try of a create made in `calendar`
    /// match its changed retry ([`retry_patch`]).
    pub fn retry_patch(
        &self,
        calendar: &Calendar,
        input: &EventInput,
    ) -> BackendResult<EventPatch> {
        match self {
            Written::Event(event) => retry_patch(calendar, Some(event), false, input),
            Written::Series(series) => retry_patch(calendar, series.master.as_deref(), true, input),
        }
    }
}

/// The patch that makes `made`, which a first try of a create left in
/// `calendar` (`repeats`: as a series), match its changed retry, or a refusal
/// when the retry turned off what no patch takes back: the repetition of a
/// series, and an online meeting. The patch would leave either as it is and
/// answer as if the retry had been done.
///
/// Only a calendar that offers online meetings can have made one for the
/// first try; elsewhere the flag comes from a link the event carries.
pub fn retry_patch(
    calendar: &Calendar,
    made: Option<&Event>,
    repeats: bool,
    input: &EventInput,
) -> BackendResult<EventPatch> {
    let online = !calendar.online_meeting_providers.is_empty()
        && made.is_some_and(|event| event.is_online_meeting);
    let kept = if repeats && input.recurrence.is_none() {
        "as a repeating event"
    } else if online && !input.online_meeting {
        "with an online meeting"
    } else {
        return Ok(input.as_patch());
    };
    let summary = made.map_or(input.summary.as_str(), |event| event.summary.as_str());
    Err(anyhow!(
        "{summary} is already in the calendar {} {kept}: the first try made it. Change or delete \
         it there",
        calendar.name
    )
    .into())
}

/// An iTIP message a write owes somebody that the account's server does not
/// send itself (a CalDAV server without `calendar-auto-schedule`,
/// PERSO-348): the daemon mails it from the account, through its SMTP and
/// the durable outbox, once the write is on the server.
#[derive(Debug, Clone)]
pub struct OwedItip {
    /// The message, built down to its `VCALENDAR`.
    pub message: crate::invite::ItipMessage,
    /// The cancellation a change sends the attendees it drops, rather than
    /// the change itself.
    pub dropped: bool,
    /// The key a retry of the same write owes the message under, so it
    /// goes out once: a create's invitation, by its transaction id.
    pub once: Option<String>,
}

/// The key a create's invitation is owed under ([`OwedItip::once`]), by
/// its transaction id: the outbox row it leaves is what a retry of the
/// create reads to tell what became of it.
pub fn invitation_key(transaction_id: &str) -> String {
    format!("calendar-create:{transaction_id}")
}

/// Why a backend call failed.
#[derive(Debug)]
pub enum CalendarBackendError {
    /// The stored credential lacks a scope the call needs (a Graph token
    /// issued before `Calendars.ReadWrite` joined `GRAPH_SCOPES`); the clients
    /// prompt for a new sign-in instead of showing a failing call.
    MissingScope { scope: String },
    /// The server refused the backend's own login (EWS's NTLM), with the
    /// sentence a client shows. The sync pass stops at once: asking again
    /// with the same password counts against the account's lockout.
    LoginRefused(String),
    /// Anything else: transport, server refusal, unparseable answer.
    Other(anyhow::Error),
}

impl fmt::Display for CalendarBackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CalendarBackendError::MissingScope { scope } => {
                write!(f, "the account's sign-in lacks the {scope} permission")
            }
            CalendarBackendError::LoginRefused(sentence) => write!(f, "{sentence}"),
            CalendarBackendError::Other(err) => write!(f, "{err:#}"),
        }
    }
}

impl std::error::Error for CalendarBackendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CalendarBackendError::MissingScope { .. } | CalendarBackendError::LoginRefused(_) => {
                None
            }
            CalendarBackendError::Other(err) => Some(err.as_ref()),
        }
    }
}

/// A server's refusal of a request with an HTTP status, carried inside
/// [`CalendarBackendError::Other`] so a caller tells a refusal that asking
/// again cannot change from a failure that may pass
/// ([`CalendarBackendError::is_permanent`]).
#[derive(Debug)]
pub struct ServerRefusal {
    pub status: u16,
    /// What a client shows, the status in it.
    pub sentence: String,
}

impl fmt::Display for ServerRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.sentence)
    }
}

impl std::error::Error for ServerRefusal {}

impl CalendarBackendError {
    /// The server refused the request with `status`, as `sentence` says.
    pub fn refused(status: u16, sentence: String) -> Self {
        CalendarBackendError::Other(anyhow::Error::new(ServerRefusal { status, sentence }))
    }

    /// Whether asking again cannot change the answer: the server refused
    /// the request with a 4xx other than 401, the login the gate holds, 412,
    /// a change made meanwhile that a fresh read gets past, and 408 and 429,
    /// a request that timed out or came too often, which a later tick may
    /// get past.
    pub fn is_permanent(&self) -> bool {
        match self {
            CalendarBackendError::Other(err) => {
                err.downcast_ref::<ServerRefusal>().is_some_and(|refusal| {
                    (400..500).contains(&refusal.status)
                        && !matches!(refusal.status, 401 | 408 | 412 | 429)
                })
            }
            _ => false,
        }
    }
}

impl From<anyhow::Error> for CalendarBackendError {
    fn from(err: anyhow::Error) -> Self {
        CalendarBackendError::Other(err)
    }
}

pub type BackendResult<T> = Result<T, CalendarBackendError>;

/// Whether `account`'s calendar is the Graph one, which signs in through the
/// account's OAuth2 token: `auth_method = "graph"` and a `calendar_backend`
/// that is (or defaults to) `graph`.
pub fn uses_graph_calendar(account: &AccountConfig) -> bool {
    account.auth_method == AuthMethod::Graph
        && account.calendar_backend() == CalendarBackendKind::Graph
}

/// The scopes `account`'s calendar needs and its stored sign-in was not
/// granted, by their short name (`Calendars.ReadWrite`). Empty for an account
/// whose calendar is not Graph's, and for one with no readable token cache,
/// which needs a sign-in for its mail first and says so through its token
/// state.
pub fn missing_scopes(account: &AccountConfig) -> Vec<String> {
    if !uses_graph_calendar(account) {
        return Vec::new();
    }
    missing_scopes_of(crate::oauth2::load_token_cache(&account.name).as_ref())
}

/// [`missing_scopes`] of a Graph calendar account over its token cache.
fn missing_scopes_of(cache: Option<&crate::oauth2::TokenCache>) -> Vec<String> {
    match cache {
        Some(cache) if !cache.has_scope(crate::oauth2::CALENDAR_SCOPE) => {
            vec![crate::oauth2::scope_name(crate::oauth2::CALENDAR_SCOPE).to_string()]
        }
        _ => Vec::new(),
    }
}

/// The check a Graph calendar call runs before reaching the server: a token
/// without the calendar scope is [`CalendarBackendError::MissingScope`], which
/// the clients turn into a re-login prompt rather than a failing call.
pub fn calendar_scope_check(account: &AccountConfig) -> BackendResult<()> {
    match missing_scopes(account).into_iter().next() {
        Some(scope) => Err(CalendarBackendError::MissingScope { scope }),
        None => Ok(()),
    }
}

/// One account's server calendar.
///
/// Async in the shape of the Graph send seam (`GraphSendApi`): each
/// method returns a `Send` future, so the engine can run it on the daemon's
/// runtime, and a test drives a fake instead of a tenant.
pub trait CalendarBackend {
    /// Every calendar of the account, each with `visible` set to `true`: the
    /// visibility is a local preference the engine overlays.
    fn list_calendars(&self) -> impl Future<Output = BackendResult<Vec<Calendar>>> + Send;

    /// The events of `calendar` in `window`, expanded into occurrences.
    ///
    /// `token` is the one the previous sync of the same window returned, or
    /// `None` for a baseline. A token is bound to the window it was minted for,
    /// so a moved window starts with `None`.
    fn sync_window(
        &self,
        calendar: &Calendar,
        window: CalendarWindow,
        token: Option<String>,
    ) -> impl Future<Output = BackendResult<SyncResult>> + Send;

    /// Answer the invitation `event` is, with an optional comment to the
    /// organizer; `send_response = false` records the answer without telling
    /// the organizer. `proposed` is a new time a tentative or a decline
    /// proposes to the organizer, which the engine has already checked the
    /// organizer accepts.
    fn respond(
        &self,
        event: &str,
        response: Response,
        comment: Option<String>,
        send_response: bool,
        proposed: Option<ProposedTime>,
    ) -> impl Future<Output = BackendResult<()>> + Send;

    /// Create `input` in `calendar`; the server invites its attendees.
    ///
    /// `transaction_id` rides along with the event (Graph's
    /// `transactionId`), so a retry of a create whose answer was lost finds
    /// the event instead of making a second one.
    fn create_event(
        &self,
        calendar: &Calendar,
        input: &EventInput,
        transaction_id: &str,
    ) -> impl Future<Output = BackendResult<Written>> + Send;

    /// Change the fields `patch` names on `event` of `calendar`, an
    /// occurrence or a series master included; the server sends the
    /// attendees an update.
    fn update_event(
        &self,
        calendar: &str,
        event: &str,
        patch: &EventPatch,
    ) -> impl Future<Output = BackendResult<Written>> + Send;

    /// Cancel the meeting `event`, which the user organizes, telling every
    /// attendee, with an optional comment. An event already gone counts as
    /// cancelled.
    fn cancel_event(
        &self,
        event: &str,
        comment: Option<String>,
    ) -> impl Future<Output = BackendResult<()>> + Send;

    /// Delete `event` without telling anybody. An event already gone counts
    /// as deleted.
    fn delete_event(&self, event: &str) -> impl Future<Output = BackendResult<()>> + Send;

    /// Dismiss the reminder of `event` on the server, so the user's other
    /// devices stop reminding too. An event already gone has none to dismiss.
    fn dismiss_reminder(&self, event: &str) -> impl Future<Output = BackendResult<()>> + Send;

    /// Snooze the reminder of `event` on the server until `until`. An event
    /// already gone has none to snooze.
    fn snooze_reminder(
        &self,
        event: &str,
        until: DateTime<Utc>,
    ) -> impl Future<Output = BackendResult<()>> + Send;

    /// The free/busy of every address of `query`, one schedule each in its
    /// order; an address the server has none for is a schedule with its
    /// `error` rather than a failed call.
    fn free_busy(
        &self,
        query: &FreeBusyQuery,
    ) -> impl Future<Output = BackendResult<Vec<Schedule>>> + Send;

    /// The series the store already knows, handed over before a sync so a
    /// backend that resolves series (Graph) does not ask for them again. A
    /// backend whose occurrences carry the series `UID` ignores it.
    fn remember_series(&self, _known: Vec<SeriesInfo>) {}

    /// The server event an invitation mail stands for, by the mail's server
    /// id (Graph: the `event` of an `eventMessage`), or by its Message-ID on
    /// a backend whose account reads its mail over IMAP (EWS: the
    /// `AssociatedCalendarItemId` of the meeting mail), or by the `UID` and
    /// `RECURRENCE-ID` of its stored invitation (CalDAV); a mail about one
    /// occurrence stands for that occurrence. `None` when the mail is no
    /// invitation or the backend cannot tell.
    fn event_for_message(
        &self,
        _message_id: &str,
    ) -> impl Future<Output = BackendResult<Option<EventId>>> + Send {
        async { Ok(None) }
    }

    /// The iTIP messages the writes made through this backend owe and its
    /// server does not send ([`OwedItip`]), taken once: the daemon mails
    /// them right after the write. None on a server that schedules.
    fn take_owed(&self) -> Vec<OwedItip> {
        Vec::new()
    }

    /// Whether the iTIP messages that come by mail are the client's to bring
    /// into the calendar: the attendees' replies into the organizer's copies
    /// ([`CalendarBackend::apply_reply`]) and the organizer's updates and
    /// cancellations into the attendees' ([`CalendarBackend::apply_organizer_change`]),
    /// on a server that does not schedule (a CalDAV one without
    /// `calendar-auto-schedule`, PERSO-348), which never sees them. A server
    /// that schedules brings them in itself.
    fn leaves_scheduling(&self) -> impl Future<Output = BackendResult<bool>> + Send {
        async { Ok(false) }
    }

    /// Apply an attendee's iTIP reply that came by mail, the stored
    /// invitation's `ics`, which `sender`, the one address its `From`
    /// names, mailed, to the organizer's copy on the server: the
    /// attendee's `PARTSTAT` on the event or the occurrence it names, by its
    /// `UID` and `RECURRENCE-ID`. Whether it changed the copy: not for a
    /// reply older than the copy's `SEQUENCE`, one already applied, one
    /// from somebody the copy does not invite, one that the attendee it
    /// answers for did not send, or one about an event the user does not
    /// organize.
    fn apply_reply(
        &self,
        _ics: &[u8],
        _sender: &str,
    ) -> impl Future<Output = BackendResult<bool>> + Send {
        async { Ok(false) }
    }

    /// Bring an organizer's update or cancellation that came by mail, the
    /// stored invitation's `ics`, which `sender`, the one address its
    /// `From` names, mailed, into the attendee's copy the calendar holds,
    /// on a server that leaves it to the client
    /// ([`CalendarBackend::leaves_scheduling`]): the copy, or the
    /// occurrence the message names, takes the new version or is marked
    /// cancelled. Whether it changed the copy: not for a message no newer
    /// than the copy's `SEQUENCE`, one that names another organizer than
    /// the copy's, one that neither the copy's organizer nor the address
    /// the copy names as its `SENT-BY` sent, one about an event the user
    /// organizes, or one about an event the calendar does not hold, which
    /// stays the invitation mail's.
    fn apply_organizer_change(
        &self,
        _ics: &[u8],
        _sender: &str,
    ) -> impl Future<Output = BackendResult<bool>> + Send {
        async { Ok(false) }
    }
}

/// Which backend serves an account's calendar, decided without a network
/// call.
#[derive(Debug, Clone)]
pub enum BackendChoice {
    /// `calendar_backend = "none"`: the iMIP path of the invitation mails.
    None,
    /// The fake [`fake::FAKE_CALENDAR_ENV`] armed, already serving this
    /// account's name.
    Fake(FakeCalendarBackend),
    /// Microsoft Graph, signed in through the account's token.
    Graph,
    /// Exchange Web Services, logged in as its checked `[accounts.ews]`
    /// names.
    Ews(EwsLogin),
    /// CalDAV, logged in as its checked `[accounts.caldav]` names.
    Caldav(CaldavLogin),
}

/// The backend `account`'s calendar uses.
///
/// The fake, when the daemon runs under [`fake::FAKE_CALENDAR_ENV`], stands
/// in for every account whose `calendar_backend` is not `none`, whatever that
/// backend is. An `ews` or `caldav` account whose table lacks a field is
/// refused with the field ([`EwsLogin::of`], [`CaldavLogin::of`]).
pub fn choose_backend(account: &AccountConfig) -> BackendResult<BackendChoice> {
    let kind = account.calendar_backend();
    if kind == CalendarBackendKind::None {
        return Ok(BackendChoice::None);
    }
    if let Some(fake) = FakeCalendarBackend::armed(&account.name) {
        return Ok(BackendChoice::Fake(fake));
    }
    match kind {
        CalendarBackendKind::Graph => Ok(BackendChoice::Graph),
        CalendarBackendKind::None => Ok(BackendChoice::None),
        CalendarBackendKind::Ews => Ok(BackendChoice::Ews(EwsLogin::of(account)?)),
        CalendarBackendKind::Caldav => Ok(BackendChoice::Caldav(CaldavLogin::of(account)?)),
    }
}

/// Whether `account`'s calendar is served by a backend this build runs: the
/// views read its events from the store cache rather than only from its
/// invitation mails.
pub fn has_backend(account: &AccountConfig) -> bool {
    matches!(
        choose_backend(account),
        Ok(BackendChoice::Fake(_)
            | BackendChoice::Graph
            | BackendChoice::Ews(_)
            | BackendChoice::Caldav(_))
    )
}

/// What `account`'s calendar backend lets a client do beyond reading and
/// answering ([`CalendarFeature`]), decided without a network call: a
/// feature is listed once this build serves it on that backend, and an
/// account without a backend, or with one this build refuses, has none.
pub fn features(account: &AccountConfig) -> Vec<CalendarFeature> {
    match choose_backend(account) {
        Ok(BackendChoice::Fake(fake)) => fake.features(),
        Ok(BackendChoice::Graph) => graph::FEATURES.to_vec(),
        Ok(BackendChoice::Ews(_)) => ews::FEATURES.to_vec(),
        Ok(BackendChoice::Caldav(_)) => caldav::FEATURES.to_vec(),
        Ok(BackendChoice::None) | Err(_) => Vec::new(),
    }
}

/// What `calendar` of `account` lets a client do: the backend's
/// [`features`], less [`CalendarFeature::OnlineMeeting`] on a calendar that
/// offers no Teams meeting ([`Calendar::offers_teams`]), since Graph drops a
/// meeting request there without a word, and less
/// [`CalendarFeature::FreeBusy`] on one whose server answers none
/// ([`Calendar::offers_free_busy`]).
pub fn calendar_features(account: &AccountConfig, calendar: &Calendar) -> Vec<CalendarFeature> {
    let mut features = features(account);
    if !calendar.offers_teams() {
        features.retain(|feature| *feature != CalendarFeature::OnlineMeeting);
    }
    if !calendar.offers_free_busy {
        features.retain(|feature| *feature != CalendarFeature::FreeBusy);
    }
    features
}

/// The scope check a write runs before an operation starts: the fake's
/// `missing_scope`, or the Graph token's scopes ([`calendar_scope_check`]).
/// No network call either way.
pub fn preflight_scope(account: &AccountConfig) -> BackendResult<()> {
    match choose_backend(account)? {
        BackendChoice::Fake(fake) => fake.check_scope(),
        BackendChoice::Graph => calendar_scope_check(account),
        BackendChoice::None | BackendChoice::Ews(_) | BackendChoice::Caldav(_) => Ok(()),
    }
}

/// The backend serving `account`, connected: `None` for an account without
/// one. A Graph token without the calendar scope is
/// [`CalendarBackendError::MissingScope`] before any network call; an EWS or
/// CalDAV backend reads its stored password here and opens no connection
/// until its first call.
pub async fn backend_for(account: &AccountConfig) -> BackendResult<Option<AccountBackend>> {
    Ok(match choose_backend(account)? {
        BackendChoice::None => None,
        BackendChoice::Fake(fake) => Some(AccountBackend::Fake(fake)),
        BackendChoice::Graph => Some(AccountBackend::Graph(Box::new(
            GraphCalendarBackend::connect(account).await?,
        ))),
        BackendChoice::Ews(login) => {
            let password =
                crate::config::get_secret(&login.password_from.secret_key(&account.name));
            Some(AccountBackend::Ews(Box::new(ews_backend(
                account,
                &login,
                password.ok(),
            )?)))
        }
        BackendChoice::Caldav(login) => {
            let password =
                crate::config::get_secret(&login.password_from.secret_key(&account.name));
            Some(AccountBackend::Caldav(Box::new(caldav_backend(
                account,
                &login,
                password.ok(),
            )?)))
        }
    })
}

/// The CalDAV backend of `account` over the transport, logging in as
/// `login` with `password`, the stored one `password_from` names; without
/// one it is refused with the command that stores it.
fn caldav_backend(
    account: &AccountConfig,
    login: &CaldavLogin,
    password: Option<String>,
) -> BackendResult<CaldavCalendarBackend<DavHttp>> {
    let Some(password) = password.filter(|password| !password.is_empty()) else {
        let source = login.password_from.as_str();
        return Err(CalendarBackendError::Other(anyhow!(
            "the CalDAV calendar of {} logs in with the {source} password, and none is stored; \
             set it with `{}`",
            account.name,
            mp_core::mp_command::here(&[
                "config",
                "set-password",
                source,
                "--account",
                &account.name,
            ])
        )));
    };
    let transport = DavHttp::new(&account.name, login, password)?;
    Ok(
        CaldavCalendarBackend::with_fetch(&account.name, login, transport)
            .with_smtp(!account.smtp.host.trim().is_empty()),
    )
}

/// The EWS backend of `account` over the transport, logging in as `login`
/// with `password`, the stored one `password_from` names; without one it is
/// refused with the command that stores it.
fn ews_backend(
    account: &AccountConfig,
    login: &EwsLogin,
    password: Option<String>,
) -> BackendResult<EwsCalendarBackend<EwsHttp>> {
    let Some(password) = password.filter(|password| !password.is_empty()) else {
        let source = login.password_from.as_str();
        return Err(CalendarBackendError::Other(anyhow!(
            "the EWS calendar of {} logs in with the {source} password, and none is stored; set \
             it with `{}`",
            account.name,
            mp_core::mp_command::here(&[
                "config",
                "set-password",
                source,
                "--account",
                &account.name,
            ])
        )));
    };
    let transport = EwsHttp::new(&account.name, login, password)?;
    Ok(
        EwsCalendarBackend::with_fetch(&account.name, login.password_from, transport)
            .with_delegate_calendars(login.delegate_calendars.clone()),
    )
}

/// One connected backend of the closed set this build implements.
pub enum AccountBackend {
    Fake(FakeCalendarBackend),
    /// Boxed: the Graph client is a few hundred bytes the fake does not pay.
    Graph(Box<GraphCalendarBackend>),
    /// Boxed as Graph's is.
    Ews(Box<EwsCalendarBackend<EwsHttp>>),
    /// Boxed as Graph's is.
    Caldav(Box<CaldavCalendarBackend<DavHttp>>),
}

impl CalendarBackend for AccountBackend {
    async fn list_calendars(&self) -> BackendResult<Vec<Calendar>> {
        match self {
            AccountBackend::Fake(b) => b.list_calendars().await,
            AccountBackend::Graph(b) => b.list_calendars().await,
            AccountBackend::Ews(b) => b.list_calendars().await,
            AccountBackend::Caldav(b) => b.list_calendars().await,
        }
    }

    async fn sync_window(
        &self,
        calendar: &Calendar,
        window: CalendarWindow,
        token: Option<String>,
    ) -> BackendResult<SyncResult> {
        match self {
            AccountBackend::Fake(b) => b.sync_window(calendar, window, token).await,
            AccountBackend::Graph(b) => b.sync_window(calendar, window, token).await,
            AccountBackend::Ews(b) => b.sync_window(calendar, window, token).await,
            AccountBackend::Caldav(b) => b.sync_window(calendar, window, token).await,
        }
    }

    async fn respond(
        &self,
        event: &str,
        response: Response,
        comment: Option<String>,
        send_response: bool,
        proposed: Option<ProposedTime>,
    ) -> BackendResult<()> {
        match self {
            AccountBackend::Fake(b) => {
                b.respond(event, response, comment, send_response, proposed)
                    .await
            }
            AccountBackend::Graph(b) => {
                b.respond(event, response, comment, send_response, proposed)
                    .await
            }
            AccountBackend::Ews(b) => {
                b.respond(event, response, comment, send_response, proposed)
                    .await
            }
            AccountBackend::Caldav(b) => {
                b.respond(event, response, comment, send_response, proposed)
                    .await
            }
        }
    }

    async fn create_event(
        &self,
        calendar: &Calendar,
        input: &EventInput,
        transaction_id: &str,
    ) -> BackendResult<Written> {
        match self {
            AccountBackend::Fake(b) => b.create_event(calendar, input, transaction_id).await,
            AccountBackend::Graph(b) => b.create_event(calendar, input, transaction_id).await,
            AccountBackend::Ews(b) => b.create_event(calendar, input, transaction_id).await,
            AccountBackend::Caldav(b) => b.create_event(calendar, input, transaction_id).await,
        }
    }

    async fn update_event(
        &self,
        calendar: &str,
        event: &str,
        patch: &EventPatch,
    ) -> BackendResult<Written> {
        match self {
            AccountBackend::Fake(b) => b.update_event(calendar, event, patch).await,
            AccountBackend::Graph(b) => b.update_event(calendar, event, patch).await,
            AccountBackend::Ews(b) => b.update_event(calendar, event, patch).await,
            AccountBackend::Caldav(b) => b.update_event(calendar, event, patch).await,
        }
    }

    async fn cancel_event(&self, event: &str, comment: Option<String>) -> BackendResult<()> {
        match self {
            AccountBackend::Fake(b) => b.cancel_event(event, comment).await,
            AccountBackend::Graph(b) => b.cancel_event(event, comment).await,
            AccountBackend::Ews(b) => b.cancel_event(event, comment).await,
            AccountBackend::Caldav(b) => b.cancel_event(event, comment).await,
        }
    }

    async fn delete_event(&self, event: &str) -> BackendResult<()> {
        match self {
            AccountBackend::Fake(b) => b.delete_event(event).await,
            AccountBackend::Graph(b) => b.delete_event(event).await,
            AccountBackend::Ews(b) => b.delete_event(event).await,
            AccountBackend::Caldav(b) => b.delete_event(event).await,
        }
    }

    async fn dismiss_reminder(&self, event: &str) -> BackendResult<()> {
        match self {
            AccountBackend::Fake(b) => b.dismiss_reminder(event).await,
            AccountBackend::Graph(b) => b.dismiss_reminder(event).await,
            AccountBackend::Ews(b) => b.dismiss_reminder(event).await,
            AccountBackend::Caldav(b) => b.dismiss_reminder(event).await,
        }
    }

    async fn snooze_reminder(&self, event: &str, until: DateTime<Utc>) -> BackendResult<()> {
        match self {
            AccountBackend::Fake(b) => b.snooze_reminder(event, until).await,
            AccountBackend::Graph(b) => b.snooze_reminder(event, until).await,
            AccountBackend::Ews(b) => b.snooze_reminder(event, until).await,
            AccountBackend::Caldav(b) => b.snooze_reminder(event, until).await,
        }
    }

    async fn free_busy(&self, query: &FreeBusyQuery) -> BackendResult<Vec<Schedule>> {
        match self {
            AccountBackend::Fake(b) => b.free_busy(query).await,
            AccountBackend::Graph(b) => b.free_busy(query).await,
            AccountBackend::Ews(b) => b.free_busy(query).await,
            AccountBackend::Caldav(b) => b.free_busy(query).await,
        }
    }

    fn remember_series(&self, known: Vec<SeriesInfo>) {
        match self {
            AccountBackend::Fake(b) => b.remember_series(known),
            AccountBackend::Graph(b) => b.remember_series(known),
            AccountBackend::Ews(b) => b.remember_series(known),
            AccountBackend::Caldav(b) => b.remember_series(known),
        }
    }

    async fn event_for_message(&self, message_id: &str) -> BackendResult<Option<EventId>> {
        match self {
            AccountBackend::Fake(b) => b.event_for_message(message_id).await,
            AccountBackend::Graph(b) => b.event_for_message(message_id).await,
            AccountBackend::Ews(b) => b.event_for_message(message_id).await,
            AccountBackend::Caldav(b) => b.event_for_message(message_id).await,
        }
    }

    fn take_owed(&self) -> Vec<OwedItip> {
        match self {
            AccountBackend::Fake(b) => b.take_owed(),
            AccountBackend::Graph(b) => b.take_owed(),
            AccountBackend::Ews(b) => b.take_owed(),
            AccountBackend::Caldav(b) => b.take_owed(),
        }
    }

    async fn leaves_scheduling(&self) -> BackendResult<bool> {
        match self {
            AccountBackend::Fake(b) => b.leaves_scheduling().await,
            AccountBackend::Graph(b) => b.leaves_scheduling().await,
            AccountBackend::Ews(b) => b.leaves_scheduling().await,
            AccountBackend::Caldav(b) => b.leaves_scheduling().await,
        }
    }

    async fn apply_reply(&self, ics: &[u8], sender: &str) -> BackendResult<bool> {
        match self {
            AccountBackend::Fake(b) => b.apply_reply(ics, sender).await,
            AccountBackend::Graph(b) => b.apply_reply(ics, sender).await,
            AccountBackend::Ews(b) => b.apply_reply(ics, sender).await,
            AccountBackend::Caldav(b) => b.apply_reply(ics, sender).await,
        }
    }

    async fn apply_organizer_change(&self, ics: &[u8], sender: &str) -> BackendResult<bool> {
        match self {
            AccountBackend::Fake(b) => b.apply_organizer_change(ics, sender).await,
            AccountBackend::Graph(b) => b.apply_organizer_change(ics, sender).await,
            AccountBackend::Ews(b) => b.apply_organizer_change(ics, sender).await,
            AccountBackend::Caldav(b) => b.apply_organizer_change(ics, sender).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oauth2::TokenCache;

    /// A server's 4xx is a refusal for good, but for the login (401), a
    /// change made meanwhile (412), a request that timed out (408) and one
    /// sent too often (429), which a later tick may get past; a 5xx and an
    /// error without a status may pass.
    #[test]
    fn a_refusal_is_permanent_for_a_4xx_but_401_408_412_and_429() {
        let refused = |status| CalendarBackendError::refused(status, format!("HTTP {status}"));
        assert!(refused(403).is_permanent());
        assert!(refused(404).is_permanent());
        assert!(!refused(401).is_permanent());
        assert!(!refused(408).is_permanent());
        assert!(!refused(412).is_permanent());
        assert!(!refused(429).is_permanent());
        assert!(!refused(500).is_permanent());
        assert!(!CalendarBackendError::from(anyhow::anyhow!("connection reset")).is_permanent());
        assert_eq!(refused(403).to_string(), "HTTP 403");
    }

    fn account(auth: AuthMethod, backend: Option<CalendarBackendKind>) -> AccountConfig {
        AccountConfig {
            name: "work".to_string(),
            auth_method: auth,
            calendar_backend: backend,
            ..Default::default()
        }
    }

    fn cache(scopes: &[&str]) -> TokenCache {
        TokenCache {
            access_token: String::new(),
            refresh_token: String::new(),
            expires_at: 0,
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// A token from before PERSO-200 records no scope and lacks the calendar;
    /// one granted it, with or without the prefix, lacks nothing; no cache is
    /// a missing sign-in rather than a missing scope.
    #[test]
    fn a_token_without_the_calendar_scope_misses_it() {
        assert_eq!(
            missing_scopes_of(Some(&cache(&[]))),
            ["Calendars.ReadWrite"]
        );
        assert_eq!(
            missing_scopes_of(Some(&cache(&["Mail.Read", "offline_access"]))),
            ["Calendars.ReadWrite"]
        );
        assert!(missing_scopes_of(Some(&cache(&["Calendars.ReadWrite"]))).is_empty());
        assert!(missing_scopes_of(Some(&cache(&[crate::oauth2::CALENDAR_SCOPE]))).is_empty());
        assert!(missing_scopes_of(None).is_empty());
    }

    /// Only a Graph account whose calendar is Graph's is asked about the
    /// scope; `calendar_backend = "none"` opts a Graph account out.
    #[test]
    fn only_a_graph_calendar_account_needs_the_scope() {
        assert!(uses_graph_calendar(&account(AuthMethod::Graph, None)));
        assert!(!uses_graph_calendar(&account(
            AuthMethod::Graph,
            Some(CalendarBackendKind::None)
        )));
        assert!(!uses_graph_calendar(&account(AuthMethod::Password, None)));
        assert!(!uses_graph_calendar(&account(
            AuthMethod::Password,
            Some(CalendarBackendKind::Graph)
        )));
        let opted_out = account(AuthMethod::Graph, Some(CalendarBackendKind::None));
        assert!(missing_scopes(&opted_out).is_empty());
        assert!(calendar_scope_check(&opted_out).is_ok());
    }

    /// `none` has no backend, `graph` is Graph's, `ews` is EWS's once its
    /// `[accounts.ews]` names its login, and `caldav` is CalDAV's once its
    /// `[accounts.caldav]` does. The test process never arms the fake, so
    /// the choice is the configured one.
    #[test]
    fn the_choice_follows_the_setting() {
        assert!(std::env::var(fake::FAKE_CALENDAR_ENV).is_err());
        let choice = |auth, kind| choose_backend(&account(auth, kind));
        assert!(matches!(
            choice(AuthMethod::Password, None),
            Ok(BackendChoice::None)
        ));
        assert!(matches!(
            choice(AuthMethod::Graph, None),
            Ok(BackendChoice::Graph)
        ));
        assert!(matches!(
            choice(AuthMethod::Graph, Some(CalendarBackendKind::None)),
            Ok(BackendChoice::None)
        ));
        let ews = ews_account(&["room-1@tum.de"]);
        match choose_backend(&ews) {
            Ok(BackendChoice::Ews(login)) => {
                assert_eq!(login.host, "mail.tum.de");
                assert_eq!(login.delegate_calendars, ["room-1@tum.de"]);
            }
            other => panic!("not the EWS backend: {other:?}"),
        }
        assert!(has_backend(&ews));
        assert_eq!(features(&ews), ews::FEATURES);
        assert!(preflight_scope(&ews).is_ok());
        let caldav = caldav_account();
        match choose_backend(&caldav) {
            Ok(BackendChoice::Caldav(login)) => {
                assert_eq!(login.host, "zimbra1.mail.ovh.net");
                assert_eq!(login.username, "assistant@mailypoppins.com");
            }
            other => panic!("not the CalDAV backend: {other:?}"),
        }
        assert!(has_backend(&caldav));
        assert_eq!(features(&caldav), caldav::FEATURES);
        assert!(preflight_scope(&caldav).is_ok());
        let bare_caldav = account(AuthMethod::Password, Some(CalendarBackendKind::Caldav));
        assert_eq!(
            choose_backend(&bare_caldav).unwrap_err().to_string(),
            "account \"work\": calendar_backend = \"caldav\" needs an [accounts.caldav] table \
             with url, username and password_from"
        );
        assert!(!has_backend(&bare_caldav));
        let bare_ews = account(AuthMethod::Password, Some(CalendarBackendKind::Ews));
        assert_eq!(
            choose_backend(&bare_ews).unwrap_err().to_string(),
            "account \"work\": calendar_backend = \"ews\" needs an [accounts.ews] table with \
             endpoint, username and password_from"
        );
        assert!(!has_backend(&bare_ews));
        assert!(has_backend(&account(AuthMethod::Graph, None)));
        assert!(!has_backend(&account(AuthMethod::Password, None)));
    }

    fn ews_account(delegates: &[&str]) -> AccountConfig {
        AccountConfig {
            ews: Some(crate::config::EwsSettings {
                endpoint: "https://mail.tum.de/ews/exchange.asmx".into(),
                username: "ab12cde".into(),
                password_from: Some(crate::config::PasswordSource::Imap),
                delegate_calendars: delegates.iter().map(|d| d.to_string()).collect(),
            }),
            ..account(AuthMethod::Password, Some(CalendarBackendKind::Ews))
        }
    }

    fn caldav_account() -> AccountConfig {
        AccountConfig {
            caldav: Some(crate::config::CaldavSettings {
                url: "https://zimbra1.mail.ovh.net/".into(),
                username: "assistant@mailypoppins.com".into(),
                password_from: Some(crate::config::PasswordSource::Imap),
            }),
            ..account(AuthMethod::Password, Some(CalendarBackendKind::Caldav))
        }
    }

    /// The CalDAV backend is built over the transport with the stored
    /// password its `password_from` names; without one it is refused with
    /// the command that stores it, before any connection.
    #[test]
    fn the_caldav_backend_takes_its_stored_password() {
        let caldav = caldav_account();
        let login = crate::config::CaldavLogin::of(&caldav).unwrap();
        assert!(caldav_backend(&caldav, &login, Some("secret".into())).is_ok());
        let err = caldav_backend(&caldav, &login, Some(String::new()))
            .err()
            .unwrap();
        assert_eq!(
            err.to_string(),
            format!(
                "the CalDAV calendar of work logs in with the imap password, and none is \
                 stored; set it with `{}`",
                mp_core::mp_command::here(&["config", "set-password", "imap", "--account", "work"])
            )
        );
    }

    /// The EWS backend is built over the transport with the stored password
    /// its `password_from` names and the delegate calendars its table lists;
    /// without that password it is refused with the command that stores it,
    /// before any connection.
    #[test]
    fn the_ews_backend_takes_its_password_and_its_delegate_calendars() {
        let ews = ews_account(&["room-1@tum.de", "room-2@tum.de"]);
        let login = crate::config::EwsLogin::of(&ews).unwrap();
        let backend = ews_backend(&ews, &login, Some("secret".into())).unwrap();
        assert_eq!(
            backend.delegate_mailboxes(),
            ["room-1@tum.de", "room-2@tum.de"]
        );
        let err = ews_backend(&ews, &login, None).err().unwrap();
        assert_eq!(
            err.to_string(),
            format!(
                "the EWS calendar of work logs in with the imap password, and none is stored; \
                 set it with `{}`",
                mp_core::mp_command::here(&["config", "set-password", "imap", "--account", "work"])
            )
        );
    }
}
