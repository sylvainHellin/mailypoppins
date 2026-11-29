//! A CalDAV resource as neutral events (PERSO-257): one `VCALENDAR` holds a
//! single event, or a series master with the overrides of its changed
//! occurrences (`RECURRENCE-ID`), all sharing one `UID`.
//!
//! The server does not expand a series, so this module does, over the
//! window a sync reads: the master's `RRULE` through the rrule crate, its
//! `RDATE`s added, its `EXDATE`s taken out, and each occurrence an override
//! names replaced by that override. An override moved into the window from
//! an occurrence outside it is kept; one whose occurrence an `EXDATE` took
//! out is not. `DTSTART` always counts as the first occurrence (RFC 5545
//! 3.8.5.3), whether or not the rule places it.
//!
//! Ids: a single event and a series master are named by the resource's
//! href path, and an occurrence by that path, `#` and its `RECURRENCE-ID`
//! in UTC (`20261222T020000Z`) or as a date (`20261222`) for an all-day
//! series, so a write finds the resource and the occurrence in it from the
//! id alone ([`split_id`]).

use std::collections::HashSet;

use anyhow::{anyhow, Result};
use chrono::{DateTime, Duration, NaiveDate, SecondsFormat, Utc};
use chrono_tz::Tz;
use log::warn;

use super::ical::{self, Component, DateValue, Property};
use crate::calendar_backend::SeriesInfo;
use crate::calendar_model::{
    Attendee, AttendeeRole, CalendarWindow, Event, EventKind, EventTime, OwnResponse, Person,
    Recurrence, ResponseStatus, Sensitivity, ShowAs,
};

/// The most occurrences one series yields over a window: a daily series
/// over thirteen months is about 400.
const MAX_OCCURRENCES: u16 = 2000;

/// The property mp stamps a create with, so a retry finds what a first try
/// made (`event.create`'s transaction id).
pub const TRANSACTION_PROPERTY: &str = "X-MAILYPOPPINS-TRANSACTION";

/// The resource href and the occurrence key an event id names.
pub fn split_id(id: &str) -> (&str, Option<&str>) {
    match id.rsplit_once('#') {
        Some((href, key)) if is_key(key) => (href, Some(key)),
        _ => (id, None),
    }
}

/// Whether `key` is an occurrence key: `YYYYMMDD` or `YYYYMMDDTHHMMSSZ`.
fn is_key(key: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match key.len() {
        8 => digits(key),
        16 => digits(&key[..8]) && &key[8..9] == "T" && digits(&key[9..15]) && &key[15..] == "Z",
        _ => false,
    }
}

/// The id of the occurrence `key` of the resource `href`.
pub fn occurrence_id(href: &str, key: &str) -> String {
    format!("{href}#{key}")
}

/// One occurrence's place in its series: its original start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Original {
    Date(NaiveDate),
    At(DateTime<Utc>),
}

impl Original {
    /// The key in an event id.
    pub fn key(self) -> String {
        match self {
            Original::Date(date) => ical::date_value(date),
            Original::At(at) => ical::utc_value(at),
        }
    }

    /// The neutral model's `RECURRENCE-ID`: RFC 3339 in UTC, or the date.
    pub fn neutral(self) -> String {
        match self {
            Original::Date(date) => date.to_string(),
            Original::At(at) => at.to_rfc3339_opts(SecondsFormat::Secs, true),
        }
    }

    /// The original an id's key names.
    pub fn of_key(key: &str) -> Option<Original> {
        if key.len() == 8 {
            return NaiveDate::parse_from_str(key, "%Y%m%d")
                .ok()
                .map(Original::Date);
        }
        chrono::NaiveDateTime::parse_from_str(key.strip_suffix('Z')?, "%Y%m%dT%H%M%S")
            .ok()
            .map(|at| Original::At(at.and_utc()))
    }

    /// The original a `RECURRENCE-ID`, `EXDATE` or `RDATE` value names.
    pub fn of_value(value: &DateValue, host: Tz) -> Original {
        match value {
            DateValue::Date(date) => Original::Date(*date),
            other => Original::At(other.instant(host)),
        }
    }
}

/// What one resource gives a window: its events there, and its series when
/// it is one.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Expanded {
    pub events: Vec<Event>,
    pub series: Option<SeriesInfo>,
}

/// Who the user is on the server: the addresses its principal's
/// `calendar-user-address-set` names, and the login name when it is an
/// address, lower case.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Me {
    pub addresses: Vec<String>,
}

