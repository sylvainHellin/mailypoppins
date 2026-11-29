//! The writes of the CalDAV backend as changes to a resource's `VCALENDAR`
//! (PERSO-257): a new event built from an [`EventInput`], a patch to the
//! master or to one occurrence's override, an occurrence taken out by an
//! `EXDATE`, the attendee's answer as its `PARTSTAT`, on the organizer's
//! copy the `PARTSTAT` of an attendee whose reply came by mail, and on the
//! attendee's copy the organizer's update or cancellation that came by
//! mail.
//!
//! A change keeps every property and component it does not mean to touch
//! as the server wrote them, so the copy sent back is the server's own with
//! the change in it. An organizer's change raises `SEQUENCE` and stamps
//! `DTSTAMP`, which is what a scheduling server (RFC 6638) and the
//! attendees' clients read an update by.
//!
//! A timed event is written in its zone (`DTSTART;TZID=Europe/Berlin`) with
//! a `VTIMEZONE` for it (RFC 5545 3.6.5), built from the IANA rules when
//! the calendar holds none, so a series keeps its wall time across a
//! daylight-saving change; an event in UTC is written in UTC.

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Datelike, Duration, Offset, TimeZone, Utc};
use chrono_tz::{OffsetComponents, OffsetName, Tz};

use super::event::{self, original_of, parts, Me, Original};
use super::ical::{self, Component, DateValue, Property};
use crate::calendar_backend::Response;
use crate::calendar_model::{AttendeeRole, EventTime, Recurrence, Sensitivity, ShowAs};
use crate::calendar_write::{AttendeeInput, EventInput, EventPatch};

/// The `PRODID` of the calendars mp writes.
pub const PRODID: &str = "-//mailypoppins//mailypoppins//EN";

/// The resource name, and the `UID`, of the event a create with
/// `transaction_id` makes: the id with each byte of a character a path or
/// a `UID` could trip on, and of the escape `_` itself, written as `_` and
/// two hex digits, so a retry with the same id writes to the same resource,
/// which the server then refuses as existing, and two ids never share one
/// (a server that ignores `If-None-Match` would write one over the other).
pub fn resource_name(transaction_id: &str) -> String {
    let mut name = String::with_capacity(transaction_id.len());
    for byte in transaction_id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.') {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("_{byte:02x}"));
        }
    }
    name
}

/// A new `VCALENDAR` holding `input` as the event `uid`, organized by
/// `organizer` when it has attendees, stamped with `transaction_id`.
pub fn new_calendar(
    input: &EventInput,
    uid: &str,
    transaction_id: &str,
    organizer: Option<&str>,
    host: Tz,
    now: DateTime<Utc>,
) -> Result<Component> {
    let mut calendar = Component::new("VCALENDAR");
    calendar.properties.push(Property::new("VERSION", "2.0"));
    calendar.properties.push(Property::new("PRODID", PRODID));
    let mut part = Component::new("VEVENT");
    part.properties.push(Property::new("UID", uid));
    part.properties
        .push(Property::new("DTSTAMP", ical::utc_value(now)));
    part.properties.push(Property::new("SEQUENCE", "0"));
    part.set_text("SUMMARY", Some(&input.summary));
    set_time(&mut calendar, &mut part, &input.time, host);
    part.set_text("LOCATION", input.location.as_deref());
    part.set_text("DESCRIPTION", input.body.as_deref());
    set_sensitivity(&mut part, input.sensitivity.unwrap_or(Sensitivity::Normal));
    set_show_as(&mut part, input.show_as.unwrap_or(ShowAs::Busy));
    if let Some(rule) = &input.recurrence {
        part.set(Property::new("RRULE", rrule_of(rule, &input.time)));
    }
    if !input.attendees.is_empty() {
        let organizer = organizer.ok_or_else(no_address)?;
        part.set(Property::new("ORGANIZER", format!("mailto:{organizer}")));
        set_attendees(&mut part, &input.attendees);
    }
    set_proposals(&mut part, input.allow_new_time_proposals.unwrap_or(true));
    part.set(Property::new(event::TRANSACTION_PROPERTY, transaction_id));
    if let Some(Some(minutes)) = input.reminder {
        set_reminder(&mut part, Some(minutes));
    }
    calendar.components.push(part);
    Ok(calendar)
}

/// The refusal of an invitation the server names no organizer address for.
fn no_address() -> anyhow::Error {
    anyhow!(
        "the CalDAV server names no address for the user (calendar-user-address-set), so mp \
         cannot organize a meeting there"
    )
}

/// Change the master of `calendar` as `patch` says: the single event, or
/// the whole series. A series keeps its exceptions (its `EXDATE`s and its
/// overrides, which name occurrences by their original start) as far as
/// the new time and rule place the same occurrences ([`Carry`]): a new end
/// keeps them, a start moved within its day under the same rule moves them
/// with it, and a new rule or a start on another day drops them. An
/// override still at its occurrence's time takes the occurrence's new
/// time; any other change reaches each override in the fields it still
/// shares with the master ([`following`]), so an occurrence keeps only
/// what was changed on it.
pub fn patch_master(
    calendar: &mut Component,
    patch: &EventPatch,
    me: &Me,
    host: Tz,
    now: DateTime<Utc>,
) -> Result<()> {
    let at = master_index(calendar)?;
    let mut part = calendar.components.remove(at);
    let before = part.clone();
    apply(calendar, &mut part, patch, me, host, now)?;
    if event::repeats(&part) {
        carry_exceptions(calendar, &before, &mut part, me, host, now);
    }
    for index in 0..calendar.components.len() {
        let held = &calendar.components[index];
        if held.name != "VEVENT" || held.prop("RECURRENCE-ID").is_none() {
            continue;
        }
        let follow = following(&before, held, patch);
        if follow.is_empty() {
            continue;
        }
        let mut part = calendar.components.remove(index);
        let result = apply(calendar, &mut part, &follow, me, host, now);
        calendar.components.insert(index, part);
        result?;
    }
    calendar
        .components
        .insert(at.min(calendar.components.len()), part);
    Ok(())
}

/// What a change of a series' master does to the originals its exceptions
/// name: the occurrence of each original before the change is the one of
/// [`Carry::moved`] after it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Carry {
    /// The start and the rule are unchanged: every occurrence keeps its
    /// original.
    Keep,
    /// The start moved within its day under the same rule: each occurrence
    /// keeps its day and moves by the same wall time `by`, read in the zone
    /// `from` of the old start and written in the zone `to` of the new one.
    Shift { from: Tz, to: Tz, by: Duration },
    /// The rule changed, or the start moved to another day, where a rule
    /// with `BYDAY` or `BYMONTHDAY` places other days: the old originals
    /// name nothing the new series is sure to place.
    Drop,
}

impl Carry {
    /// How the master `after`, changed from `before`, carries the
    /// originals.
    fn of(before: &Component, after: &Component, host: Tz) -> Carry {
        if !same_rule(before, after, host) {
            return Carry::Drop;
        }
        let start = |part: &Component| part.prop("DTSTART").and_then(DateValue::of);
        let (Some(old), Some(new)) = (start(before), start(after)) else {
            return Carry::Drop;
        };
        if old == new {
            return Carry::Keep;
        }
        let local = |value: &DateValue| match value {
            DateValue::Date(_) => None,
            DateValue::Utc(at) => Some(at.naive_utc()),
            DateValue::Zoned(at, _) | DateValue::Floating(at) => Some(*at),
        };
        // A rule that places hours of its own does not move with the start.
        let by_time = after.value("RRULE").is_some_and(|rule| {
            rule.split(';').any(|part| {
                let key = part.split('=').next().unwrap_or_default().trim();
                ["BYHOUR", "BYMINUTE", "BYSECOND"]
                    .iter()
                    .any(|name| key.eq_ignore_ascii_case(name))
            })
        });
        match (local(&old), local(&new), old.zone(host), new.zone(host)) {
            (Some(was), Some(is), Some(from), Some(to)) if was.date() == is.date() && !by_time => {
                Carry::Shift {
                    from,
                    to,
                    by: is - was,
                }
            }
            _ => Carry::Drop,
        }
    }

    /// The original after the change of the one `original` named before.
    fn moved(self, original: Original) -> Original {
        match (self, original) {
            (Carry::Shift { from, to, by }, Original::At(at)) => Original::At(ical::local_instant(
                to,
                at.with_timezone(&from).naive_local() + by,
            )),
            _ => original,
        }
    }
}

/// Whether the master `after` repeats by the rule `before` did: the same
/// `RRULE`, or one the model reads as the same ([`Recurrence::same_rule`]),
/// as a client that states the rule again writes it.
fn same_rule(before: &Component, after: &Component, host: Tz) -> bool {
    let rule = |part: &Component| -> Option<(String, Option<Recurrence>)> {
        let raw = part.value("RRULE")?;
        let read = event::time_of(part, host).ok().and_then(|time| {
            let zone = time.zone();
            let first = crate::calendar_write::first_day(&time, zone.unwrap_or(host));
            Recurrence::from_rrule(raw, zone.unwrap_or(chrono_tz::UTC))
                .map(|rule| rule.anchored(first))
        });
        Some((raw.to_string(), read))
    };
    match (rule(before), rule(after)) {
        (None, None) => true,
        (Some((was, read_was)), Some((is, read_is))) => {
            was == is
                || read_was
                    .zip(read_is)
                    .is_some_and(|(was, is)| was.same_rule(&is))
        }
        _ => false,
    }
}

