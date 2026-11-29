//! iCalendar (iMIP) receive-side parsing.
//!
//! Turns a raw `text/calendar` payload (the sidecar `.ics` bytes) into an
//! [`ParsedEvent`] that the email writer serializes into the `event:`
//! frontmatter block (see `.agents/plans/calendar-invites.md`, D2/D5/D6).
//!
//! Parsing is strictly best-effort: any failure returns `None` and the caller
//! still persists the sidecar `.ics` and the email itself. A malformed invite
//! must never fail an email save.

use std::str::FromStr;

use chrono::TimeZone;
use chrono_tz::Tz;
use icalendar::{Calendar, CalendarComponent, Component, DatePerhapsTime, EventLike, PartStat};

use crate::types::{EventAttendee, EventFrontmatter};

/// A parsed calendar attendee with its participation status.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedAttendee {
    pub address: String,
    pub status: String,
}

/// The subset of a `VEVENT` we surface into frontmatter.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedEvent {
    pub uid: Option<String>,
    /// `RECURRENCE-ID` when the payload addresses a single occurrence of a
    /// recurring series rather than the whole series (#0031). Rendered the
    /// same way `DTSTART` is, which keeps the offset of a `TZID` time, so the
    /// text of one instant differs between its UTC and its `TZID` forms; the
    /// fold matches them by [`crate::reconcile::occurrence_key`] (PERSO-302).
    /// `None` means "the whole series", and `(uid, recurrence_id)` is the
    /// identity a CANCEL/update applies to.
    pub recurrence_id: Option<String>,
    pub method: Option<String>,
    pub sequence: u32,
    /// `DTSTAMP` as an RFC3339 UTC string, when present. Used by REPLY
    /// reconciliation (#0030) as the latest-wins tiebreaker between multiple
    /// replies from the same attendee within one sequence.
    pub dtstamp: Option<String>,
    pub summary: Option<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub location: Option<String>,
    pub organizer: Option<String>,
    pub recurrence: Option<String>,
    pub attendees: Vec<ParsedAttendee>,
    /// Whether the payload carries [`UNINVITE_PROPERTY`]: a `METHOD:CANCEL`
    /// mp sent as the organizer to the attendees an update dropped, which
    /// uninvites them and never ends the meeting (PERSO-204).
    pub uninvite: bool,
}

/// The property mp writes, `TRUE`, on the cancellation an organizer's
/// update sends the attendees it drops, so the organizer's own agenda reads
/// its sent copy as their uninvitation even when it names every attendee of
/// the version the agenda still holds (an update that replaces them all and
/// waits in the outbox). The attendees get the same bytes; a receiver
/// ignores an `X-` property it does not know (RFC 5545 3.8.8.2).
pub const UNINVITE_PROPERTY: &str = "X-MAILYPOPPINS-UNINVITE";

/// Detect whether a MIME content-type is an iCalendar payload.
pub fn is_calendar_mimetype(mimetype: &str) -> bool {
    mimetype.eq_ignore_ascii_case("text/calendar")
        || mimetype.eq_ignore_ascii_case("application/ics")
}

/// Detect whether a filename looks like an `.ics` calendar attachment
/// (used for the Graph path, where parts arrive as named attachments).
pub fn is_ics_filename(name: &str) -> bool {
    name.rsplit('.')
        .next()
        .map(|ext| ext.eq_ignore_ascii_case("ics"))
        .unwrap_or(false)
}

/// Whether raw `.ics` bytes are an actual iMIP invite, i.e. they parse as a
/// `VCALENDAR` carrying a `METHOD` property (REQUEST/REPLY/CANCEL/...).
///
/// This is the decisive test for lifting a calendar part to the `invite.ics`
/// sidecar plus an `event:` block. A plain `.ics` export (no `METHOD`) is not
/// an invite and stays a regular attachment. Never panics.
pub fn is_imip_invite(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let Ok(calendar) = Calendar::from_str(text) else {
        return false;
    };
    calendar
        .property_value("METHOD")
        .map(|m| !m.trim().is_empty())
        .unwrap_or(false)
}

/// The iMIP payload the raw RFC 822 message `raw` carries, parsed: its first
/// calendar part with a `METHOD` ([`crate::parse::extract_calendar_ics`]);
/// `None` for a message with none, or one that does not parse.
pub fn itip_of_message(raw: &[u8]) -> Option<ParsedEvent> {
    let mail = mailparse::parse_mail(raw).ok()?;
    let ics = crate::parse::extract_calendar_ics(&mail)?;
    parse_ics(&ics)
}