impl Me {
    pub fn is(&self, address: &str) -> bool {
        self.addresses
            .iter()
            .any(|own| own.eq_ignore_ascii_case(address.trim()))
    }

    /// The address the user organizes with: the first one.
    pub fn address(&self) -> Option<&str> {
        self.addresses.first().map(String::as_str)
    }
}

/// Where a resource sits and how its floating times read.
pub struct Context<'a> {
    pub account: &'a str,
    pub calendar: &'a str,
    pub href: &'a str,
    pub me: &'a Me,
    /// The zone a floating time, and an unknown `TZID`, are read in.
    pub host: Tz,
}

/// The `VEVENT`s of `calendar`: the master (the one without
/// `RECURRENCE-ID`), when there is one, and the overrides.
pub fn parts(calendar: &Component) -> (Option<&Component>, Vec<&Component>) {
    let mut master = None;
    let mut overrides = Vec::new();
    for event in calendar.children("VEVENT") {
        if event.prop("RECURRENCE-ID").is_some() {
            overrides.push(event);
        } else if master.is_none() {
            master = Some(event);
        }
    }
    (master, overrides)
}

/// Whether the master repeats.
pub fn repeats(master: &Component) -> bool {
    master.prop("RRULE").is_some() || master.prop("RDATE").is_some()
}

/// The resource `calendar` of `ctx` as the events of `window`, and its
/// series when it is one.
pub fn expand(ctx: &Context<'_>, calendar: &Component, window: CalendarWindow) -> Result<Expanded> {
    let (master, overrides) = parts(calendar);
    let Some(master) = master else {
        // An attendee invited to some occurrences only holds their
        // overrides: each hangs from the resource, so a sync that drops the
        // resource drops them, though the series cache holds no master.
        let mut events = Vec::new();
        for part in overrides {
            let original = original_of(part, ctx.host)
                .ok_or_else(|| anyhow!("an override without a readable RECURRENCE-ID"))?;
            let mut event = event_of(ctx, part, &occurrence_id(ctx.href, &original.key()))?;
            event.kind = EventKind::Exception;
            event.recurrence_id = Some(original.neutral());
            event.series_master_id = Some(ctx.href.to_string());
            if event.overlaps(&window, ctx.host) {
                events.push(event);
            }
        }
        return Ok(Expanded {
            events,
            series: None,
        });
    };
    if !repeats(master) {
        let event = event_of(ctx, master, ctx.href)?;
        let events = if event.overlaps(&window, ctx.host) {
            vec![event]
        } else {
            Vec::new()
        };
        return Ok(Expanded {
            events,
            series: None,
        });
    }
    let series = series_of(ctx, master)?;
    let template = series
        .master
        .as_deref()
        .cloned()
        .ok_or_else(|| anyhow!("no master"))?;
    let removed: HashSet<Original> = master
        .props("EXDATE")
        .flat_map(DateValue::list_of)
        .map(|value| Original::of_value(&value, ctx.host))
        .collect();
    let mut events = Vec::new();
    let mut overridden: HashSet<Original> = HashSet::new();
    for part in &overrides {
        let Some(original) = original_of(part, ctx.host) else {
            warn!(
                "[calendar] {}: an override of {} has no readable RECURRENCE-ID",
                ctx.account, ctx.href
            );
            continue;
        };
        overridden.insert(original);
        if removed.contains(&original) {
            continue;
        }
        let mut event = event_of(ctx, part, &occurrence_id(ctx.href, &original.key()))?;
        event.kind = EventKind::Exception;
        event.recurrence_id = Some(original.neutral());
        event.series_master_id = Some(ctx.href.to_string());
        event.recurrence = template.recurrence.clone();
        if event.overlaps(&window, ctx.host) {
            events.push(event);
        }
    }
    let length = duration_of(&template.time);
    for original in occurrences(master, ctx.host, window, length)? {
        if overridden.contains(&original) || removed.contains(&original) {
            continue;
        }
        let event = occurrence(&template, ctx.href, original, length)?;
        if event.overlaps(&window, ctx.host) {
            events.push(event);
        }
    }
    events.sort_by_key(|event| event.utc_interval(ctx.host).0);
    Ok(Expanded {
        events,
        series: Some(series),
    })
}

