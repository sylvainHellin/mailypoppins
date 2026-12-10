//! The merged calendar view (PERSO-200, `.agents/plans/calendar.md`, D7 and
//! "Invitations on an account with a backend"): the events `calendar.view`
//! and `event.get` serve.
//!
//! Two sources meet here. An account with a calendar backend has its server
//! events in the store cache ([`crate::store::calendar`]); every account has
//! the iMIP agenda of its invitation mails ([`crate::agenda`]), which
//! [`imip_event`] converts into the neutral [`Event`] under the virtual
//! calendar [`IMIP_CALENDAR_ID`], with the mail as its [`CalendarEventSource`].
//!
//! An invitation mail and the server copy of its event share a `UID` and a
//! `RECURRENCE-ID`, so an iMIP event whose [`EventKey`] any cached server event
//! of the accounts in view carries is dropped: the server copy wins, wherever
//! it sits in time (a rescheduled event leaves its older invitation behind),
//! and whether or not its calendar is shown, so hiding a calendar never brings
//! the mail's copy of its events back. The one exception is a mail whose
//! `SEQUENCE` is above every copy's, an organizer's update the server has not
//! brought into the calendar (a CalDAV server that does not schedule,
//! PERSO-348): the mail shows in place of the copies of its key, and of every
//! copy of its `UID` for a mail about the whole series, when every one of
//! those copies names a `SEQUENCE`, sits in a shown calendar whose server
//! leaves scheduling to the client and names the same organizer
//! ([`Copies`]), the mail passes what the pass that would bring it into the
//! calendar checks (one received outside the Junk and the Trash folder,
//! whose `From` names that organizer alone, or the address the copies name
//! as its `SENT-BY`, and whose `ORGANIZER` is theirs:
//! `calendar_sync::mail_sender`, `calendar_sync::organizer_mismatch`), and
//! the invitation mails are shown. A server that schedules brings the
//! update in itself, and one that names no `SEQUENCE` (Graph, EWS) gives
//! nothing to compare, so either keeps its copy, as a hidden calendar keeps
//! its key. Server events are never
//! deduplicated against one another: each is an entry in a calendar of its
//! own.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use chrono_tz::Tz;
use log::warn;
use mp_protocol::calendar::{
    AgendaEvent, CalendarEvent, CalendarEventSource, CalendarSeries, IMIP_CALENDAR_ID,
    IMIP_EVENT_PREFIX,
};

use crate::calendar_backend::has_backend;
use crate::calendar_model::{
    Attendee, AttendeeRole, CalendarWindow, Event, EventKey, EventKind, EventTime, OwnResponse,
    Person, ResponseStatus, Sensitivity, ShowAs,
};
use crate::config::AccountConfig;
use crate::store::{calendar as cache, BlobStore, Store};

/// The name `calendar.list` gives the virtual invitation calendar.
pub const IMIP_CALENDAR_NAME: &str = "Invitations";

/// The `kind` of a [`CalendarEventSource`] naming an invitation mail.
pub const IMIP_SOURCE_KIND: &str = "imip";

/// One event with where it came from: `None` for a server event.
#[derive(Debug, Clone, PartialEq)]
pub struct Sourced {
    pub event: Event,
    pub source: Option<CalendarEventSource>,
    /// The occurrences of an invitation mail's series cancelled one by one,
    /// which the agenda folds from the account's other mails (PERSO-346).
    pub cancelled_instances: Vec<String>,
}

impl Sourced {
    /// The wire form: the model's own serialisation, plus the source and
    /// the cancelled occurrences.
    pub fn to_wire(&self) -> Result<CalendarEvent> {
        let mut value = serde_json::to_value(&self.event).context("serialising an event")?;
        if let Some(object) = value.as_object_mut() {
            if let Some(source) = &self.source {
                object.insert(
                    "source".into(),
                    serde_json::to_value(source).context("serialising an event source")?,
                );
            }
            if !self.cancelled_instances.is_empty() {
                object.insert(
                    "cancelled_instances".into(),
                    serde_json::to_value(&self.cancelled_instances)
                        .context("serialising the cancelled occurrences")?,
                );
            }
        }
        serde_json::from_value(value).context("an event in its wire form")
    }
}