/// Parse raw `.ics` bytes into a [`ParsedEvent`]. Returns `None` when the bytes
/// are not valid UTF-8, do not parse as a `VCALENDAR`, or contain no `VEVENT`.
///
/// Never panics; every extraction step degrades to a missing field.
pub fn parse_ics(bytes: &[u8]) -> Option<ParsedEvent> {
    let text = std::str::from_utf8(bytes).ok()?;
    let calendar = Calendar::from_str(text).ok()?;

    let method = calendar
        .property_value("METHOD")
        .map(|m| m.trim().to_uppercase());

    // The series' master when the payload holds it, wherever it is listed,
    // as the reply to it answers the whole series
    // (`invite::reply_context_from_ics`); else its first VEVENT, an
    // occurrence it is about alone.
    let events: Vec<_> = calendar
        .components
        .iter()
        .filter_map(|c| match c {
            CalendarComponent::Event(e) => Some(e),
            _ => None,
        })
        .collect();
    let event = events
        .iter()
        .find(|e| e.properties().get("RECURRENCE-ID").is_none())
        .or_else(|| events.first())
        .copied()?;

    let uid = event.get_uid().map(|s| s.to_string());
    let recurrence_id = event
        .properties()
        .get("RECURRENCE-ID")
        .and_then(DatePerhapsTime::from_property)
        .and_then(format_date_perhaps_time);
    let sequence = event.get_sequence().unwrap_or(0);
    let dtstamp = event
        .get_timestamp()
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    let summary = event.get_summary().map(|s| s.to_string());
    let location = event.get_location().map(|s| s.to_string());
    let organizer = event
        .property_value("ORGANIZER")
        .map(strip_mailto)
        .map(|s| s.to_string());

    let dtstart = event.get_start();
    let start_zone = dtstart.as_ref().and_then(zone_of_start);
    let start = dtstart.and_then(format_date_perhaps_time);
    let end = event.get_end().and_then(format_date_perhaps_time);

    // The rule in the words a server event's card uses, its UNTIL read in
    // the zone of DTSTART; a rule the model cannot hold keeps its raw text.
    let recurrence = event
        .property_value("RRULE")
        .map(|rrule| {
            crate::calendar_model::Recurrence::from_rrule(rrule, start_zone.unwrap_or(Tz::UTC))
                .map_or_else(|| rrule.trim().to_string(), |rule| rule.describe())
        })
        .filter(|s| !s.is_empty());

    let attendees = event
        .get_attendees()
        .into_iter()
        .map(|att| ParsedAttendee {
            address: strip_mailto(&att.cal_address).to_string(),
            status: partstat_to_str(att.part_stat).to_string(),
        })
        .filter(|a| !a.address.is_empty())
        .collect();
    let uninvite = event
        .property_value(UNINVITE_PROPERTY)
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("TRUE"));

    Some(ParsedEvent {
        uid,
        recurrence_id,
        method,
        sequence,
        dtstamp,
        summary,
        start,
        end,
        location,
        organizer,
        recurrence,
        attendees,
        uninvite,
    })
}

/// Build the frontmatter `event:` block from a [`ParsedEvent`].
/// `rsvp` starts unset (`needs-action`) — the user has not yet responded.
pub fn event_frontmatter(parsed: &ParsedEvent) -> EventFrontmatter {
    EventFrontmatter {
        uid: parsed.uid.clone(),
        recurrence_id: parsed.recurrence_id.clone(),
        method: parsed.method.clone(),
        sequence: parsed.sequence,
        summary: parsed.summary.clone(),
        start: parsed.start.clone(),
        end: parsed.end.clone(),
        location: parsed.location.clone(),
        organizer: parsed.organizer.clone(),
        rsvp: "needs-action".to_string(),
        recurrence: parsed.recurrence.clone().unwrap_or_default(),
        // Derived state, folded in by `crate::reconcile::fold_status` where
        // the whole account's payloads are visible; a single ics cannot know
        // whether it was cancelled or superseded later.
        cancelled: false,
        superseded: false,
        cancelled_instances: Vec::new(),
        attendees: parsed
            .attendees
            .iter()
            .map(|a| EventAttendee {
                address: a.address.clone(),
                status: a.status.clone(),
            })
            .collect(),
    }
}