/// The occurrence `original` of the resource `calendar`: its override, or
/// the occurrence the master's rule places; `None` when the resource holds
/// neither.
pub fn occurrence_of(
    ctx: &Context<'_>,
    calendar: &Component,
    original: Original,
) -> Result<Option<Event>> {
    let (master, overrides) = parts(calendar);
    let id = occurrence_id(ctx.href, &original.key());
    let series = match master.filter(|master| repeats(master)) {
        Some(master) => Some(series_of(ctx, master)?),
        None => None,
    };
    let template = series.as_ref().and_then(|series| series.master.as_deref());
    if let Some(part) = overrides
        .into_iter()
        .find(|part| original_of(part, ctx.host) == Some(original))
    {
        let mut event = event_of(ctx, part, &id)?;
        event.kind = EventKind::Exception;
        event.recurrence_id = Some(original.neutral());
        event.series_master_id = Some(ctx.href.to_string());
        event.recurrence = template.and_then(|master| master.recurrence.clone());
        return Ok(Some(event));
    }
    match template {
        Some(template) => {
            let length = duration_of(&template.time);
            Ok(Some(occurrence(template, ctx.href, original, length)?))
        }
        None => Ok(None),
    }
}

/// The occurrence `original` of the series whose master is `template`, as
/// the rule places it.
pub fn occurrence(
    template: &Event,
    href: &str,
    original: Original,
    length: Duration,
) -> Result<Event> {
    let time = match (original, &template.time) {
        (Original::Date(date), EventTime::AllDay { .. }) => {
            EventTime::all_day(date, date + Duration::days(length.num_days().max(1)))?
        }
        (Original::At(at), EventTime::Timed { zone, .. }) => {
            EventTime::timed(at, at + length, zone)?
        }
        _ => return Err(anyhow!("an occurrence of another kind than its series")),
    };
    let mut event = template.clone();
    event.id = occurrence_id(href, &original.key());
    event.kind = EventKind::Occurrence;
    event.recurrence_id = Some(original.neutral());
    event.series_master_id = Some(href.to_string());
    event.time = time;
    Ok(event)
}

/// How long an event lasts.
pub fn duration_of(time: &EventTime) -> Duration {
    match time {
        EventTime::Timed { start, end, .. } => *end - *start,
        EventTime::AllDay { start, end } => *end - *start,
    }
}

/// The original start an override's `RECURRENCE-ID` names.
pub fn original_of(part: &Component, host: Tz) -> Option<Original> {
    let value = DateValue::of(part.prop("RECURRENCE-ID")?)?;
    Some(Original::of_value(&value, host))
}

/// The series `master` describes: the master as an event, its rule, and
/// the zone it is held in.
pub fn series_of(ctx: &Context<'_>, master: &Component) -> Result<SeriesInfo> {
    let mut event = event_of(ctx, master, ctx.href)?;
    event.kind = EventKind::SeriesMaster;
    let zone = event.time.zone();
    let first = crate::calendar_write::first_day(&event.time, zone.unwrap_or(ctx.host));
    let raw = master.value("RRULE").map(str::to_string);
    let rule = raw.as_deref().and_then(|raw| {
        Recurrence::from_rrule(raw, zone.unwrap_or(chrono_tz::UTC)).map(|rule| {
            let mut rule = rule.anchored(first);
            rule.start = Some(first);
            rule
        })
    });
    event.recurrence = Some(match (&rule, &raw) {
        (Some(rule), _) => rule.describe(),
        (None, Some(raw)) => format!("Repeats ({raw})"),
        (None, None) => "Repeats on chosen dates".to_string(),
    });
    Ok(SeriesInfo {
        master_id: ctx.href.to_string(),
        uid: event.uid.clone(),
        recurrence: rule,
        zone: zone.map(|zone| zone.name().to_string()),
        master: Some(Box::new(event)),
    })
}