/// What a view shows besides its range.
#[derive(Debug, Clone, Default)]
pub struct ViewFilter {
    /// Only these calendar ids, when set.
    pub calendars: Option<Vec<String>>,
    /// The hidden calendars' events too.
    pub include_hidden: bool,
}

/// The daemon's own zone and the parse of an IANA name, which the clients
/// share from the neutral model.
pub use crate::calendar_model::{local_zone, parse_zone};

/// The event id of the invitation mail `row_id`.
pub fn imip_event_id(row_id: i64) -> String {
    format!("{IMIP_EVENT_PREFIX}{row_id}")
}

/// The `messages.id` an `imip:` event id names; `None` for a server id.
pub fn imip_row_id(event_id: &str) -> Option<i64> {
    event_id.strip_prefix(IMIP_EVENT_PREFIX)?.parse().ok()
}

/// What the cached copies of one event key say about an invitation mail of
/// that key: the highest `SEQUENCE` they name, their organizer, and
/// whether a newer mail may stand in for them, which holds only while every
/// copy names a `SEQUENCE` and an organizer, the same one, and sits in a
/// shown calendar whose server leaves scheduling to the client
/// ([`crate::calendar_model::Calendar::leaves_scheduling`]).
#[derive(Debug, Clone)]
struct Copies {
    sequence: u32,
    organizer: Option<Person>,
    yields: bool,
}

impl Copies {
    /// One copy at `sequence` organized by `organizer`, in a calendar that
    /// `yields` or not.
    fn of(sequence: Option<u32>, organizer: Option<Person>, yields: bool) -> Copies {
        Copies {
            sequence: sequence.unwrap_or(0),
            yields: yields && sequence.is_some() && organizer.is_some(),
            organizer,
        }
    }

    /// The copies of `self` and `other` together.
    fn join(&self, other: &Copies) -> Copies {
        let lower = |address: Option<&str>| address.map(str::to_ascii_lowercase);
        let same = match (&self.organizer, &other.organizer) {
            (Some(one), Some(other)) => {
                one.email.eq_ignore_ascii_case(&other.email)
                    && lower(one.sent_by.as_deref()) == lower(other.sent_by.as_deref())
            }
            _ => false,
        };
        Copies {
            sequence: self.sequence.max(other.sequence),
            organizer: self.organizer.clone(),
            yields: self.yields && other.yields && same,
        }
    }

    /// Whether the invitation mail `event`, which `sender` mailed, may
    /// stand in for these copies: they yield, it is newer, and its sender
    /// speaks for their organizer.
    fn yield_to(&self, event: &Event, sender: Option<&str>) -> bool {
        let speaks = sender
            .zip(self.organizer.as_ref())
            .is_some_and(|(sender, copy)| {
                let organizer = event.organizer.as_ref().map(|p| p.email.as_str());
                crate::calendar_sync::organizer_mismatch(sender, organizer, copy).is_none()
            });
        self.yields
            && speaks
            && !event.is_organizer
            && event.sequence.is_some_and(|mail| mail > self.sequence)
    }
}