/// Carry the exceptions of `calendar`'s series from its master `before`
/// to `master`, the master changed and taken out of `calendar`, as
/// [`Carry::of`] says: each `EXDATE`, `RDATE` (but a `PERIOD`) and
/// `RECURRENCE-ID` moved to its new original, an override still at its
/// occurrence's time given the occurrence's new time, each override
/// changed stamped as the user's change; or every `EXDATE` and override
/// dropped.
fn carry_exceptions(
    calendar: &mut Component,
    before: &Component,
    master: &mut Component,
    me: &Me,
    host: Tz,
    now: DateTime<Utc>,
) {
    let lengths = event::time_of(before, host)
        .and_then(|was| Ok((was, event::time_of(master, host)?)))
        .map(|(was, is)| (event::duration_of(&was), event::duration_of(&is)));
    let carry = Carry::of(before, master, host);
    let (Ok((was_long, is_long)), false) = (lengths, carry == Carry::Drop) else {
        master.remove("EXDATE");
        calendar
            .components
            .retain(|c| !(c.name == "VEVENT" && c.prop("RECURRENCE-ID").is_some()));
        return;
    };
    if carry != Carry::Keep {
        for name in ["EXDATE", "RDATE"] {
            let (periods, values): (Vec<Property>, Vec<Property>) = master
                .props(name)
                .cloned()
                .partition(|p| p.value.contains('/'));
            let moved: Vec<Property> = values
                .iter()
                .flat_map(DateValue::list_of)
                .map(|value| {
                    let original = carry.moved(Original::of_value(&value, host));
                    in_form_of(master, name, original, host)
                })
                .collect();
            master.remove(name);
            master.properties.extend(periods);
            master.properties.extend(moved);
        }
    }
    for held in calendar.components.iter_mut() {
        if held.name != "VEVENT" {
            continue;
        }
        let Some(original) = original_of(held, host) else {
            continue;
        };
        let moved = carry.moved(original);
        let at_occurrence = event::time_of(held, host)
            .is_ok_and(|time| span(&time) == (original, end_of(original, was_long)));
        if moved == original && !(at_occurrence && was_long != is_long) {
            continue;
        }
        held.set(in_form_of(master, "RECURRENCE-ID", moved, host));
        if at_occurrence {
            held.remove("DURATION");
            held.set(in_form_of(master, "DTSTART", moved, host));
            held.set(in_form_of(master, "DTEND", end_of(moved, is_long), host));
        }
        stamp(held, me, now);
    }
}

/// The original start and end of an event's time.
fn span(time: &EventTime) -> (Original, Original) {
    match time {
        EventTime::Timed { start, end, .. } => (Original::At(*start), Original::At(*end)),
        EventTime::AllDay { start, end } => (Original::Date(*start), Original::Date(*end)),
    }
}

/// The end of an occurrence that starts at `start` and lasts `length`, an
/// all-day one at least a day.
fn end_of(start: Original, length: Duration) -> Original {
    match start {
        Original::Date(date) => Original::Date(date + Duration::days(length.num_days().max(1))),
        Original::At(at) => Original::At(at + length),
    }
}

/// The part of a series change `patch` the override `held` follows: each
/// field whose value on `held` is the one the master had before the change
/// (`master`), its time and rule left out, which an occurrence keeps.
fn following(master: &Component, held: &Component, patch: &EventPatch) -> EventPatch {
    let shares = |read: &dyn Fn(&Component) -> Vec<String>| read(master) == read(held);
    let texts = |names: &'static [&'static str]| {
        move |part: &Component| -> Vec<String> {
            names
                .iter()
                .map(|name| part.text(name).unwrap_or_default())
                .collect()
        }
    };
    let values = |names: &'static [&'static str]| {
        move |part: &Component| -> Vec<String> {
            names
                .iter()
                .map(|name| part.value(name).unwrap_or_default().to_string())
                .collect()
        }
    };
    let attendees = |part: &Component| -> Vec<String> {
        let mut found: Vec<String> = part
            .props("ATTENDEE")
            .filter_map(Property::address)
            .map(|address| address.to_ascii_lowercase())
            .collect();
        found.sort();
        found
    };
    let alarms = |part: &Component| -> Vec<String> {
        part.children("VALARM").map(Component::to_ics).collect()
    };
    EventPatch {
        summary: patch
            .summary
            .clone()
            .filter(|_| shares(&texts(&["SUMMARY"]))),
        location: patch
            .location
            .clone()
            .filter(|_| shares(&texts(&["LOCATION"]))),
        body: patch
            .body
            .clone()
            .filter(|_| shares(&texts(&["DESCRIPTION"]))),
        attendees: patch.attendees.clone().filter(|_| shares(&attendees)),
        reminder: patch.reminder.filter(|_| shares(&alarms)),
        show_as: patch
            .show_as
            .filter(|_| shares(&values(&["TRANSP", "X-MICROSOFT-CDO-BUSYSTATUS"]))),
        sensitivity: patch.sensitivity.filter(|_| shares(&values(&["CLASS"]))),
        allow_new_time_proposals: patch
            .allow_new_time_proposals
            .filter(|_| shares(&values(&["X-MICROSOFT-DISALLOW-COUNTER"]))),
        ..Default::default()
    }
}

/// Change the occurrence `original` of `calendar`'s series as `patch`
/// says, through its override, which is made from the master when the
/// series has none for it yet.
pub fn patch_occurrence(
    calendar: &mut Component,
    original: Original,
    patch: &EventPatch,
    me: &Me,
    host: Tz,
    now: DateTime<Utc>,
) -> Result<()> {
    if patch.recurrence.is_some() {
        bail!("an occurrence takes no rule of its own; change the series");
    }
    let at = override_index(calendar, original, host)?;
    let mut part = calendar.components.remove(at);
    let result = apply(calendar, &mut part, patch, me, host, now);
    calendar
        .components
        .insert(at.min(calendar.components.len()), part);
    result
}

/// Take the occurrence `original` out of `calendar`'s series: an `EXDATE`
/// on the master, unless one names it already (Zimbra turns a cancelled
/// override into one), and its override gone, the master stamped as the
/// user `me`'s change ([`stamp`]): its `SEQUENCE` raised on a copy the user
/// organizes, left to the organizer on an attendee's.
pub fn exclude(
    calendar: &mut Component,
    original: Original,
    me: &Me,
    host: Tz,
    now: DateTime<Utc>,
) {
    calendar.components.retain(|c| {
        !(c.name == "VEVENT" && original_of(c, host).is_some_and(|held| held == original))
    });
    if let Ok(at) = master_index(calendar) {
        let master = &mut calendar.components[at];
        let excluded = master
            .props("EXDATE")
            .flat_map(DateValue::list_of)
            .any(|value| Original::of_value(&value, host) == original);
        if !excluded {
            let exdate = in_form_of(master, "EXDATE", original, host);
            master.properties.push(exdate);
        }
        stamp(master, me, now);
    }
}

/// Write `comment` as the `COMMENT` of the event of `calendar`, or of its
/// occurrence `original` through the override the series holds for it,
/// changing nothing else: the CANCEL a scheduling server sends when the
/// event or the occurrence is then taken out is built from the stored copy
/// and carries it (Zimbra, 2026-11-29). Neither `STATUS:CANCELLED`, which
/// made Zimbra drop the event without telling anybody, nor a raised
/// `SEQUENCE`, which would send an update first. An occurrence without an
/// override is refused: making one is a change the server mails the
/// attendees as an update before the cancellation.
pub fn comment_cancel(
    calendar: &mut Component,
    original: Option<Original>,
    comment: &str,
    host: Tz,
) -> Result<()> {
    let at = match original {
        Some(original) => held_override(calendar, original, host).ok_or_else(|| {
            anyhow!(
                "the CalDAV server cannot carry a comment on the cancellation of this one \
                 occurrence without first mailing the attendees an update of it, so cancel it \
                 without a comment"
            )
        })?,
        None => master_index(calendar)?,
    };
    calendar.components[at].set_text("COMMENT", Some(comment));
    Ok(())
}

/// The user's answer to an invitation: the response, the comment the reply
/// carries, and whether the organizer is told.
#[derive(Debug, Clone, Copy)]
pub struct Answer<'a> {
    pub response: Response,
    pub comment: Option<&'a str>,
    pub send: bool,
}

/// Write the user's answer into `calendar`: the `PARTSTAT` of its own
/// `ATTENDEE`, with the comment as the `COMMENT` the reply carries, on the
/// override of the occurrence `original`, made from the master when there
/// is none yet, or, for the whole series, on every event of the resource
/// that invites the user, its overrides included. An answer not sent gives
/// the `ORGANIZER` of each event answered `SCHEDULE-AGENT=CLIENT` (RFC 6638
/// 7.1), which tells the server not to send the reply, and one sent takes
/// it off again, every `ORGANIZER` of the resource for the whole series.
pub fn answer(
    calendar: &mut Component,
    original: Option<Original>,
    me: &Me,
    reply: Answer<'_>,
    host: Tz,
    now: DateTime<Utc>,
) -> Result<()> {
    let Answer {
        response,
        comment,
        send,
    } = reply;
    let answered: Vec<usize> = match original {
        Some(original) => vec![override_index(calendar, original, host)?],
        None => (0..calendar.components.len())
            .filter(|at| calendar.components[*at].name == "VEVENT")
            .collect(),
    };
    let is_own =
        |p: &Property| p.name == "ATTENDEE" && p.address().is_some_and(|address| me.is(&address));
    let invited = |at: &usize| calendar.components[*at].properties.iter().any(is_own);
    if !answered.iter().any(invited) {
        bail!(
            "{} is not among the attendees of this event",
            me.address().unwrap_or("the user")
        );
    }
    let partstat = match response {
        Response::Accept => "ACCEPTED",
        Response::Tentative => "TENTATIVE",
        Response::Decline => "DECLINED",
    };
    for at in answered {
        let part = &mut calendar.components[at];
        if let Some(own) = part.properties.iter_mut().find(|p| is_own(p)) {
            own.set_param("PARTSTAT", partstat);
            part.set_text("COMMENT", comment);
            part.set(Property::new("DTSTAMP", ical::utc_value(now)));
        }
        if let Some(organizer) = part.prop_mut("ORGANIZER") {
            if send {
                if organizer
                    .param("SCHEDULE-AGENT")
                    .is_some_and(|agent| agent.eq_ignore_ascii_case("CLIENT"))
                {
                    organizer.remove_param("SCHEDULE-AGENT");
                }
            } else {
                organizer.set_param("SCHEDULE-AGENT", "CLIENT");
            }
        }
    }
    Ok(())
}

/// An attendee's reply that came by mail, as the organizer's copy takes it
/// ([`take_reply`]).
pub struct MailedReply {
    pub uid: String,
    /// The occurrence it answers; `None` for the whole event.
    pub original: Option<Original>,
    pub attendee: String,
    pub partstat: String,
    pub sequence: u32,
    /// The one address the mail's `From` names.
    pub sender: String,
}