/// The originals of `master`'s occurrences whose span may overlap `window`:
/// `DTSTART`, the rule's, and the `RDATE`s, before the `EXDATE`s and the
/// overrides are applied.
fn occurrences(
    master: &Component,
    host: Tz,
    window: CalendarWindow,
    length: Duration,
) -> Result<Vec<Original>> {
    let start = DateValue::of(
        master
            .prop("DTSTART")
            .ok_or_else(|| anyhow!("a series without DTSTART"))?,
    )
    .ok_or_else(|| anyhow!("an unreadable DTSTART"))?;
    let all_day = start.is_date();
    // An all-day series is expanded at UTC midnights, so each occurrence's
    // date is read back unchanged.
    let zone: rrule::Tz = match &start {
        DateValue::Date(_) | DateValue::Utc(_) => rrule::Tz::UTC,
        other => other.zone(host).unwrap_or(host).into(),
    };
    let at = |instant: DateTime<Utc>| instant.with_timezone(&zone);
    let begin = match &start {
        DateValue::Date(date) => date.and_time(chrono::NaiveTime::MIN).and_utc(),
        other => other.instant(host),
    };
    let mut set = rrule::RRuleSet::new(at(begin));
    for rule in master.props("RRULE") {
        let text = until_in_utc(&rule.value, &start, host);
        let parsed = text
            .parse::<rrule::RRule<rrule::Unvalidated>>()
            .and_then(|rule| rule.validate(at(begin)));
        match parsed {
            Ok(rule) => set = set.rrule(rule),
            Err(why) => warn!(
                "[calendar] an RRULE mp cannot expand ({}): {why}",
                rule.value
            ),
        }
    }
    let as_instant = |value: &DateValue| match value {
        DateValue::Date(date) => date.and_time(chrono::NaiveTime::MIN).and_utc(),
        other => other.instant(host),
    };
    let mut originals: Vec<DateTime<Utc>> = vec![begin];
    for value in master.props("RDATE").flat_map(DateValue::list_of) {
        originals.push(as_instant(&value));
    }
    let from = window.start - length.max(Duration::zero()) - Duration::days(1);
    let to = window.end + Duration::days(1);
    if master.prop("RRULE").is_some() {
        let found = set.after(at(from)).before(at(to)).all(MAX_OCCURRENCES);
        if found.limited {
            warn!(
                "[calendar] a series places more than {MAX_OCCURRENCES} occurrences in the \
                 window; the later ones are left out"
            );
        }
        originals.extend(found.dates.iter().map(|date| date.with_timezone(&Utc)));
    }
    originals.retain(|instant| *instant >= from && *instant <= to);
    originals.sort();
    originals.dedup();
    Ok(originals
        .into_iter()
        .map(|instant| {
            if all_day {
                Original::Date(instant.date_naive())
            } else {
                Original::At(instant)
            }
        })
        .collect())
}

/// An `RRULE` value with its `UNTIL` as the rrule crate takes it: in UTC,
/// a local or date `UNTIL` on a timed series read in the series' zone (its
/// last day's end for a date), and a date `UNTIL` on an all-day series as
/// that day's UTC midnight, the instant the series is expanded at.
fn until_in_utc(rule: &str, start: &DateValue, host: Tz) -> String {
    rule.split(';')
        .map(|part| {
            let Some((key, value)) = part.split_once('=') else {
                return part.to_string();
            };
            if !key.trim().eq_ignore_ascii_case("UNTIL") {
                return part.to_string();
            }
            let value = value.trim();
            if value.ends_with(['Z', 'z']) {
                return format!("UNTIL={}", value.to_ascii_uppercase());
            }
            let zone = start.zone(host).unwrap_or(chrono_tz::UTC);
            let instant = if value.len() == 8 {
                let Ok(date) = NaiveDate::parse_from_str(value, "%Y%m%d") else {
                    return part.to_string();
                };
                if start.is_date() {
                    date.and_time(chrono::NaiveTime::MIN).and_utc()
                } else {
                    ical::local_instant(zone, date.and_hms_opt(23, 59, 59).unwrap_or_default())
                }
            } else {
                match chrono::NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S") {
                    Ok(local) => ical::local_instant(zone, local),
                    Err(_) => return part.to_string(),
                }
            };
            format!("UNTIL={}", ical::utc_value(instant))
        })
        .collect::<Vec<_>>()
        .join(";")
}

/// The time a `VEVENT` names: `DTSTART` with `DTEND` or `DURATION`, an
/// all-day event lasting a day when it names neither, a timed one no time.
pub fn time_of(part: &Component, host: Tz) -> Result<EventTime> {
    let start = part
        .prop("DTSTART")
        .and_then(DateValue::of)
        .ok_or_else(|| anyhow!("no readable DTSTART"))?;
    let end = part.prop("DTEND").and_then(DateValue::of);
    let length = part.value("DURATION").and_then(ical::duration);
    match &start {
        DateValue::Date(first) => {
            let last = match (end, length) {
                (Some(DateValue::Date(end)), _) => end,
                (_, Some(length)) => *first + Duration::days(length.num_days().max(1)),
                _ => *first + Duration::days(1),
            };
            let last = if last <= *first {
                *first + Duration::days(1)
            } else {
                last
            };
            Ok(EventTime::all_day(*first, last)?)
        }
        timed => {
            let zone = timed.zone(host).unwrap_or(host);
            let begin = timed.instant(host);
            let finish = match (end, length) {
                (Some(end), _) => end.instant(host),
                (None, Some(length)) => begin + length,
                (None, None) => begin,
            };
            Ok(EventTime::timed(begin, finish.max(begin), zone.name())?)
        }
    }
}