/// The events of `accounts` in `range`, seen from `viewer`, merged, deduped and
/// sorted by start (all-day first on a day, then by summary and id).
///
/// The server events are what the cache holds: a range beyond the cache
/// window answers whatever the cache still has there, which is nothing once a
/// sync has moved the window past it.
pub fn view(
    accounts: &[&AccountConfig],
    range: CalendarWindow,
    viewer: Tz,
    filter: &ViewFilter,
) -> Result<Vec<Sourced>> {
    let mut server: Vec<(Sourced, bool)> = Vec::new();
    // Each invitation mail's event, whether its calendar is shown, and the
    // sender who may speak for it.
    let mut imip: Vec<(Sourced, bool, Option<String>)> = Vec::new();
    // Each key the cached server events carry, with what its copies say.
    let mut held: HashMap<EventKey, Copies> = HashMap::new();
    for account in accounts {
        let name = account.name.as_str();
        let store = open_store(name)?;
        if has_backend(account) {
            let calendars = cache::list_calendars(&store, name)?;
            let yields = |id: &str| {
                calendars
                    .iter()
                    .find(|calendar| calendar.id == id)
                    .is_some_and(|calendar| calendar.visible && calendar.leaves_scheduling)
            };
            for version in cache::event_versions(&store, name)? {
                let copy = Copies::of(
                    version.sequence,
                    version.organizer,
                    yields(&version.calendar),
                );
                let key = version.key;
                // A series invitation carries no RECURRENCE-ID, and the cache
                // holds a series' occurrences but never its master: any
                // occurrence of the UID takes the series' key too.
                if key.recurrence_id.is_some() {
                    held.entry(EventKey::new(&key.uid, None))
                        .and_modify(|held| *held = held.join(&copy))
                        .or_insert_with(|| copy.clone());
                }
                held.entry(key)
                    .and_modify(|held| *held = held.join(&copy))
                    .or_insert(copy);
            }
            let visible: Vec<(String, bool)> = calendars
                .iter()
                .map(|calendar| (calendar.id.clone(), calendar.visible))
                .collect();
            for event in cache::events_in_range(&store, &[name], range, viewer, false)? {
                let shown = visible
                    .iter()
                    .find(|(id, _)| *id == event.calendar)
                    .is_none_or(|(_, shown)| *shown);
                server.push((
                    Sourced {
                        event,
                        source: None,
                        cancelled_instances: Vec::new(),
                    },
                    shown,
                ));
            }
        }
        let shown = cache::calendar_visible(&store, name, IMIP_CALENDAR_ID)?;
        let mut skipped: Option<Vec<String>> = None;
        for sourced in imip_events(&store, account, viewer) {
            if !sourced.event.overlaps(&range, viewer) {
                continue;
            }
            // Read for a mail that may be newer than a server copy alone.
            let row = sourced.source.as_ref().map(|source| source.row_id);
            let sender = match row {
                Some(row) if !sourced.event.is_organizer && sourced.event.sequence.is_some() => {
                    let skipped = skipped.get_or_insert_with(|| {
                        crate::calendar_sync::skipped_folders(&store, account)
                    });
                    crate::store::read::find_by_id(&store, row)?.and_then(|message| {
                        crate::calendar_sync::mail_sender(
                            &message.mailbox,
                            message.from.as_deref(),
                            skipped,
                        )?
                        .ok()
                    })
                }
                _ => None,
            };
            imip.push((sourced, shown, sender));
        }
    }

    let mut merged = server;
    let mut taken: HashSet<EventKey> = HashSet::new();
    // The keys whose invitation mail is newer than every server copy.
    let mut superseded: HashSet<EventKey> = HashSet::new();
    for (sourced, shown, sender) in imip {
        // An invitation with no UID cannot be matched, and keeps its row.
        if !sourced.event.uid.starts_with("row:") {
            let key = sourced.event.dedup_key();
            if let Some(copies) = held.get(&key) {
                // The account's own sent copy never stands in for the
                // server's, nor does a mail of hidden invitations.
                let newer = shown && copies.yield_to(&sourced.event, sender.as_deref());
                if !newer {
                    continue;
                }
                superseded.insert(key.clone());
            }
            if !taken.insert(key) {
                continue;
            }
        }
        merged.push((sourced, shown));
    }
    merged.retain(|(sourced, _)| {
        let event = &sourced.event;
        sourced.source.is_some()
            || !(superseded.contains(&event.dedup_key())
                || superseded.contains(&EventKey::new(&event.uid, None)))
    });

    let mut events: Vec<Sourced> = merged
        .into_iter()
        .filter(|(_, shown)| filter.include_hidden || *shown)
        .map(|(sourced, _)| sourced)
        .filter(|sourced| {
            filter
                .calendars
                .as_ref()
                .is_none_or(|ids| ids.contains(&sourced.event.calendar))
        })
        .collect();
    events.sort_by(|a, b| {
        let key = |e: &Event| (e.utc_interval(viewer).0, !e.is_all_day());
        key(&a.event)
            .cmp(&key(&b.event))
            .then_with(|| a.event.summary.cmp(&b.event.summary))
            .then_with(|| a.event.account.cmp(&b.event.account))
            .then_with(|| a.event.id.cmp(&b.event.id))
    });
    Ok(events)
}