impl MailedReply {
    /// The reply `ics` carries, which `sender` mailed: its first `VEVENT`
    /// and the first attendee of it, the one who replies (RFC 5546 3.2.3);
    /// `None` when it lacks a `UID`, an attendee or a `PARTSTAT`.
    pub fn of(ics: &[u8], sender: &str, host: Tz) -> Option<Self> {
        let calendar = ical::parse(std::str::from_utf8(ics).ok()?).ok()?;
        let part = calendar.children("VEVENT").next()?;
        let uid = part.value("UID").filter(|uid| !uid.is_empty())?.to_string();
        let attendee = part.prop("ATTENDEE")?;
        Some(MailedReply {
            uid,
            original: original_of(part, host),
            attendee: attendee.address()?,
            partstat: attendee.param("PARTSTAT")?.to_ascii_uppercase(),
            sequence: super::itip::sequence_of(part),
            sender: sender.trim().to_ascii_lowercase(),
        })
    }
}

/// Write `reply` into the organizer's copy `calendar`: the attendee's
/// `PARTSTAT` on every event of the resource for a reply to the whole
/// event, or on the override of the occurrence it answers, made from the
/// master when there is none yet. A reply that the attendee it answers for
/// did not send is left out; an event the user does not organize, that
/// does not invite the attendee, that holds the answer already, or whose
/// `SEQUENCE` is above the reply's, a reply to a version that no longer
/// exists (RFC 5546 2.1.5), is left as it is. Whether anything changed.
pub fn take_reply(calendar: &mut Component, reply: &MailedReply, me: &Me, host: Tz) -> bool {
    if !reply.sender.eq_ignore_ascii_case(&reply.attendee) {
        return false;
    }
    let takes = |part: &Component| {
        let organized = part
            .prop("ORGANIZER")
            .and_then(Property::address)
            .is_some_and(|address| me.is(&address));
        let stale = super::itip::sequence_of(part) > reply.sequence;
        organized
            && !stale
            && part.props("ATTENDEE").any(|p| {
                p.address()
                    .is_some_and(|address| address.eq_ignore_ascii_case(&reply.attendee))
                    && !p
                        .param("PARTSTAT")
                        .is_some_and(|held| held.eq_ignore_ascii_case(&reply.partstat))
            })
    };
    let targets: Vec<usize> = match reply.original {
        None => (0..calendar.components.len())
            .filter(|at| {
                let part = &calendar.components[*at];
                part.name == "VEVENT" && takes(part)
            })
            .collect(),
        Some(original) => match held_override(calendar, original, host) {
            Some(at) if takes(&calendar.components[at]) => vec![at],
            Some(_) => Vec::new(),
            // A series that places the occurrence and takes the reply:
            // the override made for it from the master.
            None if parts(calendar).0.is_some_and(takes) => {
                override_index(calendar, original, host).map_or_else(|_| Vec::new(), |at| vec![at])
            }
            None => Vec::new(),
        },
    };
    for at in &targets {
        let part = &mut calendar.components[*at];
        if let Some(attendee) = part.properties.iter_mut().find(|p| {
            p.name == "ATTENDEE"
                && p.address()
                    .is_some_and(|address| address.eq_ignore_ascii_case(&reply.attendee))
        }) {
            attendee.set_param("PARTSTAT", &reply.partstat);
        }
    }
    !targets.is_empty()
}

/// An organizer's update or cancellation that came by mail, as the
/// attendee's copy takes it ([`take_organizer_change`]).
pub struct MailedChange {
    pub uid: String,
    /// A `CANCEL`, else a `REQUEST`.
    pub cancel: bool,
    /// The occurrence it is about; `None` for the whole event.
    pub original: Option<Original>,
    pub organizer: String,
    pub sequence: u32,
    /// The one address the mail's `From` names.
    pub sender: String,
    /// The message's `VCALENDAR`.
    pub calendar: Component,
}

impl MailedChange {
    /// The change `ics` carries, which `sender` mailed, by its `METHOD`
    /// and its series' master wherever the message lists it, a change of
    /// the whole series, else its first `VEVENT`, a change of the
    /// occurrence it is about alone; `None` for any other method, or a
    /// message without a `UID` or an `ORGANIZER`.
    pub fn of(ics: &[u8], sender: &str, host: Tz) -> Option<Self> {
        let calendar = ical::parse(std::str::from_utf8(ics).ok()?).ok()?;
        let cancel = match calendar.value("METHOD")?.to_ascii_uppercase().as_str() {
            "CANCEL" => true,
            "REQUEST" => false,
            _ => return None,
        };
        let part = calendar
            .children("VEVENT")
            .find(|part| part.prop("RECURRENCE-ID").is_none())
            .or_else(|| calendar.children("VEVENT").next())?;
        Some(MailedChange {
            uid: part.value("UID").filter(|uid| !uid.is_empty())?.to_string(),
            cancel,
            original: original_of(part, host),
            organizer: part.prop("ORGANIZER").and_then(Property::address)?,
            sequence: super::itip::sequence_of(part),
            sender: sender.trim().to_ascii_lowercase(),
            calendar,
        })
    }
}

/// Bring `change` into the attendee's copy `calendar`, as a server that
/// schedules does with the organizer's message (RFC 6638 3.2): an update of
/// the whole event replaces its events with the message's, an update of an
/// occurrence its override, made when there is none, each keeping the
/// user's alarms and adding the message's `VTIMEZONE`s; a cancellation
/// marks every event of the copy, or the occurrence's override,
/// `STATUS:CANCELLED` at the message's `SEQUENCE`. Only the message's
/// events of the `UID` and `ORGANIZER` it was read by come in, and of an
/// occurrence's change only that occurrence's override. An event
/// organized by the user or by somebody else than the message's organizer,
/// one that neither its organizer nor the address its `ORGANIZER` names as
/// its `SENT-BY` mailed the message for, or one whose `SEQUENCE` is not
/// below the message's, is left as it is: who may send for the organizer
/// is what the copy says, never what the message claims. Whether anything
/// changed.
pub fn take_organizer_change(
    calendar: &mut Component,
    change: &MailedChange,
    me: &Me,
    host: Tz,
) -> bool {
    let theirs = |part: &Component| {
        part.prop("ORGANIZER").is_some_and(|held| {
            held.address().is_some_and(|organizer| {
                !me.is(&organizer) && organizer.eq_ignore_ascii_case(&change.organizer)
            }) && (held
                .address()
                .is_some_and(|organizer| organizer == change.sender)
                || held
                    .sent_by()
                    .is_some_and(|sent_by| sent_by == change.sender))
        }) && super::itip::sequence_of(part) < change.sequence
    };
    // The events the change replaces or marks, the override of its
    // occurrence made from the master when that one takes it.
    let targets: Vec<usize> = match change.original {
        None => (0..calendar.components.len())
            .filter(|at| {
                let part = &calendar.components[*at];
                part.name == "VEVENT" && theirs(part)
            })
            .collect(),
        Some(original) => match held_override(calendar, original, host) {
            Some(at) if theirs(&calendar.components[at]) => vec![at],
            Some(_) => Vec::new(),
            None if parts(calendar).0.is_some_and(theirs) => {
                override_index(calendar, original, host).map_or_else(|_| Vec::new(), |at| vec![at])
            }
            None => Vec::new(),
        },
    };
    if targets.is_empty() || (change.original.is_none() && !parts(calendar).0.is_some_and(theirs)) {
        return false;
    }
    if change.cancel {
        for at in targets {
            let part = &mut calendar.components[at];
            part.set(Property::new("STATUS", "CANCELLED"));
            part.set(Property::new("SEQUENCE", change.sequence.to_string()));
        }
        return true;
    }
    let alarms: Vec<Component> = calendar.components[targets[0]]
        .children("VALARM")
        .cloned()
        .collect();
    let mut targets = targets;
    if change.original.is_none() {
        targets = (0..calendar.components.len())
            .filter(|at| calendar.components[*at].name == "VEVENT")
            .collect();
    }
    for at in targets.into_iter().rev() {
        calendar.components.remove(at);
    }
    for zone in change.calendar.children("VTIMEZONE") {
        let named = |held: &Component| held.value("TZID") == zone.value("TZID");
        if !calendar.children("VTIMEZONE").any(named) {
            calendar.components.insert(0, zone.clone());
        }
    }
    // Only the events of the UID and the organizer checked against the
    // copy, and of an occurrence's change its override alone.
    let checked = |part: &&Component| {
        part.value("UID") == Some(change.uid.as_str())
            && part
                .prop("ORGANIZER")
                .and_then(Property::address)
                .is_some_and(|organizer| organizer.eq_ignore_ascii_case(&change.organizer))
            && change
                .original
                .is_none_or(|original| original_of(part, host) == Some(original))
    };
    for part in change.calendar.children("VEVENT").filter(checked) {
        let mut part = part.clone();
        if part.children("VALARM").next().is_none() {
            part.components.extend(alarms.iter().cloned());
        }
        calendar.components.push(part);
    }
    true
}

/// The index of `calendar`'s master `VEVENT`.
fn master_index(calendar: &Component) -> Result<usize> {
    calendar
        .components
        .iter()
        .position(|c| c.name == "VEVENT" && c.prop("RECURRENCE-ID").is_none())
        .ok_or_else(|| anyhow!("the resource holds no master event"))
}

/// The index of the override `calendar` holds for `original`.
fn held_override(calendar: &Component, original: Original, host: Tz) -> Option<usize> {
    calendar.components.iter().position(|c| {
        c.name == "VEVENT" && original_of(c, host).is_some_and(|held| held == original)
    })
}