/// One `VEVENT` as an event named `id`, before its place in a series is
/// set.
pub fn event_of(ctx: &Context<'_>, part: &Component, id: &str) -> Result<Event> {
    let uid = part
        .value("UID")
        .filter(|uid| !uid.is_empty())
        .unwrap_or(ctx.href)
        .to_string();
    let time = time_of(part, ctx.host)?;
    let organizer = part.prop("ORGANIZER").and_then(person_of);
    let attendees: Vec<Attendee> = part.props("ATTENDEE").filter_map(attendee_of).collect();
    let is_organizer = organizer.as_ref().is_some_and(|o| ctx.me.is(&o.email));
    let own = part
        .props("ATTENDEE")
        .find(|a| a.address().is_some_and(|address| ctx.me.is(&address)));
    let own_response = if is_organizer {
        OwnResponse::Organizer
    } else {
        match own.and_then(|a| a.param("PARTSTAT")) {
            Some(status) if status.eq_ignore_ascii_case("ACCEPTED") => OwnResponse::Accepted,
            Some(status) if status.eq_ignore_ascii_case("TENTATIVE") => OwnResponse::Tentative,
            Some(status) if status.eq_ignore_ascii_case("DECLINED") => OwnResponse::Declined,
            _ if own.is_some() => OwnResponse::NeedsAction,
            _ => OwnResponse::None,
        }
    };
    let online = part
        .text("X-MICROSOFT-SKYPETEAMSMEETINGURL")
        .or_else(|| part.text("X-GOOGLE-CONFERENCE"));
    Ok(Event {
        account: ctx.account.to_string(),
        calendar: ctx.calendar.to_string(),
        id: id.to_string(),
        uid,
        recurrence_id: None,
        series_master_id: None,
        kind: EventKind::Single,
        summary: part.text("SUMMARY").unwrap_or_default(),
        reminder: reminder_of(part, &time, ctx.host),
        time,
        location: part.text("LOCATION"),
        body: part.text("DESCRIPTION"),
        organizer,
        attendees,
        own_response,
        recurrence: None,
        is_online_meeting: online.is_some(),
        online_meeting_url: online,
        online_meeting_provider: None,
        sensitivity: match part.value("CLASS").map(str::to_ascii_uppercase).as_deref() {
            Some("PRIVATE") => Sensitivity::Private,
            Some("CONFIDENTIAL") => Sensitivity::Confidential,
            _ => Sensitivity::Normal,
        },
        show_as: show_as_of(part),
        cancelled: part
            .value("STATUS")
            .is_some_and(|status| status.eq_ignore_ascii_case("CANCELLED")),
        is_organizer,
        last_modified: part
            .prop("LAST-MODIFIED")
            .and_then(DateValue::of)
            .map(|value| value.instant(chrono_tz::UTC)),
        web_link: None,
        allow_new_time_proposals: !part
            .value("X-MICROSOFT-DISALLOW-COUNTER")
            .is_some_and(|value| value.eq_ignore_ascii_case("TRUE")),
        response_requested: own
            .and_then(|a| a.param("RSVP"))
            .is_none_or(|rsvp| !rsvp.eq_ignore_ascii_case("FALSE")),
        transaction_id: part.value(TRANSACTION_PROPERTY).map(str::to_string),
        sequence: Some(super::itip::sequence_of(part)),
    })
}

/// How the event shows on the user's free/busy: Outlook's busy status when
/// the server keeps it, else `TRANSP`, a tentative `STATUS` reading as
/// tentative.
fn show_as_of(part: &Component) -> ShowAs {
    match part
        .value("X-MICROSOFT-CDO-BUSYSTATUS")
        .map(str::to_ascii_uppercase)
        .as_deref()
    {
        Some("FREE") => return ShowAs::Free,
        Some("TENTATIVE") => return ShowAs::Tentative,
        Some("BUSY") => return ShowAs::Busy,
        Some("OOF") => return ShowAs::Oof,
        Some("WORKINGELSEWHERE") => return ShowAs::WorkingElsewhere,
        _ => {}
    }
    if part
        .value("TRANSP")
        .is_some_and(|transp| transp.eq_ignore_ascii_case("TRANSPARENT"))
    {
        return ShowAs::Free;
    }
    if part
        .value("STATUS")
        .is_some_and(|status| status.eq_ignore_ascii_case("TENTATIVE"))
    {
        return ShowAs::Tentative;
    }
    ShowAs::Busy
}