/// One event of `account` by its id: a cached server event, a series master
/// the series cache holds (what a change to the whole series is read
/// against), or the event of an invitation mail (`imip:<row_id>`). `None`
/// when none knows it.
pub fn get(account: &AccountConfig, id: &str, viewer: Tz) -> Result<Option<Sourced>> {
    let store = open_store(&account.name)?;
    if let Some(row_id) = imip_row_id(id) {
        return Ok(imip_events(&store, account, viewer)
            .into_iter()
            .find(|sourced| sourced.source.as_ref().map(|s| s.row_id) == Some(row_id)));
    }
    let event = match cache::get_event(&store, &account.name, id)? {
        Some(event) => Some(event),
        None => cache::get_series(&store, &account.name, id)?
            .and_then(|series| series.master)
            .map(|master| *master),
    };
    Ok(event.map(|event| Sourced {
        event,
        source: None,
        cancelled_instances: Vec::new(),
    }))
}

/// The series `event` is an occurrence of, as `event.get` answers it: the
/// master's id, with its summary and rule when the series cache holds them;
/// a series master's own. `None` for an event in no series.
pub fn series(account: &AccountConfig, event: &Event) -> Result<Option<CalendarSeries>> {
    let master_id = match (event.series_master_id.as_deref(), event.kind) {
        (Some(master_id), _) => master_id,
        (None, EventKind::SeriesMaster) => event.id.as_str(),
        (None, _) => return Ok(None),
    };
    let store = open_store(&account.name)?;
    let cached = cache::get_series(&store, &account.name, master_id)?;
    let recurrence = cached
        .as_ref()
        .and_then(|series| series.recurrence.as_ref())
        .map(|rule| serde_json::to_value(rule).and_then(serde_json::from_value))
        .transpose()
        .context("a series rule in its wire form")?;
    Ok(Some(CalendarSeries {
        master_id: master_id.to_string(),
        summary: cached
            .and_then(|series| series.master)
            .map(|master| master.summary)
            .filter(|summary| !summary.trim().is_empty()),
        recurrence,
    }))
}

/// Whether `account` has any invitation mail, which gives it the virtual
/// invitation calendar in `calendar.list`.
pub fn has_invitations(store: &Store, account: &str) -> bool {
    crate::store::read::list_invites(store, account).is_ok_and(|rows| !rows.is_empty())
}

/// The store of `account` to read from, on a connection of its runtime's read
/// pool in the daemon.
fn open_store(account: &str) -> Result<crate::store::pool::Reader> {
    crate::store::pool::read_store(&crate::config::store_path(account))
        .with_context(|| format!("opening the store of {account}"))
}

/// The iMIP agenda of `account`, each row converted and sourced. A row with
/// no usable start is left out: a view has nowhere to place it.
pub fn imip_events(store: &Store, account: &AccountConfig, viewer: Tz) -> Vec<Sourced> {
    let blobs = BlobStore::for_account(&account.name);
    let self_address = crate::parse::extract_email_address(&account.default_from);
    let binned = crate::calendar_sync::skipped_folders(store, account);
    crate::agenda::load_events_for_account(store, &blobs, &account.name, &self_address, &binned)
        .iter()
        .filter_map(|row| {
            let event = imip_event(row, &account.name, viewer)?;
            // The copy's own selector, UID included when its mailbox holds a
            // twin (PERSO-340), so the mail opened from the event is this one.
            let selector = match crate::store::read::find_by_id(store, row.row_id) {
                Ok(Some(message)) => crate::selector::of_row(store, &account.name, &message)
                    .unwrap_or_else(|err| {
                        warn!(
                            "[calendar] {}: the copies of the invitation row {}: {err:#}",
                            account.name, row.row_id
                        );
                        crate::selector::Selector::for_message(&account.name, &message)
                    })
                    .to_string(),
                Ok(None) => String::new(),
                Err(err) => {
                    warn!(
                        "[calendar] {}: reading the invitation row {}: {err:#}",
                        account.name, row.row_id
                    );
                    String::new()
                }
            };
            Some(Sourced {
                event,
                source: Some(CalendarEventSource {
                    kind: IMIP_SOURCE_KIND.into(),
                    row_id: row.row_id,
                    selector,
                    subject: row.subject.clone(),
                }),
                cancelled_instances: row.event.cancelled_instances.clone(),
            })
        })
        .collect()
}