/// The index of the override of `original`, made from the master and
/// appended when there is none.
fn override_index(calendar: &mut Component, original: Original, host: Tz) -> Result<usize> {
    if let Some(at) = held_override(calendar, original, host) {
        return Ok(at);
    }
    let (master, _) = parts(calendar);
    let master = master.ok_or_else(|| anyhow!("the resource holds no master event"))?;
    if !event::repeats(master) {
        bail!(
            "the event is no series, so it has no occurrence {}",
            original.key()
        );
    }
    let length = event::duration_of(&event::time_of(master, host)?);
    let mut part = master.clone();
    for name in [
        "RRULE", "RDATE", "EXDATE", "EXRULE", "DTSTART", "DTEND", "DURATION",
    ] {
        part.remove(name);
    }
    let start = in_form_of(master, "DTSTART", original, host);
    let end = in_form_of(master, "DTEND", end_of(original, length), host);
    let mut recurrence_id = start.clone();
    recurrence_id.name = "RECURRENCE-ID".into();
    part.properties.insert(0, recurrence_id);
    part.properties.push(start);
    part.properties.push(end);
    calendar.components.push(part);
    Ok(calendar.components.len() - 1)
}

/// A `name` property naming `original` in the form of `master`'s
/// `DTSTART`: a date, a UTC time, a local time with its `TZID`, or a
/// floating time. A local time is the wall time in the zone the reader
/// reads the master in ([`DateValue::zone`]): its `TZID`'s, or `host`'s for
/// a `TZID` mp does not know and for a floating time, so the value names
/// the occurrence the user was shown.
pub(super) fn in_form_of(master: &Component, name: &str, original: Original, host: Tz) -> Property {
    let form = master.prop("DTSTART");
    match original {
        Original::Date(date) => {
            let mut property = Property::new(name, ical::date_value(date));
            property.set_param("VALUE", "DATE");
            property
        }
        Original::At(at) => match form.and_then(|p| Some((p, DateValue::of(p)?))) {
            Some((property, value @ (DateValue::Zoned(..) | DateValue::Floating(_)))) => {
                let zone = value.zone(host).unwrap_or(host);
                let mut written = Property::new(
                    name,
                    ical::local_value(at.with_timezone(&zone).naive_local()),
                );
                if let Some(raw) = property.raw_param("TZID") {
                    written.params.push(("TZID".into(), raw.to_string()));
                }
                written
            }
            _ => Property::new(name, ical::utc_value(at)),
        },
    }
}

/// `patch` on `part`, a `VEVENT` taken out of `calendar`.
fn apply(
    calendar: &mut Component,
    part: &mut Component,
    patch: &EventPatch,
    me: &Me,
    host: Tz,
    now: DateTime<Utc>,
) -> Result<()> {
    if let Some(summary) = &patch.summary {
        part.set_text("SUMMARY", Some(summary));
    }
    if let Some(time) = &patch.time {
        set_time(calendar, part, time, host);
    }
    if let Some(location) = &patch.location {
        part.set_text("LOCATION", location.as_deref());
    }
    if let Some(body) = &patch.body {
        part.set_text("DESCRIPTION", body.as_deref());
        // The HTML description Outlook and Zimbra keep beside it would
        // still show the old text.
        part.remove("X-ALT-DESC");
    }
    if let Some(attendees) = &patch.attendees {
        if attendees.is_empty() {
            part.remove("ATTENDEE");
        } else {
            if part.prop("ORGANIZER").is_none() {
                let organizer = me.address().ok_or_else(no_address)?;
                part.set(Property::new("ORGANIZER", format!("mailto:{organizer}")));
            }
            set_attendees(part, attendees);
        }
    }
    if let Some(reminder) = patch.reminder {
        set_reminder(part, reminder);
    }
    if let Some(show_as) = patch.show_as {
        set_show_as(part, show_as);
    }
    if let Some(sensitivity) = patch.sensitivity {
        set_sensitivity(part, sensitivity);
    }
    if let Some(allow) = patch.allow_new_time_proposals {
        set_proposals(part, allow);
    }
    if let Some(rule) = &patch.recurrence {
        let time = event::time_of(part, host)?;
        part.set(Property::new("RRULE", rrule_of(rule, &time)));
    }
    if patch.only_own_copy() {
        // The copy's own alarm and free/busy: no new version for anybody,
        // so no attendee's answer turns stale.
        part.set(Property::new("DTSTAMP", ical::utc_value(now)));
    } else {
        stamp(part, me, now);
    }
    Ok(())
}

/// Stamp `part`, changed by the user `me`: only the organizer's copy, one
/// whose `ORGANIZER` is any of the user's addresses, is an
/// update the attendees get, so its `SEQUENCE` is raised; an attendee
/// changes its own reminder and free/busy without one.
fn stamp(part: &mut Component, me: &Me, now: DateTime<Utc>) {
    let own_copy = part
        .prop("ORGANIZER")
        .and_then(Property::address)
        .is_none_or(|address| me.is(&address));
    if own_copy {
        bump(part, now);
    } else {
        part.set(Property::new("DTSTAMP", ical::utc_value(now)));
    }
}

/// Raise `part`'s `SEQUENCE` and stamp its `DTSTAMP`.
fn bump(part: &mut Component, now: DateTime<Utc>) {
    let sequence: u32 = part
        .value("SEQUENCE")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    part.set(Property::new("SEQUENCE", (sequence + 1).to_string()));
    part.set(Property::new("DTSTAMP", ical::utc_value(now)));
}

/// Write `time` into `part`, adding the `VTIMEZONE` of its zone to
/// `calendar` when the calendar holds none by that name.
fn set_time(calendar: &mut Component, part: &mut Component, time: &EventTime, host: Tz) {
    part.remove("DURATION");
    match time {
        EventTime::AllDay { start, end } => {
            let mut dtstart = Property::new("DTSTART", ical::date_value(*start));
            dtstart.set_param("VALUE", "DATE");
            let mut dtend = Property::new("DTEND", ical::date_value(*end));
            dtend.set_param("VALUE", "DATE");
            part.set(dtstart);
            part.set(dtend);
        }
        EventTime::Timed { start, end, zone } => {
            let zone: Tz = crate::calendar_model::parse_zone(zone).unwrap_or(host);
            if zone == chrono_tz::UTC || zone.name() == "Etc/UTC" {
                part.set(Property::new("DTSTART", ical::utc_value(*start)));
                part.set(Property::new("DTEND", ical::utc_value(*end)));
                return;
            }
            for (name, at) in [("DTSTART", *start), ("DTEND", *end)] {
                let mut property = Property::new(
                    name,
                    ical::local_value(at.with_timezone(&zone).naive_local()),
                );
                property.set_param("TZID", zone.name());
                part.set(property);
            }
            let held = calendar.children("VTIMEZONE").any(|tz| {
                tz.value("TZID")
                    .is_some_and(|tzid| tzid.trim_matches('"') == zone.name())
            });
            if !held {
                if let Some(vtimezone) = vtimezone(zone, start.year()) {
                    calendar.components.insert(0, vtimezone);
                }
            }
        }
    }
}

/// The attendees of `part` as `wanted` says: one who stays keeps the
/// parameters the server holds, its answer and its kind (`CUTYPE=ROOM`,
/// `GROUP`) included, its `ROLE` changed only when its role is, and a new
/// one is asked for an answer.
fn set_attendees(part: &mut Component, wanted: &[AttendeeInput]) {
    let held: Vec<Property> = part.props("ATTENDEE").cloned().collect();
    part.remove("ATTENDEE");
    for attendee in wanted {
        let address = attendee.email.trim();
        let kept = held
            .iter()
            .find(|p| p.address().is_some_and(|a| a.eq_ignore_ascii_case(address)));
        let mut property = match kept {
            Some(kept) => kept.clone(),
            None => {
                let mut property = Property::new("ATTENDEE", format!("mailto:{address}"));
                property.set_param("PARTSTAT", "NEEDS-ACTION");
                property.set_param("RSVP", "TRUE");
                property
            }
        };
        if let Some(name) = attendee
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
        {
            property.set_param("CN", name);
        }
        let is_resource = property.param("CUTYPE").is_some_and(|kind| {
            ["ROOM", "RESOURCE"]
                .iter()
                .any(|r| kind.eq_ignore_ascii_case(r))
        });
        if kept.and_then(event::attendee_of).map(|held| held.role) != Some(attendee.role) {
            match attendee.role {
                AttendeeRole::Required | AttendeeRole::Optional => {
                    let role = if attendee.role == AttendeeRole::Required {
                        "REQ-PARTICIPANT"
                    } else {
                        "OPT-PARTICIPANT"
                    };
                    property.set_param("ROLE", role);
                    if is_resource {
                        property.remove_param("CUTYPE");
                    }
                }
                AttendeeRole::Resource => {
                    property.set_param("ROLE", "NON-PARTICIPANT");
                    if !is_resource {
                        property.set_param("CUTYPE", "RESOURCE");
                    }
                }
            }
        }
        part.properties.push(property);
    }
}

/// One display alarm `minutes` before the start, or none.
fn set_reminder(part: &mut Component, minutes: Option<u32>) {
    part.components.retain(|c| c.name != "VALARM");
    if let Some(minutes) = minutes {
        let mut alarm = Component::new("VALARM");
        alarm.properties.push(Property::new("ACTION", "DISPLAY"));
        let mut trigger = Property::new("TRIGGER", format!("-PT{minutes}M"));
        trigger.set_param("RELATED", "START");
        alarm.properties.push(trigger);
        alarm
            .properties
            .push(Property::new("DESCRIPTION", "Reminder"));
        part.components.push(alarm);
    }
}

/// `TRANSP`, and Outlook's busy status for what `TRANSP` cannot say.
fn set_show_as(part: &mut Component, show_as: ShowAs) {
    let transparent = show_as == ShowAs::Free;
    part.set(Property::new(
        "TRANSP",
        if transparent { "TRANSPARENT" } else { "OPAQUE" },
    ));
    let status = match show_as {
        ShowAs::Free => "FREE",
        ShowAs::Tentative => "TENTATIVE",
        ShowAs::Oof => "OOF",
        ShowAs::WorkingElsewhere => "WORKINGELSEWHERE",
        ShowAs::Busy | ShowAs::Unknown => "BUSY",
    };
    part.set(Property::new("X-MICROSOFT-CDO-BUSYSTATUS", status));
}