/// The minutes before the start the first `VALARM` fires, which the daemon
/// reminds of itself: a trigger before the start, or before the end by a
/// length the event's own covers, or at an absolute time before the start.
/// A trigger after the start reminds of nothing mp shows.
fn reminder_of(part: &Component, time: &EventTime, host: Tz) -> Option<u32> {
    let (start, end) = time.utc_interval(host);
    part.children("VALARM").find_map(|alarm| {
        let trigger = alarm.prop("TRIGGER")?;
        let before = if trigger
            .param("VALUE")
            .is_some_and(|v| v.eq_ignore_ascii_case("DATE-TIME"))
        {
            start - DateValue::of(trigger)?.instant(chrono_tz::UTC)
        } else {
            let offset = ical::duration(&trigger.value)?;
            let anchor = match trigger.param("RELATED") {
                Some(related) if related.eq_ignore_ascii_case("END") => end,
                _ => start,
            };
            start - (anchor + offset)
        };
        u32::try_from(before.num_minutes()).ok()
    })
}

/// A calendar address with its `CN` and `SENT-BY` as a person; `None` for
/// another scheme.
fn person_of(property: &Property) -> Option<Person> {
    Some(Person {
        email: property.address()?,
        name: property
            .param("CN")
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string),
        sent_by: property.sent_by(),
    })
}