/// The event an invitation payload `ics` the account organised would put on
/// its agenda at row `row_id`: what an update just sent looks like before
/// its sent copy is filed (PERSO-204). `None` when the payload has no
/// usable start.
pub fn organised_from_ics(
    ics: &[u8],
    row_id: i64,
    subject: &str,
    account: &str,
    viewer: Tz,
) -> Option<Sourced> {
    let row = AgendaEvent {
        row_id,
        event: crate::calendar::event_frontmatter(&crate::calendar::parse_ics(ics)?),
        subject: subject.to_string(),
        start_sort: String::new(),
        end_sort: String::new(),
        start_display: String::new(),
        is_organizer: true,
        cancelled: false,
    };
    Some(Sourced {
        event: imip_event(&row, account, viewer)?,
        source: Some(CalendarEventSource {
            kind: IMIP_SOURCE_KIND.into(),
            row_id,
            selector: String::new(),
            subject: subject.to_string(),
        }),
        cancelled_instances: Vec::new(),
    })
}

/// One agenda row as a neutral event of the virtual invitation calendar.
///
/// The agenda's start and end strings come in three forms
/// (`crate::calendar::format_date_perhaps_time`): RFC 3339 with an offset,
/// whose zone the mail named but the row no longer carries, so the event is
/// labelled UTC with exact instants; an offset-less wall-clock time, a
/// floating time read in `viewer`'s zone; and a midnight or a bare date, an
/// all-day event whose end is already exclusive (a missing or empty end makes
/// it one day long). `None` when the start is missing or unreadable.
pub fn imip_event(row: &AgendaEvent, account: &str, viewer: Tz) -> Option<Event> {
    let fm = &row.event;
    let start = parse_stamp(fm.start.as_deref()?)?;
    let end = fm.end.as_deref().and_then(parse_stamp);
    let time = match start {
        Stamp::Date(start) => {
            let end = match end {
                Some(Stamp::Date(end)) if end > start => end,
                _ => start.succ_opt()?,
            };
            EventTime::all_day(start, end).ok()?
        }
        Stamp::Instant(start) => {
            let end = end
                .and_then(|end| end.instant(viewer))
                .filter(|end| *end >= start)
                .unwrap_or(start);
            EventTime::timed(start, end, "UTC").ok()?
        }
        Stamp::Floating(local) => {
            let start = Stamp::Floating(local).instant(viewer)?;
            let end = end
                .and_then(|end| end.instant(viewer))
                .filter(|end| *end >= start)
                .unwrap_or(start);
            EventTime::timed(start, end, viewer.name()).ok()?
        }
    };

    let own_response = if row.is_organizer {
        OwnResponse::Organizer
    } else {
        match fm.rsvp.as_str() {
            "accepted" => OwnResponse::Accepted,
            "tentative" => OwnResponse::Tentative,
            "declined" => OwnResponse::Declined,
            _ => OwnResponse::NeedsAction,
        }
    };
    let show_as = match own_response {
        OwnResponse::Declined => ShowAs::Free,
        OwnResponse::Tentative => ShowAs::Tentative,
        _ => ShowAs::Busy,
    };
    let summary = fm
        .summary
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| row.subject.clone());
    let recurrence = Some(fm.recurrence.clone()).filter(|r| !r.is_empty());
    // A mail about one occurrence names its RECURRENCE-ID, which iMIP sends
    // only for an occurrence changed apart from its series, and a mail about
    // the whole series its rule.
    let kind = if fm.recurrence_id.is_some() {
        EventKind::Exception
    } else if recurrence.is_some() {
        EventKind::SeriesMaster
    } else {
        EventKind::Single
    };
    Some(Event {
        account: account.to_string(),
        calendar: IMIP_CALENDAR_ID.to_string(),
        id: imip_event_id(row.row_id),
        uid: fm
            .uid
            .clone()
            .filter(|uid| !uid.trim().is_empty())
            .unwrap_or_else(|| format!("row:{}", row.row_id)),
        recurrence_id: fm.recurrence_id.clone(),
        series_master_id: None,
        kind,
        summary,
        time,
        location: fm.location.clone().filter(|l| !l.is_empty()),
        body: None,
        organizer: fm
            .organizer
            .as_deref()
            .map(strip_mailto)
            .filter(|email| !email.is_empty())
            .map(|email| Person {
                name: None,
                email: email.to_string(),
                sent_by: None,
            }),
        attendees: fm
            .attendees
            .iter()
            .map(|attendee| Attendee {
                name: None,
                email: strip_mailto(&attendee.address).to_string(),
                role: AttendeeRole::Required,
                status: match attendee.status.as_str() {
                    "accepted" => ResponseStatus::Accepted,
                    "tentative" => ResponseStatus::Tentative,
                    "declined" => ResponseStatus::Declined,
                    _ => ResponseStatus::NeedsAction,
                },
                proposed_time: None,
            })
            .collect(),
        own_response,
        recurrence,
        reminder: None,
        online_meeting_url: None,
        is_online_meeting: false,
        online_meeting_provider: None,
        sensitivity: Sensitivity::Normal,
        show_as,
        cancelled: row.cancelled,
        is_organizer: row.is_organizer,
        last_modified: None,
        web_link: None,
        allow_new_time_proposals: true,
        response_requested: true,
        transaction_id: None,
        sequence: Some(fm.sequence),
    })
}