/// `CLASS`; iCalendar has no personal class, which goes as private.
fn set_sensitivity(part: &mut Component, sensitivity: Sensitivity) {
    part.set(Property::new(
        "CLASS",
        match sensitivity {
            Sensitivity::Normal => "PUBLIC",
            Sensitivity::Personal | Sensitivity::Private => "PRIVATE",
            Sensitivity::Confidential => "CONFIDENTIAL",
        },
    ));
}

/// Outlook's flag for an organizer who takes no proposed times.
fn set_proposals(part: &mut Component, allow: bool) {
    if allow {
        part.remove("X-MICROSOFT-DISALLOW-COUNTER");
    } else {
        part.set(Property::new("X-MICROSOFT-DISALLOW-COUNTER", "TRUE"));
    }
}

/// `rule` as an `RRULE` value for an event at `time`: an `UNTIL` is the
/// end of its last day, in the event's zone for a timed event and as a
/// date for an all-day one.
pub fn rrule_of(rule: &Recurrence, time: &EventTime) -> String {
    use crate::calendar_model::Frequency;
    let mut parts = vec![format!(
        "FREQ={}",
        match rule.frequency {
            Frequency::Daily => "DAILY",
            Frequency::Weekly => "WEEKLY",
            Frequency::Monthly => "MONTHLY",
            Frequency::Yearly => "YEARLY",
        }
    )];
    if rule.interval > 1 {
        parts.push(format!("INTERVAL={}", rule.interval));
    }
    let days = |rule: &Recurrence| {
        rule.weekdays
            .iter()
            .map(|day| day.code())
            .collect::<Vec<_>>()
            .join(",")
    };
    match rule.frequency {
        Frequency::Daily => {}
        Frequency::Weekly => {
            if !rule.weekdays.is_empty() {
                parts.push(format!("BYDAY={}", days(rule)));
            }
        }
        Frequency::Monthly | Frequency::Yearly => {
            if rule.frequency == Frequency::Yearly {
                if let Some(month) = rule.month {
                    parts.push(format!("BYMONTH={month}"));
                }
            }
            match (rule.week_index, rule.weekdays.len()) {
                (Some(index), 1) => parts.push(format!(
                    "BYDAY={}{}",
                    index.position(),
                    rule.weekdays[0].code()
                )),
                (Some(index), n) if n > 1 => {
                    parts.push(format!("BYDAY={}", days(rule)));
                    parts.push(format!("BYSETPOS={}", index.position()));
                }
                _ => {
                    if let Some(day) = rule.day_of_month {
                        parts.push(format!("BYMONTHDAY={day}"));
                    }
                }
            }
        }
    }
    if let Some(first) = rule.first_day_of_week {
        if rule.frequency == Frequency::Weekly {
            parts.push(format!("WKST={}", first.code()));
        }
    }
    if let Some(count) = rule.count {
        parts.push(format!("COUNT={count}"));
    } else if let Some(until) = rule.until {
        parts.push(format!(
            "UNTIL={}",
            match time {
                EventTime::AllDay { .. } => ical::date_value(until),
                EventTime::Timed { zone, .. } => {
                    let zone = crate::calendar_model::parse_zone(zone).unwrap_or(chrono_tz::UTC);
                    let last = until.and_hms_opt(23, 59, 59).unwrap_or_default();
                    ical::utc_value(ical::local_instant(zone, last))
                }
            }
        ));
    }
    parts.join(";")
}