/// Strip a leading `mailto:` (case-insensitive) from a CAL-ADDRESS.
///
/// Shared with [`crate::invite`]. The prefix is read with `get(..7)` so a
/// bare non-ASCII name (`ATTENDEE:José Ñu`) whose byte 7 is not a char
/// boundary is returned as-is instead of panicking.
pub(crate) fn strip_mailto(addr: &str) -> &str {
    let trimmed = addr.trim();
    if trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("mailto:"))
    {
        trimmed[7..].trim()
    } else {
        trimmed
    }
}

/// Map an icalendar `PartStat` to our lowercase status vocabulary.
/// Unknown / missing statuses degrade to `needs-action`.
fn partstat_to_str(part_stat: Option<PartStat>) -> &'static str {
    match part_stat {
        Some(PartStat::Accepted) => "accepted",
        Some(PartStat::Declined) => "declined",
        Some(PartStat::Tentative) => "tentative",
        _ => "needs-action",
    }
}

/// A wall-clock time in `tz` as an instant, the way RFC 5545 section 3.3.5
/// resolves the two DST edge cases: a time that happens twice (the autumn
/// fold) is its first occurrence, and a time that never happens (the spring
/// gap) is read with the offset in force before the gap, which lands it the
/// gap's length later (02:30 in Berlin's spring gap is 03:30+02:00).
pub fn resolve_local(
    tz: &chrono_tz::Tz,
    local: &chrono::NaiveDateTime,
) -> Option<chrono::DateTime<chrono_tz::Tz>> {
    if let Some(zoned) = tz.from_local_datetime(local).earliest() {
        return Some(zoned);
    }
    // In a gap: find the offset of the last wall-clock time before it. No
    // zone has a gap longer than a day, so probing an hour at a time back
    // from the gap finds one.
    let before = (1..=24).find_map(|hours| {
        tz.from_local_datetime(&(*local - chrono::Duration::hours(hours)))
            .latest()
    })?;
    let utc = *local
        - chrono::Duration::seconds(i64::from(
            chrono::Offset::fix(before.offset()).local_minus_utc(),
        ));
    Some(tz.from_utc_datetime(&utc))
}

/// The IANA zone a `TZID` names, read as IANA first and as a Windows name
/// (`W. Europe Standard Time`) second.
pub(crate) fn zone_of_tzid(tzid: &str) -> Option<Tz> {
    tzid.parse::<Tz>().ok().or_else(|| {
        crate::windows_zones::windows_zone_to_iana(tzid.trim()).and_then(|iana| iana.parse().ok())
    })
}

/// The zone a `DTSTART` is written in: its `TZID`'s, UTC for a UTC time, and
/// none for a floating time or a date.
fn zone_of_start(start: &DatePerhapsTime) -> Option<Tz> {
    use icalendar::CalendarDateTime;
    match start {
        DatePerhapsTime::DateTime(CalendarDateTime::WithTimezone { tzid, .. }) => {
            zone_of_tzid(tzid)
        }
        DatePerhapsTime::DateTime(CalendarDateTime::Utc(_)) => Some(Tz::UTC),
        _ => None,
    }
}