fn strip_mailto(address: &str) -> &str {
    let trimmed = address.trim();
    trimmed
        .strip_prefix("mailto:")
        .or_else(|| trimmed.strip_prefix("MAILTO:"))
        .unwrap_or(trimmed)
}

/// One agenda timestamp, in the form it was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stamp {
    Instant(DateTime<Utc>),
    Floating(NaiveDateTime),
    Date(NaiveDate),
}

impl Stamp {
    /// The instant it names, a floating time and a date read in `viewer`.
    fn instant(self, viewer: Tz) -> Option<DateTime<Utc>> {
        let local = match self {
            Stamp::Instant(instant) => return Some(instant),
            Stamp::Floating(local) => local,
            Stamp::Date(date) => date.and_time(NaiveTime::MIN),
        };
        crate::calendar::resolve_local(&viewer, &local).map(|zoned| zoned.with_timezone(&Utc))
    }
}

fn parse_stamp(raw: &str) -> Option<Stamp> {
    let raw = raw.trim();
    if let Ok(instant) = DateTime::parse_from_rfc3339(raw) {
        return Some(Stamp::Instant(instant.with_timezone(&Utc)));
    }
    if let Ok(local) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S") {
        return Some(if local.time() == NaiveTime::MIN {
            Stamp::Date(local.date())
        } else {
            Stamp::Floating(local)
        });
    }
    NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .ok()
        .map(Stamp::Date)
}

/// The window a view of `start..end` covers, refusing an empty or inverted
/// range and one longer than [`MAX_VIEW_DAYS`].
pub fn range(start: DateTime<Utc>, end: DateTime<Utc>) -> Result<CalendarWindow, String> {
    if end <= start {
        return Err("end must come after start".into());
    }
    if end - start > Duration::days(MAX_VIEW_DAYS) {
        return Err(format!("a view spans at most {MAX_VIEW_DAYS} days"));
    }
    Ok(CalendarWindow { start, end })
}

/// The longest range one `calendar.view` answers: a little over the cache
/// window, so a client can ask for all of it at once.
pub const MAX_VIEW_DAYS: i64 = 400;