/// An `ATTENDEE` as the model's attendee; `None` for another scheme than
/// `mailto`.
pub fn attendee_of(property: &Property) -> Option<Attendee> {
    let person = person_of(property)?;
    let upper = |name: &str| property.param(name).map(str::to_ascii_uppercase);
    let role = match (upper("CUTYPE").as_deref(), upper("ROLE").as_deref()) {
        (Some("ROOM" | "RESOURCE"), _) | (_, Some("NON-PARTICIPANT")) => AttendeeRole::Resource,
        (_, Some("OPT-PARTICIPANT")) => AttendeeRole::Optional,
        _ => AttendeeRole::Required,
    };
    let status = match upper("PARTSTAT").as_deref() {
        Some("ACCEPTED") => ResponseStatus::Accepted,
        Some("TENTATIVE") => ResponseStatus::Tentative,
        Some("DECLINED") => ResponseStatus::Declined,
        _ => ResponseStatus::NeedsAction,
    };
    Some(Attendee {
        name: person.name,
        email: person.email,
        role,
        status,
        proposed_time: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    const QUERY: &str = include_str!("../../../tests/fixtures/caldav/calendar_query.xml");

    fn me() -> Me {
        Me {
            addresses: vec!["assistant@mailypoppins.com".into()],
        }
    }

    fn ctx<'a>(me: &'a Me, href: &'a str) -> Context<'a> {
        Context {
            account: "assistant",
            calendar: "/dav/assistant%40mailypoppins.com/Calendar/",
            href,
            me,
            host: chrono_tz::UTC,
        }
    }

    fn window(from: (i32, u32, u32), to: (i32, u32, u32)) -> CalendarWindow {
        CalendarWindow {
            start: Utc
                .with_ymd_and_hms(from.0, from.1, from.2, 0, 0, 0)
                .unwrap(),
            end: Utc.with_ymd_and_hms(to.0, to.1, to.2, 0, 0, 0).unwrap(),
        }
    }

    fn calendar(events: &str) -> Component {
        ical::parse(&format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:test\r\n{events}END:VCALENDAR\r\n"
        ))
        .unwrap()
    }

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    /// The invitation Zimbra filed into the calendar reads as the meeting
    /// it is: its zone, its organizer and attendees, the user's own answer
    /// still to give, its five-minute reminder, its Teams link and the
    /// SEQUENCE of its version.
    #[test]
    fn a_zimbra_invitation_reads_as_its_meeting() {
        let (entries, _) = super::super::dav::multistatus(QUERY).unwrap();
        let data = entries[0].text("calendar-data").unwrap();
        let me = me();
        let href = super::super::dav::path_of(&entries[0].href);
        let expanded = expand(
            &ctx(&me, &href),
            &ical::parse(&data).unwrap(),
            window((2026, 10, 1), (2026, 12, 1)),
        )
        .unwrap();
        assert_eq!(expanded.series, None);
        let event = &expanded.events[0];
        assert_eq!(event.id, href);
        assert_eq!(event.summary, "test-invitation");
        assert_eq!(
            event.time,
            EventTime::timed(
                at(2026, 10, 29, 12, 0),
                at(2026, 10, 29, 12, 30),
                "Europe/Berlin"
            )
            .unwrap()
        );
        assert_eq!(
            event.organizer.as_ref().unwrap().email,
            "organizer@example.com"
        );
        assert_eq!(event.attendees.len(), 3);
        assert!(!event.is_organizer);
        assert_eq!(event.own_response, OwnResponse::NeedsAction);
        assert_eq!(event.reminder, Some(5));
        assert_eq!(event.show_as, ShowAs::Tentative);
        assert!(event.is_online_meeting);
        assert!(event.body.as_deref().unwrap().starts_with("\n\nhi\n"));
        assert_eq!(event.location.as_deref(), Some("Teams"));
        assert_eq!(event.sequence, Some(2));
    }

    /// A weekly series in Berlin keeps its wall time across the change to
    /// winter time, an EXDATE takes an occurrence out, an override moves
    /// one, and DTSTART counts though the rule would not place it.
    #[test]
    fn a_series_expands_with_its_exdates_and_overrides() {
        let me = me();
        let ics = calendar(
            "BEGIN:VEVENT\r\nUID:s1\r\nSUMMARY:mp test weekly\r\n\
             DTSTART;TZID=Europe/Berlin:20261020T030000\r\n\
             DTEND;TZID=Europe/Berlin:20261020T033000\r\n\
             RRULE:FREQ=WEEKLY;BYDAY=WE;COUNT=4\r\n\
             EXDATE;TZID=Europe/Berlin:20261104T030000\r\n\
             ORGANIZER:mailto:assistant@mailypoppins.com\r\n\
             ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:info@mailypoppins.com\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:s1\r\nSUMMARY:mp test moved\r\n\
             RECURRENCE-ID;TZID=Europe/Berlin:20261028T030000\r\n\
             DTSTART;TZID=Europe/Berlin:20261028T034500\r\n\
             DTEND;TZID=Europe/Berlin:20261028T041500\r\nEND:VEVENT\r\n",
        );
        let expanded = expand(
            &ctx(&me, "/c/s1.ics"),
            &ics,
            window((2026, 10, 1), (2026, 12, 1)),
        )
        .unwrap();
        let shown: Vec<(String, DateTime<Utc>, EventKind)> = expanded
            .events
            .iter()
            .map(|e| (e.id.clone(), e.utc_interval(chrono_tz::UTC).0, e.kind))
            .collect();
        assert_eq!(
            shown,
            [
                (
                    "/c/s1.ics#20261020T010000Z".into(),
                    at(2026, 10, 20, 1, 0),
                    EventKind::Occurrence
                ),
                (
                    "/c/s1.ics#20261021T010000Z".into(),
                    at(2026, 10, 21, 1, 0),
                    EventKind::Occurrence
                ),
                (
                    "/c/s1.ics#20261028T020000Z".into(),
                    at(2026, 10, 28, 2, 45),
                    EventKind::Exception
                ),
                (
                    "/c/s1.ics#20261111T020000Z".into(),
                    at(2026, 11, 11, 2, 0),
                    EventKind::Occurrence
                ),
            ]
        );
        let moved = &expanded.events[2];
        assert_eq!(moved.summary, "mp test moved");
        assert_eq!(moved.recurrence_id.as_deref(), Some("2026-10-28T02:00:00Z"));
        assert_eq!(moved.series_master_id.as_deref(), Some("/c/s1.ics"));
        assert!(expanded.events.iter().all(|e| e.uid == "s1"));
        let series = expanded.series.unwrap();
        assert_eq!(series.master_id, "/c/s1.ics");
        assert_eq!(series.zone.as_deref(), Some("Europe/Berlin"));
        let rule = series.recurrence.unwrap();
        assert_eq!(rule.count, Some(4));
        assert_eq!(rule.start, NaiveDate::from_ymd_opt(2026, 10, 20));
        assert!(series.master.unwrap().is_organizer);
    }

    /// An all-day series with a date UNTIL and an RDATE, read over a window
    /// that starts after the series did.
    #[test]
    fn an_all_day_series_expands_by_date() {
        let me = me();
        let ics = calendar(
            "BEGIN:VEVENT\r\nUID:a1\r\nSUMMARY:holiday\r\nDTSTART;VALUE=DATE:20261201\r\n\
             DTEND;VALUE=DATE:20261202\r\nRRULE:FREQ=MONTHLY;BYMONTHDAY=1;UNTIL=20270301\r\n\
             RDATE;VALUE=DATE:20270115\r\nEND:VEVENT\r\n",
        );
        let expanded = expand(
            &ctx(&me, "/c/a1.ics"),
            &ics,
            window((2027, 1, 1), (2027, 6, 1)),
        )
        .unwrap();
        let days: Vec<String> = expanded.events.iter().map(|e| e.id.clone()).collect();
        assert_eq!(
            days,
            [
                "/c/a1.ics#20270101",
                "/c/a1.ics#20270115",
                "/c/a1.ics#20270201",
                "/c/a1.ics#20270301"
            ]
        );
        assert_eq!(
            expanded.events[1].time,
            EventTime::all_day(
                NaiveDate::from_ymd_opt(2027, 1, 15).unwrap(),
                NaiveDate::from_ymd_opt(2027, 1, 16).unwrap()
            )
            .unwrap()
        );
        assert_eq!(
            expanded.events[0].recurrence_id.as_deref(),
            Some("2027-01-01")
        );
    }

    /// A local UNTIL on a zoned series is read in its zone, and an override
    /// moved into the window from an occurrence before it is kept.
    #[test]
    fn a_local_until_and_an_override_moved_into_the_window() {
        let me = me();
        let ics = calendar(
            "BEGIN:VEVENT\r\nUID:d1\r\nSUMMARY:daily\r\nDTSTART;TZID=Europe/Berlin:20261201T030000\r\n\
             DURATION:PT30M\r\nRRULE:FREQ=DAILY;UNTIL=20261203T030000\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:d1\r\nSUMMARY:daily\r\nRECURRENCE-ID:20261201T020000Z\r\n\
             DTSTART:20261210T020000Z\r\nDTEND:20261210T023000Z\r\nEND:VEVENT\r\n",
        );
        let expanded = expand(
            &ctx(&me, "/c/d1.ics"),
            &ics,
            window((2026, 12, 2), (2027, 1, 1)),
        )
        .unwrap();
        let ids: Vec<&str> = expanded.events.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "/c/d1.ics#20261202T020000Z",
                "/c/d1.ics#20261203T020000Z",
                "/c/d1.ics#20261201T020000Z"
            ]
        );
    }

    #[test]
    fn ids_split_into_their_resource_and_occurrence() {
        assert_eq!(split_id("/c/x.ics"), ("/c/x.ics", None));
        assert_eq!(
            split_id("/c/x.ics#20261222T020000Z"),
            ("/c/x.ics", Some("20261222T020000Z"))
        );
        assert_eq!(
            split_id("/c/x.ics#20261222"),
            ("/c/x.ics", Some("20261222"))
        );
        assert_eq!(split_id("/c/x#y.ics"), ("/c/x#y.ics", None));
        assert_eq!(
            Original::of_key("20261222T020000Z"),
            Some(Original::At(at(2026, 12, 22, 2, 0)))
        );
    }

    /// The reminder comes from the first alarm before the start, whatever
    /// the trigger's form.
    #[test]
    fn a_reminder_reads_from_the_first_alarm() {
        let me = me();
        let reminder = |alarm: &str| {
            let ics = calendar(&format!(
                "BEGIN:VEVENT\r\nUID:r\r\nDTSTART:20261222T020000Z\r\nDTEND:20261222T023000Z\r\n\
                 {alarm}END:VEVENT\r\n"
            ));
            let (master, _) = parts(&ics);
            event_of(&ctx(&me, "/c/r.ics"), master.unwrap(), "/c/r.ics")
                .unwrap()
                .reminder
        };
        assert_eq!(
            reminder("BEGIN:VALARM\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n"),
            Some(15)
        );
        assert_eq!(
            reminder("BEGIN:VALARM\r\nTRIGGER;RELATED=END:-PT45M\r\nEND:VALARM\r\n"),
            Some(15)
        );
        assert_eq!(
            reminder("BEGIN:VALARM\r\nTRIGGER;VALUE=DATE-TIME:20261222T014000Z\r\nEND:VALARM\r\n"),
            Some(20)
        );
        assert_eq!(
            reminder("BEGIN:VALARM\r\nTRIGGER:PT5M\r\nEND:VALARM\r\n"),
            None
        );
        assert_eq!(reminder(""), None);
    }
}