/// Render a `DTSTART`/`DTEND` value as an RFC3339 string.
///
/// - UTC times → `...Z`-equivalent offset (`+00:00`).
/// - `TZID` times → resolved against the IANA zone, preserving the wall-clock
///   offset (e.g. `+02:00`). A Windows zone name, which Outlook writes
///   (`W. Europe Standard Time`), is mapped to its IANA zone first. If the
///   `TZID` is still unknown, fall back to the naive local time with no
///   offset (still a useful, if offset-less, timestamp).
/// - Floating times → naive local time, no offset.
/// - Date-only values → midnight naive local time.
fn format_date_perhaps_time(dpt: DatePerhapsTime) -> Option<String> {
    use icalendar::CalendarDateTime;
    match dpt {
        DatePerhapsTime::DateTime(CalendarDateTime::Utc(dt)) => {
            Some(dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        }
        DatePerhapsTime::DateTime(CalendarDateTime::Floating(naive)) => {
            Some(naive.format("%Y-%m-%dT%H:%M:%S").to_string())
        }
        DatePerhapsTime::DateTime(CalendarDateTime::WithTimezone { date_time, tzid }) => {
            if let Some(tz) = zone_of_tzid(&tzid) {
                if let Some(zoned) = resolve_local(&tz, &date_time) {
                    return Some(zoned.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
                }
            }
            // Unknown zone: keep the wall-clock time without an offset.
            Some(date_time.format("%Y-%m-%dT%H:%M:%S").to_string())
        }
        DatePerhapsTime::Date(date) => Some(date.format("%Y-%m-%dT00:00:00").to_string()),
    }
}

/// The current instant as an agenda `start_sort`-comparable UTC key.
///
/// The one place that mints one, because the keys it is compared against are
/// minted by `mailypoppins::agenda` and a second format would make "upcoming"
/// mean two things. Here rather than beside them because the comparison is the
/// client's: the TUI recomputes the visible agenda on every `t`.
pub fn now_sort_key() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Berlin wall-clock time in the autumn fold is its first pass (+02:00),
    /// and one in the spring gap moves forward by the gap (RFC 5545 3.3.5).
    #[test]
    fn a_zoned_time_in_a_dst_fold_or_gap_keeps_an_offset() {
        let berlin = |stamp: &str| {
            format_date_perhaps_time(DatePerhapsTime::DateTime(
                icalendar::CalendarDateTime::WithTimezone {
                    date_time: chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%S")
                        .unwrap(),
                    tzid: "Europe/Berlin".to_string(),
                },
            ))
            .unwrap()
        };
        assert_eq!(berlin("20261025T023000"), "2026-10-25T02:30:00+02:00");
        assert_eq!(berlin("20260329T023000"), "2026-03-29T03:30:00+02:00");
        assert_eq!(berlin("20260715T100000"), "2026-07-15T10:00:00+02:00");
    }

    #[test]
    fn strip_mailto_non_ascii_name_does_not_panic() {
        assert_eq!(strip_mailto("José Ñu"), "José Ñu");
        assert_eq!(strip_mailto(" MAILTO:a@x.com "), "a@x.com");
        let ics = "\
BEGIN:VCALENDAR\r
VERSION:2.0\r
METHOD:REQUEST\r
BEGIN:VEVENT\r
UID:u1@example.com\r
SUMMARY:Planning\r
DTSTART:20260720T120000Z\r
ORGANIZER:mailto:host@example.com\r
ATTENDEE:José Ñu\r
END:VEVENT\r
END:VCALENDAR\r
";
        let ev = parse_ics(ics.as_bytes()).expect("parses");
        assert!(
            ev.attendees.iter().any(|a| a.address == "José Ñu"),
            "attendees: {:?}",
            ev.attendees
        );
    }

    const OUTLOOK_REQUEST: &str = "\
BEGIN:VCALENDAR\r
PRODID:-//Microsoft Corporation//Outlook 16.0 MIMEDIR//EN\r
VERSION:2.0\r
METHOD:REQUEST\r
BEGIN:VTIMEZONE\r
TZID:W. Europe Standard Time\r
END:VTIMEZONE\r
BEGIN:VEVENT\r
UID:040000008200E00074C5B7101A82E00800000000@outlook.com\r
SEQUENCE:2\r
SUMMARY:LOC Day planning\r
DTSTART;TZID=W. Europe Standard Time:20260720T140000\r
DTEND;TZID=W. Europe Standard Time:20260720T150000\r
LOCATION:Room 4.12\r
ORGANIZER;CN=Chair:mailto:chair@tum.de\r
ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:a@example.com\r
ATTENDEE;PARTSTAT=ACCEPTED:mailto:b@example.com\r
END:VEVENT\r
END:VCALENDAR\r
";

    // Google-style: UTC times (Z suffix), RRULE, no TZID.
    const GOOGLE_REQUEST: &str = "\
BEGIN:VCALENDAR\r
PRODID:-//Google Inc//Google Calendar 70.9054//EN\r
VERSION:2.0\r
METHOD:REQUEST\r
BEGIN:VEVENT\r
UID:abc123@google.com\r
SEQUENCE:0\r
SUMMARY:Weekly sync\r
DTSTART:20260720T120000Z\r
DTEND:20260720T130000Z\r
RRULE:FREQ=WEEKLY;BYDAY=MO\r
ORGANIZER:mailto:host@gmail.com\r
ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:guest@example.com\r
END:VEVENT\r
END:VCALENDAR\r
";

    const REPLY: &str = "\
BEGIN:VCALENDAR\r
VERSION:2.0\r
METHOD:REPLY\r
BEGIN:VEVENT\r
UID:abc123@google.com\r
SEQUENCE:0\r
SUMMARY:Weekly sync\r
DTSTART:20260720T120000Z\r
ORGANIZER:mailto:host@gmail.com\r
ATTENDEE;PARTSTAT=ACCEPTED:mailto:guest@example.com\r
END:VEVENT\r
END:VCALENDAR\r
";

    const CANCEL: &str = "\
BEGIN:VCALENDAR\r
VERSION:2.0\r
METHOD:CANCEL\r
BEGIN:VEVENT\r
UID:abc123@google.com\r
SEQUENCE:1\r
STATUS:CANCELLED\r
SUMMARY:Weekly sync\r
END:VEVENT\r
END:VCALENDAR\r
";

    #[test]
    fn parse_outlook_request_tzid() {
        let ev = parse_ics(OUTLOOK_REQUEST.as_bytes()).unwrap();
        assert_eq!(ev.method.as_deref(), Some("REQUEST"));
        assert_eq!(
            ev.uid.as_deref(),
            Some("040000008200E00074C5B7101A82E00800000000@outlook.com")
        );
        assert_eq!(ev.sequence, 2);
        assert_eq!(ev.summary.as_deref(), Some("LOC Day planning"));
        assert_eq!(ev.location.as_deref(), Some("Room 4.12"));
        assert_eq!(ev.organizer.as_deref(), Some("chair@tum.de"));
        // W. Europe Standard Time is Outlook's Windows name for Berlin: it is
        // mapped to the IANA zone, so the times carry Berlin's offset.
        assert_eq!(ev.start.as_deref(), Some("2026-07-20T14:00:00+02:00"));
        assert_eq!(ev.end.as_deref(), Some("2026-07-20T15:00:00+02:00"));
        assert_eq!(ev.attendees.len(), 2);
        assert_eq!(ev.attendees[0].address, "a@example.com");
        assert_eq!(ev.attendees[0].status, "needs-action");
        assert_eq!(ev.attendees[1].address, "b@example.com");
        assert_eq!(ev.attendees[1].status, "accepted");
    }

    /// A `TZID` that is neither IANA nor a Windows name CLDR lists (a custom
    /// zone Outlook built) keeps the naive wall-clock time rather than
    /// dropping the field.
    #[test]
    fn parse_unknown_tzid_keeps_the_wall_clock() {
        let ics = OUTLOOK_REQUEST.replace("W. Europe Standard Time", "Customized Time Zone");
        let ev = parse_ics(ics.as_bytes()).unwrap();
        assert_eq!(ev.start.as_deref(), Some("2026-07-20T14:00:00"));
        assert_eq!(ev.end.as_deref(), Some("2026-07-20T15:00:00"));
    }

    #[test]
    fn parse_outlook_iana_tzid_has_offset() {
        // Same as Outlook but with a real IANA zone id, to prove offset output.
        let ics = OUTLOOK_REQUEST
            .replace("TZID:W. Europe Standard Time", "TZID:Europe/Berlin")
            .replace(
                "DTSTART;TZID=W. Europe Standard Time",
                "DTSTART;TZID=Europe/Berlin",
            )
            .replace(
                "DTEND;TZID=W. Europe Standard Time",
                "DTEND;TZID=Europe/Berlin",
            );
        let ev = parse_ics(ics.as_bytes()).unwrap();
        assert_eq!(ev.start.as_deref(), Some("2026-07-20T14:00:00+02:00"));
        assert_eq!(ev.end.as_deref(), Some("2026-07-20T15:00:00+02:00"));
    }

    #[test]
    fn parse_google_request_utc_and_rrule() {
        let ev = parse_ics(GOOGLE_REQUEST.as_bytes()).unwrap();
        assert_eq!(ev.method.as_deref(), Some("REQUEST"));
        assert_eq!(ev.uid.as_deref(), Some("abc123@google.com"));
        // UTC renders with the canonical `Z` designator.
        assert_eq!(ev.start.as_deref(), Some("2026-07-20T12:00:00Z"));
        assert_eq!(ev.end.as_deref(), Some("2026-07-20T13:00:00Z"));
        assert_eq!(ev.recurrence.as_deref(), Some("Weekly on Monday"));
        assert_eq!(ev.organizer.as_deref(), Some("host@gmail.com"));
    }

    #[test]
    fn parse_reply_preserved() {
        let ev = parse_ics(REPLY.as_bytes()).unwrap();
        assert_eq!(ev.method.as_deref(), Some("REPLY"));
        assert_eq!(ev.uid.as_deref(), Some("abc123@google.com"));
        assert_eq!(ev.attendees[0].status, "accepted");
    }

    #[test]
    fn parse_dtstamp_for_reply_tiebreak() {
        // DTSTAMP is surfaced as an RFC3339 UTC string for #0030's
        // latest-wins reconciliation; absence degrades to None.
        let with = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:u@x\r\nSEQUENCE:0\r\nDTSTAMP:20260710T120000Z\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:a@example.com\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let ev = parse_ics(with.as_bytes()).unwrap();
        assert_eq!(ev.dtstamp.as_deref(), Some("2026-07-10T12:00:00Z"));

        let without = REPLY; // the REPLY fixture carries no DTSTAMP
        let ev2 = parse_ics(without.as_bytes()).unwrap();
        assert_eq!(ev2.dtstamp, None);
    }

    #[test]
    fn parse_cancel_preserved() {
        let ev = parse_ics(CANCEL.as_bytes()).unwrap();
        assert_eq!(ev.method.as_deref(), Some("CANCEL"));
        assert_eq!(
            ev.recurrence_id, None,
            "a whole-series CANCEL carries no RECURRENCE-ID"
        );
        assert_eq!(ev.uid.as_deref(), Some("abc123@google.com"));
        assert_eq!(ev.sequence, 1);
    }

    #[test]
    fn malformed_ics_returns_none() {
        assert!(parse_ics(b"this is not a calendar").is_none());
        assert!(parse_ics(b"BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n").is_none()); // no VEVENT
        assert!(parse_ics(&[0xff, 0xfe, 0x00]).is_none()); // invalid UTF-8
    }

    #[test]
    fn event_frontmatter_defaults_rsvp() {
        let ev = parse_ics(GOOGLE_REQUEST.as_bytes()).unwrap();
        let fm = event_frontmatter(&ev);
        assert_eq!(fm.rsvp, "needs-action");
        assert_eq!(fm.method.as_deref(), Some("REQUEST"));
        assert_eq!(fm.attendees.len(), 1);
    }

    /// An invitation's rule reads in the words of a server event's card,
    /// and one the model cannot hold keeps its raw text.
    #[test]
    fn an_invitations_rule_reads_in_the_cards_words() {
        let rule = |rrule: &str| {
            let ics =
                GOOGLE_REQUEST.replace("RRULE:FREQ=WEEKLY;BYDAY=MO", &format!("RRULE:{rrule}"));
            parse_ics(ics.as_bytes()).unwrap().recurrence.unwrap()
        };
        assert_eq!(rule("FREQ=WEEKLY;BYDAY=MO"), "Weekly on Monday");
        assert_eq!(
            rule("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,WE;UNTIL=20270629T215959Z"),
            "Every 2 weeks on Monday, Wednesday until 2027-06-29"
        );
        assert_eq!(
            rule("FREQ=MONTHLY;BYDAY=-1TH;COUNT=6"),
            "Monthly on the last Thursday (6 times)"
        );
        assert_eq!(
            rule("FREQ=YEARLY;BYMONTH=10;BYMONTHDAY=31"),
            "Yearly on 31 October"
        );
        assert_eq!(rule("FREQ=SECONDLY"), "FREQ=SECONDLY");
    }

    /// A New York series whose last occurrence is on Tuesday 29 June ends at
    /// 23:59:59 local, which its UTC `UNTIL` writes on 30 June: the card reads
    /// it on its New York day.
    #[test]
    fn a_utc_until_reads_on_its_day_in_the_zone_of_dtstart() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nMETHOD:REQUEST\r\n\
                   BEGIN:VEVENT\r\nUID:ny-weekly@example.com\r\nDTSTAMP:20261001T090000Z\r\n\
                   DTSTART;TZID=America/New_York:20261103T090000\r\n\
                   DTEND;TZID=America/New_York:20261103T100000\r\n\
                   RRULE:FREQ=WEEKLY;BYDAY=TU;UNTIL=20270630T035959Z\r\n\
                   SUMMARY:Standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let parsed = parse_ics(ics.as_bytes()).unwrap();
        assert_eq!(
            parsed.recurrence.as_deref(),
            Some("Weekly on Tuesday until 2027-06-29")
        );
    }

    #[test]
    fn is_calendar_mimetype_detects() {
        assert!(is_calendar_mimetype("text/calendar"));
        assert!(is_calendar_mimetype("TEXT/CALENDAR"));
        assert!(is_calendar_mimetype("application/ics"));
        assert!(!is_calendar_mimetype("text/plain"));
    }

    #[test]
    fn is_ics_filename_detects() {
        assert!(is_ics_filename("invite.ics"));
        assert!(is_ics_filename("meeting.ICS"));
        assert!(!is_ics_filename("report.pdf"));
    }

    #[test]
    fn is_imip_invite_requires_method_property() {
        let invite = "BEGIN:VCALENDAR\nVERSION:2.0\nMETHOD:REQUEST\nBEGIN:VEVENT\nUID:1\nEND:VEVENT\nEND:VCALENDAR\n";
        let export =
            "BEGIN:VCALENDAR\nVERSION:2.0\nBEGIN:VEVENT\nUID:1\nEND:VEVENT\nEND:VCALENDAR\n";
        assert!(
            is_imip_invite(invite.as_bytes()),
            "VCALENDAR with METHOD is an invite"
        );
        assert!(
            !is_imip_invite(export.as_bytes()),
            "no METHOD -> not an invite"
        );
        assert!(!is_imip_invite(b"this is not a vcalendar at all"));
        assert!(
            !is_imip_invite(&[0xff, 0xfe]),
            "invalid UTF-8 -> not an invite"
        );
    }

    /// #0031: a single-occurrence payload carries a `RECURRENCE-ID`, and it is
    /// normalised exactly like `DTSTART`, so the same instance named in UTC
    /// and with a `TZID` is one identity.
    #[test]
    fn parses_recurrence_id_and_normalises_it_like_dtstart() {
        let utc = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:CANCEL\r\nBEGIN:VEVENT\r\n\
                   UID:series@x\r\nSEQUENCE:1\r\nRECURRENCE-ID:20260720T120000Z\r\n\
                   END:VEVENT\r\nEND:VCALENDAR\r\n";
        let zoned = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
                     UID:series@x\r\nSEQUENCE:1\r\n\
                     RECURRENCE-ID;TZID=Europe/Berlin:20260720T140000\r\n\
                     END:VEVENT\r\nEND:VCALENDAR\r\n";
        let utc = parse_ics(utc.as_bytes()).unwrap();
        let zoned = parse_ics(zoned.as_bytes()).unwrap();
        assert_eq!(utc.recurrence_id.as_deref(), Some("2026-07-20T12:00:00Z"));
        assert_eq!(
            zoned.recurrence_id.as_deref(),
            Some("2026-07-20T14:00:00+02:00"),
            "the zoned form keeps its own offset, as DTSTART does"
        );
    }

    /// A REQUEST that lists an occurrence's override before the series'
    /// master is about the series, as its reply answers it: the payload is
    /// read from the master wherever it is listed; one about an occurrence
    /// alone is still read from that occurrence (PERSO-348, review).
    #[test]
    fn a_request_listing_an_override_first_reads_as_its_series() {
        let override_ = "BEGIN:VEVENT\r\nUID:series@x\r\nSEQUENCE:2\r\n\
                         RECURRENCE-ID:20260721T120000Z\r\nDTSTART:20260721T150000Z\r\n\
                         SUMMARY:one moved\r\nEND:VEVENT\r\n";
        let master = "BEGIN:VEVENT\r\nUID:series@x\r\nSEQUENCE:2\r\n\
                      DTSTART:20260720T120000Z\r\nRRULE:FREQ=DAILY;COUNT=3\r\n\
                      SUMMARY:the series\r\nEND:VEVENT\r\n";
        let request = |events: &str| {
            format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n{events}END:VCALENDAR\r\n")
        };
        let series = parse_ics(request(&format!("{override_}{master}")).as_bytes()).unwrap();
        assert_eq!(series.recurrence_id, None);
        assert_eq!(series.summary.as_deref(), Some("the series"));
        assert!(series.recurrence.is_some());
        let alone = parse_ics(request(override_).as_bytes()).unwrap();
        assert_eq!(alone.recurrence_id.as_deref(), Some("2026-07-21T12:00:00Z"));
        assert_eq!(alone.summary.as_deref(), Some("one moved"));
    }
}