#[cfg(test)]
mod tests {
    /// `calendar.view` and `event.get` read every store through the
    /// runtime's read pool: once warm, a call opens no store and prepares no
    /// statement.
    #[test]
    fn a_view_and_an_event_borrow_the_pool_and_prepare_nothing() {
        let _alice = crate::daemon::methods::pooled::alice();
        let alice = AccountConfig {
            name: "alice".to_string(),
            ..Default::default()
        };
        let range = CalendarWindow {
            start: "2026-01-01T00:00:00Z".parse().unwrap(),
            end: "2026-12-31T00:00:00Z".parse().unwrap(),
        };
        let viewer = chrono_tz::Europe::Berlin;
        let counts = crate::daemon::methods::pooled::second_run(|| {
            view(&[&alice], range.clone(), viewer, &ViewFilter::default()).unwrap()
        });
        assert_eq!(counts, (0, 0), "(opens, prepares) of a warm calendar.view");
        let counts =
            crate::daemon::methods::pooled::second_run(|| get(&alice, "absent", viewer).unwrap());
        assert_eq!(counts, (0, 0), "(opens, prepares) of a warm event.get");
    }

    use super::*;
    use mp_protocol::calendar::{EventAttendee, EventFrontmatter};

    fn row(start: Option<&str>, end: Option<&str>) -> AgendaEvent {
        AgendaEvent {
            row_id: 42,
            event: EventFrontmatter {
                uid: Some("uid-1@example.com".into()),
                method: Some("REQUEST".into()),
                summary: Some("LOC Day planning".into()),
                start: start.map(str::to_string),
                end: end.map(str::to_string),
                location: Some("Room 4.12".into()),
                organizer: Some("mailto:chair@tum.de".into()),
                rsvp: "tentative".into(),
                attendees: vec![EventAttendee {
                    address: "alpha@example.com".into(),
                    status: "tentative".into(),
                }],
                ..EventFrontmatter::default()
            },
            subject: "Invitation: LOC Day planning".into(),
            ..AgendaEvent::default()
        }
    }

    fn utc(y: i32, mo: u32, d: u32, h: u32) -> DateTime<Utc> {
        use chrono::TimeZone;
        Utc.with_ymd_and_hms(y, mo, d, h, 0, 0).unwrap()
    }

    #[test]
    fn a_zoned_invitation_keeps_its_instants_labelled_utc() {
        let event = imip_event(
            &row(
                Some("2026-07-20T14:00:00+02:00"),
                Some("2026-07-20T15:00:00+02:00"),
            ),
            "alpha",
            chrono_tz::Europe::Berlin,
        )
        .unwrap();
        assert_eq!(
            event.time,
            EventTime::timed(utc(2026, 7, 20, 12), utc(2026, 7, 20, 13), "UTC").unwrap()
        );
        assert_eq!(event.id, "imip:42");
        assert_eq!(event.calendar, IMIP_CALENDAR_ID);
        assert_eq!(event.uid, "uid-1@example.com");
        assert_eq!(event.summary, "LOC Day planning");
        assert_eq!(event.organizer.unwrap().email, "chair@tum.de");
        assert_eq!(event.own_response, OwnResponse::Tentative);
        assert_eq!(event.show_as, ShowAs::Tentative);
        assert_eq!(event.attendees[0].status, ResponseStatus::Tentative);
    }

    /// A mail about one occurrence is a changed one, since iMIP names an
    /// occurrence only to change it; a mail with a rule is the series, and
    /// any other a single event.
    #[test]
    fn an_invitations_kind_follows_its_recurrence_id_and_rule() {
        let kind = |recurrence_id: Option<&str>, rule: &str| {
            let mut row = row(Some("2026-07-20T09:00:00Z"), None);
            row.event.recurrence_id = recurrence_id.map(str::to_string);
            row.event.recurrence = rule.to_string();
            imip_event(&row, "alpha", Tz::UTC).unwrap().kind
        };
        assert_eq!(
            kind(Some("2026-07-20T09:00:00Z"), "Weekly on Monday"),
            EventKind::Exception
        );
        assert_eq!(kind(None, "Weekly on Monday"), EventKind::SeriesMaster);
        assert_eq!(kind(None, ""), EventKind::Single);
    }

    #[test]
    fn a_floating_time_is_read_in_the_viewers_zone() {
        let event = imip_event(
            &row(Some("2026-07-20T09:00:00"), None),
            "alpha",
            chrono_tz::Europe::Berlin,
        )
        .unwrap();
        assert_eq!(
            event.time,
            EventTime::timed(utc(2026, 7, 20, 7), utc(2026, 7, 20, 7), "Europe/Berlin").unwrap()
        );
    }