/// A `VTIMEZONE` for `zone` from the IANA rules: each change of offset from
/// the year before `year` to ten years after it, as the first of its kind
/// (standard or daylight) and `RDATE`s after it; one standard component
/// for a zone that keeps one offset. `None` for UTC.
pub fn vtimezone(zone: Tz, year: i32) -> Option<Component> {
    if zone == chrono_tz::UTC {
        return None;
    }
    let from = Utc.with_ymd_and_hms(year - 1, 1, 1, 0, 0, 0).single()?;
    let to = Utc.with_ymd_and_hms(year + 11, 1, 1, 0, 0, 0).single()?;
    let offset_at = |at: DateTime<Utc>| zone.offset_from_utc_datetime(&at.naive_utc());
    // (instant, offset before, offset after) of each change.
    let mut changes = Vec::new();
    let mut day = from;
    while day < to {
        let next = day + Duration::days(1);
        if offset_at(day).fix() != offset_at(next).fix() {
            let mut at = day;
            while offset_at(at).fix() == offset_at(day).fix() {
                at += Duration::minutes(15);
            }
            changes.push((at, offset_at(day), offset_at(at)));
        }
        day = next;
    }
    let mut vtimezone = Component::new("VTIMEZONE");
    vtimezone
        .properties
        .push(Property::new("TZID", zone.name()));
    let offset = |seconds: i32| {
        let sign = if seconds < 0 { '-' } else { '+' };
        let minutes = seconds.abs() / 60;
        format!("{sign}{:02}{:02}", minutes / 60, minutes % 60)
    };
    if changes.is_empty() {
        let held = offset_at(from);
        let mut standard = Component::new("STANDARD");
        standard
            .properties
            .push(Property::new("DTSTART", "19700101T000000"));
        let seconds = held.fix().local_minus_utc();
        standard
            .properties
            .push(Property::new("TZOFFSETFROM", offset(seconds)));
        standard
            .properties
            .push(Property::new("TZOFFSETTO", offset(seconds)));
        if let Some(name) = held.abbreviation() {
            standard.properties.push(Property::new("TZNAME", name));
        }
        vtimezone.components.push(standard);
        return Some(vtimezone);
    }
    for daylight in [false, true] {
        let mut kind: Option<Component> = None;
        for (at, before, after) in changes
            .iter()
            .filter(|(_, _, after)| (after.dst_offset() != chrono::Duration::zero()) == daylight)
        {
            let before = before.fix().local_minus_utc();
            let wall = (*at + Duration::seconds(i64::from(before))).naive_utc();
            match kind.as_mut() {
                None => {
                    let mut component =
                        Component::new(if daylight { "DAYLIGHT" } else { "STANDARD" });
                    component
                        .properties
                        .push(Property::new("DTSTART", ical::local_value(wall)));
                    component
                        .properties
                        .push(Property::new("TZOFFSETFROM", offset(before)));
                    component.properties.push(Property::new(
                        "TZOFFSETTO",
                        offset(after.fix().local_minus_utc()),
                    ));
                    if let Some(name) = after.abbreviation() {
                        component.properties.push(Property::new("TZNAME", name));
                    }
                    kind = Some(component);
                }
                Some(component) => component
                    .properties
                    .push(Property::new("RDATE", ical::local_value(wall))),
            }
        }
        vtimezone.components.extend(kind);
    }
    Some(vtimezone)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar_backend::caldav::event::{expand, Context};
    use crate::calendar_model::{CalendarWindow, Frequency, OwnResponse, WeekIndex, Weekday};
    use chrono::NaiveDate;

    fn berlin() -> Tz {
        "Europe/Berlin".parse().unwrap()
    }

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
    }

    fn me() -> Me {
        Me {
            addresses: vec!["assistant@mailypoppins.com".into()],
        }
    }

    fn window() -> CalendarWindow {
        CalendarWindow {
            start: at(2026, 11, 1, 0, 0),
            end: at(2027, 12, 1, 0, 0),
        }
    }

    fn read(calendar: &Component) -> event::Expanded {
        read_in(calendar, chrono_tz::UTC)
    }

    /// `calendar` read back by a host in `host`.
    fn read_in(calendar: &Component, host: Tz) -> event::Expanded {
        let me = me();
        let ctx = Context {
            account: "assistant",
            calendar: "/c/",
            href: "/c/tx-1.ics",
            me: &me,
            host,
        };
        let text = calendar.to_ics();
        expand(&ctx, &ical::parse(&text).unwrap(), window()).unwrap()
    }

    fn input() -> EventInput {
        let mut input = EventInput::new(
            "mp test caldav",
            EventTime::timed(
                at(2026, 12, 22, 2, 0),
                at(2026, 12, 22, 2, 30),
                "Europe/Berlin",
            )
            .unwrap(),
        );
        input.attendees = vec![AttendeeInput {
            email: "info@mailypoppins.com".into(),
            name: Some("Info, Mailypoppins".into()),
            role: AttendeeRole::Required,
        }];
        input.location = Some("Room; one".into());
        input.body = Some("first line\nsecond line".into());
        input.reminder = Some(Some(10));
        input
    }

    /// A new event is written in its zone with the zone's VTIMEZONE, names
    /// the organizer and invites its attendee, and reads back as the input
    /// asked, transaction id included.
    #[test]
    fn a_new_event_reads_back_as_its_input() {
        let calendar = new_calendar(
            &input(),
            "tx-1",
            "tx 1",
            Some("assistant@mailypoppins.com"),
            berlin(),
            at(2026, 11, 28, 22, 0),
        )
        .unwrap();
        let text = calendar.to_ics();
        assert!(
            text.contains("DTSTART;TZID=Europe/Berlin:20261222T030000\r\n"),
            "{text}"
        );
        assert!(
            text.contains("BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\n"),
            "{text}"
        );
        assert!(
            text.contains("ORGANIZER:mailto:assistant@mailypoppins.com\r\n"),
            "{text}"
        );
        let parsed = ical::parse(&text).unwrap();
        let attendee = parsed
            .children("VEVENT")
            .next()
            .unwrap()
            .prop("ATTENDEE")
            .unwrap()
            .clone();
        assert_eq!(attendee.raw_param("CN"), Some("\"Info, Mailypoppins\""));
        assert_eq!(attendee.param("PARTSTAT"), Some("NEEDS-ACTION"));
        assert_eq!(attendee.param("ROLE"), Some("REQ-PARTICIPANT"));
        assert_eq!(attendee.value, "mailto:info@mailypoppins.com");
        assert!(text.contains("LOCATION:Room\\; one\r\n"), "{text}");
        let expanded = read(&calendar);
        let event = &expanded.events[0];
        assert!(input().matches(event), "{event:#?}");
        assert_eq!(event.transaction_id.as_deref(), Some("tx 1"));
        assert_eq!(event.own_response, OwnResponse::Organizer);
        assert_eq!(
            event.attendees[0].name.as_deref(),
            Some("Info, Mailypoppins")
        );
    }

    /// A weekly series writes its rule and its end, and each occurrence
    /// keeps 03:00 in Berlin across the end of summer time.
    #[test]
    fn a_series_is_written_in_its_zone_with_its_rule() {
        let mut input = input();
        input.attendees.clear();
        input.time = EventTime::timed(
            at(2027, 3, 16, 2, 0),
            at(2027, 3, 16, 2, 30),
            "Europe/Berlin",
        )
        .unwrap();
        input.recurrence = Some(Recurrence {
            frequency: Frequency::Weekly,
            interval: 1,
            weekdays: vec![Weekday::Tuesday],
            day_of_month: None,
            week_index: None,
            month: None,
            first_day_of_week: None,
            start: None,
            until: NaiveDate::from_ymd_opt(2027, 3, 30),
            count: None,
        });
        let calendar = new_calendar(
            &input,
            "tx-1",
            "tx-1",
            None,
            berlin(),
            at(2026, 11, 28, 22, 0),
        )
        .unwrap();
        assert!(calendar
            .to_ics()
            .contains("RRULE:FREQ=WEEKLY;BYDAY=TU;UNTIL=20270330T215959Z\r\n"));
        let expanded = read(&calendar);
        let starts: Vec<DateTime<Utc>> = expanded
            .events
            .iter()
            .map(|e| e.utc_interval(chrono_tz::UTC).0)
            .collect();
        // 28 March 2027 moves Berlin to summer time.
        assert_eq!(
            starts,
            [
                at(2027, 3, 16, 2, 0),
                at(2027, 3, 23, 2, 0),
                at(2027, 3, 30, 1, 0)
            ]
        );
        assert!(expanded
            .series
            .unwrap()
            .recurrence
            .unwrap()
            .same_rule(input.recurrence.as_ref().unwrap()));
    }

    /// A change to one occurrence makes its override from the master, in
    /// the master's form, and leaves the others to the rule; taking another
    /// out writes an EXDATE.
    #[test]
    fn an_occurrence_is_changed_through_its_override_and_cancelled_by_an_exdate() {
        let mut input = input();
        input.time = EventTime::timed(
            at(2026, 12, 22, 2, 0),
            at(2026, 12, 22, 2, 30),
            "Europe/Berlin",
        )
        .unwrap();
        input.recurrence = Some(Recurrence {
            frequency: Frequency::Daily,
            interval: 1,
            weekdays: Vec::new(),
            day_of_month: None,
            week_index: None,
            month: None,
            first_day_of_week: None,
            start: None,
            until: None,
            count: Some(3),
        });
        let now = at(2026, 11, 28, 22, 0);
        let mut calendar = new_calendar(
            &input,
            "tx-1",
            "tx-1",
            Some("assistant@mailypoppins.com"),
            berlin(),
            now,
        )
        .unwrap();
        let second = Original::At(at(2026, 12, 23, 2, 0));
        let patch = EventPatch {
            summary: Some("mp test moved".into()),
            time: Some(
                EventTime::timed(
                    at(2026, 12, 23, 2, 15),
                    at(2026, 12, 23, 2, 45),
                    "Europe/Berlin",
                )
                .unwrap(),
            ),
            ..Default::default()
        };
        patch_occurrence(&mut calendar, second, &patch, &me(), berlin(), now).unwrap();
        exclude(
            &mut calendar,
            Original::At(at(2026, 12, 24, 2, 0)),
            &me(),
            berlin(),
            now,
        );
        let text = calendar.to_ics();
        assert!(
            text.contains("RECURRENCE-ID;TZID=Europe/Berlin:20261223T030000\r\n"),
            "{text}"
        );
        assert!(
            text.contains("EXDATE;TZID=Europe/Berlin:20261224T030000\r\n"),
            "{text}"
        );
        let expanded = read(&calendar);
        let shown: Vec<(&str, &str)> = expanded
            .events
            .iter()
            .map(|e| (e.id.as_str(), e.summary.as_str()))
            .collect();
        assert_eq!(
            shown,
            [
                ("/c/tx-1.ics#20261222T020000Z", "mp test caldav"),
                ("/c/tx-1.ics#20261223T020000Z", "mp test moved"),
            ]
        );
        // The master's change counts as an update; so does the override.
        let (master, overrides) = parts(&calendar);
        assert_eq!(master.unwrap().value("SEQUENCE"), Some("1"));
        assert_eq!(overrides[0].value("SEQUENCE"), Some("1"));
    }

    /// A cancel's comment is written as the `COMMENT` of the event, or of
    /// its occurrence through the override, and nothing else changes: no
    /// `STATUS:CANCELLED` (Zimbra drops such an event without telling
    /// anybody) and no raised `SEQUENCE` (no update goes out), so the
    /// CANCEL the server sends when the event is taken out carries it.
    #[test]
    fn a_cancel_comment_is_written_without_cancelling_or_updating() {
        let now = at(2026, 11, 28, 22, 0);
        let mut single = new_calendar(
            &input(),
            "tx-1",
            "tx-1",
            Some("assistant@mailypoppins.com"),
            berlin(),
            now,
        )
        .unwrap();
        comment_cancel(&mut single, None, "Off, sorry", berlin()).unwrap();
        let (master, _) = parts(&single);
        let master = master.unwrap();
        assert_eq!(master.text("COMMENT").as_deref(), Some("Off, sorry"));
        assert_eq!(master.value("STATUS"), None);
        assert_eq!(master.value("SEQUENCE"), Some("0"));
        assert!(!read(&single).events[0].cancelled);

        let mut input = input();
        input.recurrence = Some(Recurrence {
            frequency: Frequency::Daily,
            interval: 1,
            weekdays: Vec::new(),
            day_of_month: None,
            week_index: None,
            month: None,
            first_day_of_week: None,
            start: None,
            until: None,
            count: Some(3),
        });
        let mut series = new_calendar(
            &input,
            "tx-2",
            "tx-2",
            Some("assistant@mailypoppins.com"),
            berlin(),
            now,
        )
        .unwrap();
        let second = Original::At(at(2026, 12, 23, 2, 0));
        // No override to carry it: making one would mail an update first.
        let untouched = series.clone();
        assert!(comment_cancel(&mut series, Some(second), "Not this one", berlin()).is_err());
        assert_eq!(series, untouched);
        let patch = EventPatch {
            summary: Some("moved".into()),
            ..Default::default()
        };
        patch_occurrence(&mut series, second, &patch, &me(), berlin(), now).unwrap();
        comment_cancel(&mut series, Some(second), "Not this one", berlin()).unwrap();
        let (master, overrides) = parts(&series);
        assert_eq!(master.unwrap().text("COMMENT"), None);
        assert_eq!(overrides.len(), 1);
        assert_eq!(
            overrides[0].text("COMMENT").as_deref(),
            Some("Not this one")
        );
        assert_eq!(overrides[0].value("STATUS"), None);
        assert_eq!(overrides[0].value("SEQUENCE"), Some("1"));
        exclude(&mut series, second, &me(), berlin(), now);
        assert!(parts(&series).1.is_empty());
    }

    /// A change to the whole series reaches each override in every field
    /// the override still shares with the master, and leaves the fields an
    /// occurrence changed on its own.
    #[test]
    fn a_series_change_reaches_the_overrides_where_they_follow_the_master() {
        let mut calendar = ical::parse(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nSUMMARY:weekly\r\n\
             DTSTART:20261222T020000Z\r\nDTEND:20261222T023000Z\r\n\
             RRULE:FREQ=DAILY;COUNT=3\r\nSEQUENCE:1\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:x\r\nRECURRENCE-ID:20261223T020000Z\r\n\
             SUMMARY:moved\r\nDTSTART:20261223T023000Z\r\nDTEND:20261223T025000Z\r\n\
             SEQUENCE:1\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        let patch = EventPatch {
            summary: Some("renamed".into()),
            location: Some(Some("Room C".into())),
            ..Default::default()
        };
        patch_master(
            &mut calendar,
            &patch,
            &Me::default(),
            berlin(),
            at(2026, 11, 29, 1, 0),
        )
        .unwrap();
        let (master, overrides) = parts(&calendar);
        assert_eq!(master.unwrap().text("SUMMARY").as_deref(), Some("renamed"));
        assert_eq!(overrides.len(), 1);
        assert_eq!(overrides[0].text("LOCATION").as_deref(), Some("Room C"));
        assert_eq!(overrides[0].text("SUMMARY").as_deref(), Some("moved"));
        assert_eq!(overrides[0].value("DTSTART"), Some("20261223T023000Z"));
        assert_eq!(overrides[0].value("SEQUENCE"), Some("2"));
    }

    /// An occurrence an EXDATE already takes out (Zimbra turns a cancelled
    /// override into one) is not excluded twice.
    #[test]
    fn an_occurrence_already_excluded_gets_no_second_exdate() {
        let mut calendar = ical::parse(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\n\
             DTSTART;TZID=Europe/Berlin:20261222T030000\r\n\
             DTEND;TZID=Europe/Berlin:20261222T033000\r\nRRULE:FREQ=DAILY;COUNT=3\r\n\
             EXDATE;TZID=\"Europe/Berlin\":20261224T030000\r\nSEQUENCE:1\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        exclude(
            &mut calendar,
            Original::At(at(2026, 12, 24, 2, 0)),
            &me(),
            berlin(),
            at(2026, 11, 28, 22, 0),
        );
        let (master, _) = parts(&calendar);
        assert_eq!(master.unwrap().props("EXDATE").count(), 1);
    }

    /// An occurrence of a series in a zone mp does not know, or in floating
    /// time, is named in the master's own form and read in the host's zone,
    /// as the reader reads the master: the EXDATE takes out the occurrence
    /// the user saw, and an override's RECURRENCE-ID matches it.
    #[test]
    fn an_occurrence_of_an_unknown_zone_or_floating_series_is_named_as_read() {
        for (dtstart, exdate, recurrence_id) in [
            (
                "DTSTART;TZID=\"Customized Time Zone\":20261222T030000\r\n\
                 DTEND;TZID=\"Customized Time Zone\":20261222T033000",
                "EXDATE;TZID=\"Customized Time Zone\":20261224T030000\r\n",
                "RECURRENCE-ID;TZID=\"Customized Time Zone\":20261223T030000\r\n",
            ),
            (
                "DTSTART:20261222T030000\r\nDTEND:20261222T033000",
                "EXDATE:20261224T030000\r\n",
                "RECURRENCE-ID:20261223T030000\r\n",
            ),
        ] {
            let mut calendar = ical::parse(&format!(
                "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nSUMMARY:daily\r\n{dtstart}\r\n\
                 RRULE:FREQ=DAILY;COUNT=3\r\nSEQUENCE:0\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            ))
            .unwrap();
            let now = at(2026, 11, 28, 22, 0);
            // 03:00 in Berlin, the host's zone, in winter.
            let second = Original::At(at(2026, 12, 23, 2, 0));
            let third = Original::At(at(2026, 12, 24, 2, 0));
            let patch = EventPatch {
                summary: Some("moved".into()),
                ..Default::default()
            };
            patch_occurrence(&mut calendar, second, &patch, &Me::default(), berlin(), now).unwrap();
            exclude(&mut calendar, third, &me(), berlin(), now);
            let text = calendar.to_ics();
            assert!(text.contains(exdate), "{text}");
            assert!(text.contains(recurrence_id), "{text}");
            let shown: Vec<(String, String)> = read_in(&calendar, berlin())
                .events
                .iter()
                .map(|e| (e.id.clone(), e.summary.clone()))
                .collect();
            assert_eq!(
                shown,
                [
                    ("/c/tx-1.ics#20261222T020000Z".into(), "daily".into()),
                    ("/c/tx-1.ics#20261223T020000Z".into(), "moved".into()),
                ]
            );
        }
    }

    /// A daily series of four in Berlin at 03:00 with its third occurrence
    /// taken out, its second renamed and its fourth moved to 05:00.
    fn series_with_exceptions() -> Component {
        ical::parse(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nSUMMARY:daily\r\n\
             DTSTART;TZID=Europe/Berlin:20261222T030000\r\n\
             DTEND;TZID=Europe/Berlin:20261222T033000\r\nRRULE:FREQ=DAILY;COUNT=4\r\n\
             EXDATE;TZID=Europe/Berlin:20261224T030000\r\nSEQUENCE:0\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:x\r\nRECURRENCE-ID;TZID=Europe/Berlin:20261223T030000\r\n\
             SUMMARY:renamed\r\nDTSTART;TZID=Europe/Berlin:20261223T030000\r\n\
             DTEND;TZID=Europe/Berlin:20261223T033000\r\nSEQUENCE:0\r\nEND:VEVENT\r\n\
             BEGIN:VEVENT\r\nUID:x\r\nRECURRENCE-ID;TZID=Europe/Berlin:20261225T030000\r\n\
             SUMMARY:daily\r\nDTSTART;TZID=Europe/Berlin:20261225T050000\r\n\
             DTEND;TZID=Europe/Berlin:20261225T053000\r\nSEQUENCE:0\r\nEND:VEVENT\r\n\
             END:VCALENDAR\r\n",
        )
        .unwrap()
    }

    /// `patch` on [`series_with_exceptions`]: the resource written, and
    /// each event read back in Berlin as its id key, summary and UTC span.
    fn retimed(patch: &EventPatch) -> (String, Vec<(String, String, String, String)>) {
        let mut calendar = series_with_exceptions();
        patch_master(
            &mut calendar,
            patch,
            &Me::default(),
            berlin(),
            at(2026, 11, 29, 1, 0),
        )
        .unwrap();
        let shown = read_in(&calendar, berlin())
            .events
            .iter()
            .map(|e| {
                let (start, end) = e.utc_interval(berlin());
                (
                    event::split_id(&e.id).1.unwrap_or_default().to_string(),
                    e.summary.clone(),
                    ical::utc_value(start),
                    ical::utc_value(end),
                )
            })
            .collect();
        (calendar.to_ics(), shown)
    }

    fn berlin_time(day: u32, from: (u32, u32), to: (u32, u32)) -> EventPatch {
        EventPatch {
            time: Some(
                EventTime::timed(
                    at(2026, 12, day, from.0, from.1),
                    at(2026, 12, day, to.0, to.1),
                    "Europe/Berlin",
                )
                .unwrap(),
            ),
            ..Default::default()
        }
    }

    fn shown(rows: &[(&str, &str, &str, &str)]) -> Vec<(String, String, String, String)> {
        rows.iter()
            .map(|(a, b, c, d)| (a.to_string(), b.to_string(), c.to_string(), d.to_string()))
            .collect()
    }

    /// A new end for a series keeps its exceptions, and an occurrence
    /// changed in other fields than its time takes the new length; a start
    /// moved within its day moves every EXDATE and RECURRENCE-ID with it, so
    /// the same occurrences stay out or changed, a moved one keeping its own
    /// time.
    #[test]
    fn a_new_series_time_on_the_same_day_carries_its_exceptions() {
        let (text, events) = retimed(&berlin_time(22, (2, 0), (2, 45)));
        assert!(
            text.contains("EXDATE;TZID=Europe/Berlin:20261224T030000\r\n"),
            "{text}"
        );
        assert_eq!(
            events,
            shown(&[
                (
                    "20261222T020000Z",
                    "daily",
                    "20261222T020000Z",
                    "20261222T024500Z"
                ),
                (
                    "20261223T020000Z",
                    "renamed",
                    "20261223T020000Z",
                    "20261223T024500Z"
                ),
                (
                    "20261225T020000Z",
                    "daily",
                    "20261225T040000Z",
                    "20261225T043000Z"
                ),
            ])
        );

        let (text, events) = retimed(&berlin_time(22, (2, 15), (2, 45)));
        for line in [
            "EXDATE;TZID=Europe/Berlin:20261224T031500\r\n",
            "RECURRENCE-ID;TZID=Europe/Berlin:20261223T031500\r\n",
            "RECURRENCE-ID;TZID=Europe/Berlin:20261225T031500\r\n",
        ] {
            assert!(text.contains(line), "{line} in {text}");
        }
        assert_eq!(
            events,
            shown(&[
                (
                    "20261222T021500Z",
                    "daily",
                    "20261222T021500Z",
                    "20261222T024500Z"
                ),
                (
                    "20261223T021500Z",
                    "renamed",
                    "20261223T021500Z",
                    "20261223T024500Z"
                ),
                (
                    "20261225T021500Z",
                    "daily",
                    "20261225T040000Z",
                    "20261225T043000Z"
                ),
            ])
        );
    }

    /// A series whose start moves to another day, or whose rule changes,
    /// drops its overrides and EXDATEs: the rule then places other
    /// occurrences than the ones they named. The same rule given again
    /// keeps them.
    #[test]
    fn a_new_series_day_or_rule_drops_its_exceptions() {
        let daily = |count| Recurrence {
            frequency: Frequency::Daily,
            interval: 1,
            weekdays: Vec::new(),
            day_of_month: None,
            week_index: None,
            month: None,
            first_day_of_week: None,
            start: None,
            until: None,
            count: Some(count),
        };
        let (text, events) = retimed(&berlin_time(21, (2, 0), (2, 30)));
        assert!(
            !text.contains("EXDATE") && !text.contains("RECURRENCE-ID"),
            "{text}"
        );
        assert_eq!(events.len(), 4);
        let (text, events) = retimed(&EventPatch {
            recurrence: Some(daily(5)),
            ..Default::default()
        });
        assert!(
            !text.contains("EXDATE") && !text.contains("RECURRENCE-ID"),
            "{text}"
        );
        assert_eq!(events.len(), 5);
        let (text, events) = retimed(&EventPatch {
            recurrence: Some(daily(4)),
            ..Default::default()
        });
        assert!(
            text.contains("EXDATE") && text.contains("RECURRENCE-ID"),
            "{text}"
        );
        assert_eq!(events.len(), 3);
    }

    /// An attendee who stays keeps the parameters the server holds: a room
    /// stays a room and a group a group, and a role changed on a group
    /// changes its ROLE alone.
    #[test]
    fn an_attendee_who_stays_keeps_its_parameters() {
        let mut calendar = ical::parse(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nSUMMARY:rooms\r\n\
             DTSTART:20261222T020000Z\r\nDTEND:20261222T023000Z\r\n\
             ORGANIZER:mailto:assistant@mailypoppins.com\r\n\
             ATTENDEE;CUTYPE=ROOM;ROLE=NON-PARTICIPANT;PARTSTAT=ACCEPTED:mailto:room@x.org\r\n\
             ATTENDEE;CUTYPE=GROUP;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION:mailto:team@x.org\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        let attendee = |email: &str, role| AttendeeInput {
            email: email.into(),
            name: None,
            role,
        };
        let patch = EventPatch {
            attendees: Some(vec![
                attendee("room@x.org", AttendeeRole::Resource),
                attendee("team@x.org", AttendeeRole::Optional),
                attendee("info@mailypoppins.com", AttendeeRole::Resource),
            ]),
            ..Default::default()
        };
        patch_master(
            &mut calendar,
            &patch,
            &me(),
            berlin(),
            at(2026, 11, 29, 1, 0),
        )
        .unwrap();
        let (master, _) = parts(&calendar);
        let params = |address: &str| -> Vec<(String, String)> {
            master
                .unwrap()
                .props("ATTENDEE")
                .find(|p| p.address().as_deref() == Some(address))
                .unwrap()
                .params
                .clone()
        };
        let pairs = |list: &[(&str, &str)]| -> Vec<(String, String)> {
            list.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert_eq!(
            params("room@x.org"),
            pairs(&[
                ("CUTYPE", "ROOM"),
                ("ROLE", "NON-PARTICIPANT"),
                ("PARTSTAT", "ACCEPTED")
            ])
        );
        assert_eq!(
            params("team@x.org"),
            pairs(&[
                ("CUTYPE", "GROUP"),
                ("ROLE", "OPT-PARTICIPANT"),
                ("PARTSTAT", "NEEDS-ACTION")
            ])
        );
        assert_eq!(
            params("info@mailypoppins.com"),
            pairs(&[
                ("PARTSTAT", "NEEDS-ACTION"),
                ("RSVP", "TRUE"),
                ("ROLE", "NON-PARTICIPANT"),
                ("CUTYPE", "RESOURCE")
            ])
        );
    }

    /// A new description drops the HTML one Outlook and Zimbra keep beside
    /// it (`X-ALT-DESC`), which a client would show instead of the new
    /// text; a change that leaves the description alone keeps it.
    #[test]
    fn a_new_description_drops_the_html_one() {
        let held = ical::parse(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nSUMMARY:notes\r\n\
             DTSTART:20261222T020000Z\r\nDTEND:20261222T023000Z\r\n\
             DESCRIPTION:old text\r\n\
             X-ALT-DESC;FMTTYPE=text/html:<html><body>old text</body></html>\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        let now = at(2026, 11, 29, 1, 0);
        let mut renamed = held.clone();
        let patch = EventPatch {
            summary: Some("renamed".into()),
            ..Default::default()
        };
        patch_master(&mut renamed, &patch, &me(), berlin(), now).unwrap();
        assert!(renamed.to_ics().contains("X-ALT-DESC"));
        for body in [Some("new text".to_string()), None] {
            let mut changed = held.clone();
            let patch = EventPatch {
                body: Some(body),
                ..Default::default()
            };
            patch_master(&mut changed, &patch, &me(), berlin(), now).unwrap();
            let text = changed.to_ics();
            assert!(!text.contains("X-ALT-DESC"), "{text}");
        }
    }

    /// A meeting the user organizes under another of its addresses is the
    /// user's own: a change raises its SEQUENCE, which the attendees read
    /// an update by.
    #[test]
    fn a_meeting_organized_under_an_alias_is_updated_as_the_users_own() {
        let mut calendar = ical::parse(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nSUMMARY:aliased\r\n\
             DTSTART:20261222T020000Z\r\nDTEND:20261222T023000Z\r\nSEQUENCE:3\r\n\
             ORGANIZER:mailto:Alias@MailyPoppins.com\r\n\
             ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:info@mailypoppins.com\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        let me = Me {
            addresses: vec![
                "assistant@mailypoppins.com".into(),
                "alias@mailypoppins.com".into(),
            ],
        };
        let patch = EventPatch {
            summary: Some("renamed".into()),
            ..Default::default()
        };
        patch_master(&mut calendar, &patch, &me, berlin(), at(2026, 11, 29, 1, 0)).unwrap();
        let (master, _) = parts(&calendar);
        assert_eq!(master.unwrap().value("SEQUENCE"), Some("4"));
    }

    /// An answer sets the user's own PARTSTAT and the comment, and an
    /// answer without a reply tells the server through SCHEDULE-AGENT.
    #[test]
    fn an_answer_sets_the_own_partstat() {
        let mut calendar = ical::parse(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:i1\r\nDTSTART:20261222T020000Z\r\n\
             DTEND:20261222T023000Z\r\nORGANIZER;CN=Info:mailto:info@mailypoppins.com\r\n\
             ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:Assistant@MailyPoppins.com\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        let now = at(2026, 11, 28, 22, 0);
        answer(
            &mut calendar,
            None,
            &me(),
            Answer {
                response: Response::Tentative,
                comment: Some("maybe, later"),
                send: false,
            },
            berlin(),
            now,
        )
        .unwrap();
        let text = calendar.to_ics();
        assert!(
            text.contains("ATTENDEE;PARTSTAT=TENTATIVE;RSVP=TRUE:mailto:Assistant@"),
            "{text}"
        );
        assert!(text.contains("COMMENT:maybe\\, later\r\n"), "{text}");
        assert!(
            text.contains("ORGANIZER;CN=Info;SCHEDULE-AGENT=CLIENT:mailto:"),
            "{text}"
        );
        answer(
            &mut calendar,
            None,
            &me(),
            Answer {
                response: Response::Accept,
                comment: None,
                send: true,
            },
            berlin(),
            now,
        )
        .unwrap();
        let text = calendar.to_ics();
        assert!(!text.contains("SCHEDULE-AGENT"), "{text}");
        assert!(!text.contains("COMMENT"), "{text}");
        let stranger = Me {
            addresses: vec!["nobody@x.org".into()],
        };
        assert!(answer(
            &mut calendar,
            None,
            &stranger,
            Answer {
                response: Response::Accept,
                comment: None,
                send: true,
            },
            berlin(),
            now,
        )
        .is_err());
    }

    /// An answer to the whole series is the user's answer on every event of
    /// the resource, the overrides included, and whether the organizer is
    /// told is set on every ORGANIZER, so a later answer that is sent
    /// leaves none at SCHEDULE-AGENT=CLIENT; an answer to one occurrence
    /// stays on its override.
    #[test]
    fn a_series_answer_reaches_every_occurrence() {
        let mut calendar = ical::parse(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:i1\r\nDTSTART:20261222T020000Z\r\n\
             DTEND:20261222T023000Z\r\nRRULE:FREQ=DAILY;COUNT=3\r\n\
             ORGANIZER;CN=Info:mailto:info@mailypoppins.com\r\n\
             ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:assistant@mailypoppins.com\r\n\
             END:VEVENT\r\nBEGIN:VEVENT\r\nUID:i1\r\nRECURRENCE-ID:20261223T020000Z\r\n\
             DTSTART:20261223T030000Z\r\nDTEND:20261223T033000Z\r\n\
             ORGANIZER;CN=Info:mailto:info@mailypoppins.com\r\n\
             ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:assistant@mailypoppins.com\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n",
        )
        .unwrap();
        let now = at(2026, 11, 28, 22, 0);
        let reply = |response, send| Answer {
            response,
            comment: Some("from the series"),
            send,
        };
        answer(
            &mut calendar,
            None,
            &me(),
            reply(Response::Decline, false),
            berlin(),
            now,
        )
        .unwrap();
        for part in calendar.children("VEVENT") {
            let text = part.to_ics();
            assert!(text.contains("PARTSTAT=DECLINED"), "{text}");
            assert!(text.contains("COMMENT:from the series"), "{text}");
            assert!(text.contains("SCHEDULE-AGENT=CLIENT"), "{text}");
        }
        answer(
            &mut calendar,
            None,
            &me(),
            reply(Response::Accept, true),
            berlin(),
            now,
        )
        .unwrap();
        for part in calendar.children("VEVENT") {
            let text = part.to_ics();
            assert!(text.contains("PARTSTAT=ACCEPTED"), "{text}");
            assert!(!text.contains("SCHEDULE-AGENT"), "{text}");
        }
        let second = Original::At(at(2026, 12, 23, 2, 0));
        answer(
            &mut calendar,
            Some(second),
            &me(),
            reply(Response::Tentative, true),
            berlin(),
            now,
        )
        .unwrap();
        let (master, overrides) = parts(&calendar);
        assert!(master.unwrap().to_ics().contains("PARTSTAT=ACCEPTED"));
        assert!(overrides[0].to_ics().contains("PARTSTAT=TENTATIVE"));
    }

    #[test]
    fn rules_are_written_as_rrule_values() {
        let all_day = EventTime::all_day(
            NaiveDate::from_ymd_opt(2027, 1, 28).unwrap(),
            NaiveDate::from_ymd_opt(2027, 1, 29).unwrap(),
        )
        .unwrap();
        let last_thursday = Recurrence {
            frequency: Frequency::Monthly,
            interval: 2,
            weekdays: vec![Weekday::Thursday],
            day_of_month: None,
            week_index: Some(WeekIndex::Last),
            month: None,
            first_day_of_week: None,
            start: None,
            until: NaiveDate::from_ymd_opt(2027, 12, 31),
            count: None,
        };
        assert_eq!(
            rrule_of(&last_thursday, &all_day),
            "FREQ=MONTHLY;INTERVAL=2;BYDAY=-1TH;UNTIL=20271231"
        );
        let last_weekday = Recurrence {
            weekdays: vec![Weekday::Monday, Weekday::Friday],
            until: None,
            count: Some(6),
            interval: 1,
            ..last_thursday
        };
        assert_eq!(
            rrule_of(&last_weekday, &all_day),
            "FREQ=MONTHLY;BYDAY=MO,FR;BYSETPOS=-1;COUNT=6"
        );
    }

    /// The generated VTIMEZONE names Berlin's two offsets and their changes,
    /// and a zone with one offset gets one standard component.
    #[test]
    fn a_vtimezone_is_built_from_the_zone_rules() {
        let zone = vtimezone(berlin(), 2027).unwrap();
        let text = zone.to_ics();
        assert!(text.contains("BEGIN:STANDARD\r\nDTSTART:20261025T030000\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nTZNAME:CET\r\n"), "{text}");
        assert!(text.contains("BEGIN:DAYLIGHT\r\nDTSTART:20260329T020000\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nTZNAME:CEST\r\n"), "{text}");
        assert!(text.contains("RDATE:20270328T020000\r\n"), "{text}");
        let tokyo = vtimezone("Asia/Tokyo".parse().unwrap(), 2027)
            .unwrap()
            .to_ics();
        assert!(
            tokyo.contains("TZOFFSETFROM:+0900\r\nTZOFFSETTO:+0900\r\n"),
            "{tokyo}"
        );
        assert!(vtimezone(chrono_tz::UTC, 2027).is_none());
    }

    /// A transaction id names its resource one to one: the characters a
    /// path or a UID could trip on, and the escape itself, are written as
    /// their bytes, so two ids never share a resource.
    #[test]
    fn a_transaction_id_names_its_resource() {
        assert_eq!(
            resource_name("6f1c2b9e-0d4a-4c1f-9a7e-5b3d2c1a0f9e"),
            "6f1c2b9e-0d4a-4c1f-9a7e-5b3d2c1a0f9e"
        );
        assert_eq!(resource_name(" 6f1c/ab:9"), "_206f1c_2fab_3a9");
        assert_eq!(resource_name("a.b_c-d"), "a.b_5fc-d");
        assert_eq!(resource_name("é"), "_c3_a9");
        assert_ne!(resource_name("tx 1"), resource_name("tx-1"));
        assert_ne!(resource_name("tx_201"), resource_name("tx 1"));
    }
}