    #[test]
    fn a_midnight_or_a_date_is_an_all_day_event_with_an_exclusive_end() {
        let day = |d| NaiveDate::from_ymd_opt(2026, 7, d).unwrap();
        let two_days = imip_event(
            &row(Some("2026-07-20T00:00:00"), Some("2026-07-22T00:00:00")),
            "alpha",
            Tz::UTC,
        )
        .unwrap();
        assert_eq!(two_days.time, EventTime::all_day(day(20), day(22)).unwrap());
        let no_end = imip_event(&row(Some("2026-07-20"), None), "alpha", Tz::UTC).unwrap();
        assert_eq!(no_end.time, EventTime::all_day(day(20), day(21)).unwrap());
    }

    #[test]
    fn an_invitation_without_a_start_or_a_uid() {
        assert!(imip_event(&row(None, None), "alpha", Tz::UTC).is_none());
        let mut nameless = row(Some("2026-07-20T09:00:00Z"), None);
        nameless.event.uid = None;
        nameless.event.summary = None;
        nameless.is_organizer = true;
        let event = imip_event(&nameless, "alpha", Tz::UTC).unwrap();
        assert_eq!(event.uid, "row:42");
        assert_eq!(event.summary, "Invitation: LOC Day planning");
        assert_eq!(event.own_response, OwnResponse::Organizer);
    }

    #[test]
    fn an_imip_id_names_its_row() {
        assert_eq!(imip_row_id(&imip_event_id(7)), Some(7));
        assert_eq!(imip_row_id("AAMkADev1"), None);
        assert_eq!(imip_row_id("imip:x"), None);
    }

    #[test]
    fn a_sourced_event_carries_its_source_on_the_wire() {
        let event = imip_event(&row(Some("2026-07-20T09:00:00Z"), None), "alpha", Tz::UTC).unwrap();
        let sourced = Sourced {
            event,
            source: Some(CalendarEventSource {
                kind: IMIP_SOURCE_KIND.into(),
                row_id: 42,
                selector: "mp://alpha/inbox/x@example.com".into(),
                subject: "Invitation".into(),
            }),
            cancelled_instances: Vec::new(),
        };
        let wire = sourced.to_wire().unwrap();
        assert_eq!(wire.own_response, "tentative");
        assert_eq!(wire.source.unwrap().row_id, 42);
    }

    #[test]
    fn a_range_must_be_ordered_and_bounded() {
        assert!(range(utc(2026, 7, 20, 0), utc(2026, 7, 21, 0)).is_ok());
        assert!(range(utc(2026, 7, 20, 0), utc(2026, 7, 20, 0)).is_err());
        assert!(range(utc(2026, 7, 20, 0), utc(2028, 7, 20, 0)).is_err());
    }

    /// The copies of one key yield to a newer mail only while every one of
    /// them does: a copy from a server that names no SEQUENCE (Graph, EWS)
    /// or that schedules, or one that names no organizer, keeps the key
    /// whatever another copy of it says, and so do copies that name
    /// different organizers, or the same one with different SENT-BYs; the
    /// highest SEQUENCE is the one a mail must pass.
    #[test]
    fn copies_yield_only_while_every_copy_does() {
        let person = |email: &str, sent_by: Option<&str>| {
            Some(Person {
                name: None,
                email: email.into(),
                sent_by: sent_by.map(str::to_string),
            })
        };
        let ada = || person("ada@example.com", None);
        let caldav = Copies::of(Some(3), ada(), true);
        assert!(caldav.yields);
        assert!(!Copies::of(Some(3), None, true).yields);
        assert!(!caldav.join(&Copies::of(None, ada(), true)).yields);
        assert!(!caldav.join(&Copies::of(Some(1), ada(), false)).yields);
        assert!(
            !caldav
                .join(&Copies::of(Some(1), person("eve@example.com", None), true))
                .yields
        );
        assert!(
            !caldav
                .join(&Copies::of(
                    Some(1),
                    person("ada@example.com", Some("eve@example.com")),
                    true
                ))
                .yields
        );
        let both = caldav.join(&Copies::of(Some(5), person("ADA@example.com", None), true));
        assert!(both.yields);
        assert_eq!(both.sequence, 5);
    }
}
