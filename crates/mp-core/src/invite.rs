//! iCalendar (iMIP) building and replying (ticket #0028).
//!
//! Builds a `METHOD:REQUEST` `VCALENDAR`/`VEVENT` from resolved input and
//! renders it to the `.ics` bytes that go into the outgoing iMIP MIME message
//! (see `.agents/plans/calendar-invites.md`, D1/D7, §2). This is the counterpart
//! to the receive-side parser in [`crate::calendar`]; both use the `icalendar`
//! crate so escaping (RFC 5545 TEXT) and folding are handled by one dependency.
//!
//! The produced `.ics` round-trips through the #0027 receive path: it carries a
//! `METHOD` property (so [`crate::calendar::is_imip_invite`] lifts it to a
//! sidecar) and a single `VEVENT` that [`crate::calendar::parse_ics`] can read
//! back into an `event:` frontmatter block.

use std::str::FromStr;

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, TimeZone, Utc};
use icalendar::{Calendar, CalendarComponent, Component, Event, EventLike, Property};

mod organized;
pub use organized::*;

/// When an invited event happens: two instants, or a run of whole days.
///
/// The two are different kinds of value, not one kind with a flag: an all-day
/// event has no instant and no timezone (`DTSTART;VALUE=DATE`), so it is kept
/// as calendar dates all the way to the `VEVENT` rather than as UTC midnights.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventSpan {
    /// A timed event; `end` is strictly after `start`.
    Timed {
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    },
    /// An all-day event from `first` through `last`, both inclusive, the way a
    /// person states a range (24 Dec to 8 Jan). The `VEVENT` carries the RFC
    /// 5545 exclusive end, the day after `last`; see [`EventSpan::dtend_date`].
    AllDay { first: NaiveDate, last: NaiveDate },
}

impl EventSpan {
    /// Refuse a span no calendar would accept.
    pub fn validate(&self) -> Result<()> {
        match self {
            EventSpan::Timed { start, end } if end <= start => {
                Err(anyhow!("Invite end must be after start"))
            }
            EventSpan::AllDay { first, last } if last < first => {
                Err(anyhow!("Invite last day must not be before its first day"))
            }
            EventSpan::AllDay { last, .. } if last.succ_opt().is_none() => {
                Err(anyhow!("Invite last day is out of range"))
            }
            _ => Ok(()),
        }
    }

    /// The exclusive `DTEND` date of an all-day span (`last` + 1 day), `None`
    /// for a timed one.
    pub fn dtend_date(&self) -> Option<NaiveDate> {
        match self {
            EventSpan::AllDay { last, .. } => last.succ_opt(),
            EventSpan::Timed { .. } => None,
        }
    }

    /// The span as the invite preview prints it.
    ///
    /// A timed span keeps the two UTC instants it has always printed; an
    /// all-day span prints its inclusive dates, never an instant.
    pub fn describe(&self) -> String {
        match self {
            EventSpan::Timed { start, end } => {
                format!("{}  \u{2192}  {}", start.to_rfc3339(), end.to_rfc3339())
            }
            EventSpan::AllDay { first, last } if first == last => {
                format!("{} (all day)", first.format("%Y-%m-%d"))
            }
            EventSpan::AllDay { first, last } => {
                let days = (*last - *first).num_days() + 1;
                format!(
                    "{}  \u{2192}  {} (all day, {days} days)",
                    first.format("%Y-%m-%d"),
                    last.format("%Y-%m-%d")
                )
            }
        }
    }
}

/// The inputs needed to build a `REQUEST` invite. Times are already resolved
/// (UTC instants, or calendar dates for an all-day event); recipients are bare
/// email addresses.
#[derive(Debug, Clone)]
pub struct InviteSpec {
    /// Stable event `UID` (generate once, persist in the sent copy). An update
    /// of an invitation already sent reuses that invitation's UID.
    pub uid: String,
    /// `SEQUENCE`: 0 for a new invitation, raised for each update of the same
    /// UID so calendar clients replace the earlier version.
    pub sequence: u32,
    /// `ORGANIZER` — must equal the sending account's primary address.
    pub organizer: String,
    /// `ATTENDEE`s (from `--to`/`--cc`), deduplicated, bare addresses.
    pub attendees: Vec<String>,
    /// `SUMMARY` (the invite subject).
    pub summary: String,
    /// `DTSTART`/`DTEND`.
    pub span: EventSpan,
    /// Optional `LOCATION`.
    pub location: Option<String>,
    /// Optional `DESCRIPTION`.
    pub description: Option<String>,
}

/// Generate a stable, collision-resistant event `UID` without pulling in a UUID
/// dependency.
///
/// Format: `<40-hex-sha256-prefix>@<sender-domain>`. The hash digests the
/// current time (nanosecond precision), 16 bytes of OS randomness, and the
/// organizer address, so two invites generated on the same host in the same
/// nanosecond still differ. The `@domain` suffix (taken from the organizer's
/// email) makes it a globally-scoped RFC 5545 UID and keeps it recognisable in
/// logs / sidecars. Falls back to `mailypoppins` when the organizer has no
/// `@domain` part.
pub fn generate_uid(organizer: &str) -> String {
    use rand::RngCore;
    use sha2::{Digest, Sha256};

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let mut rand_bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut rand_bytes);

    let mut hasher = Sha256::new();
    hasher.update(now.as_nanos().to_le_bytes());
    hasher.update(rand_bytes);
    hasher.update(organizer.as_bytes());
    let digest = hasher.finalize();

    // 20 bytes -> 40 hex chars: ample collision resistance for event UIDs.
    let hex: String = digest
        .iter()
        .take(20)
        .map(|b| format!("{:02x}", b))
        .collect();

    let domain = organizer
        .rsplit('@')
        .next()
        .filter(|d| !d.is_empty() && *d != organizer)
        .unwrap_or("mailypoppins");

    format!("{}@{}", hex, domain)
}

/// Parse a user-supplied datetime into an absolute UTC instant.
///
/// Accepted forms (documented in `mp draft send --help`):
/// - RFC 3339 with an explicit offset: `2026-07-20T14:00:00+02:00`, `...Z`.
/// - Local wall-clock (no offset), interpreted in the machine's local zone:
///   `2026-07-20T14:00:00`, `2026-07-20T14:00`, `2026-07-20 14:00`.
///
/// Local wall-clock inputs are resolved against the system timezone; ambiguous
/// or non-existent local times (DST folds/gaps) resolve to the earliest valid
/// instant, and an error is returned only when no valid instant exists.
pub fn parse_datetime(input: &str) -> Result<DateTime<Utc>> {
    let s = input.trim();

    // 1. RFC 3339 (explicit offset or Z).
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc));
    }

    // 2. Local wall-clock, several separators / precisions.
    let naive = parse_naive_local(s)
        .ok_or_else(|| anyhow!("Unrecognized datetime '{}'. Use RFC3339 (2026-07-20T14:00:00+02:00), local time (2026-07-20T14:00), or a bare date (2026-12-24) for an all-day event.", input))?;

    match chrono::Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(dt) => Ok(dt.with_timezone(&Utc)),
        chrono::LocalResult::Ambiguous(earliest, _) => Ok(earliest.with_timezone(&Utc)),
        chrono::LocalResult::None => Err(anyhow!(
            "Local time '{}' does not exist in the local timezone (DST gap)",
            input
        )),
    }
}

/// [`parse_datetime`] with a wall-clock time read in `zone` rather than in
/// the process's local zone; an RFC 3339 time keeps its own offset.
pub fn parse_datetime_in(input: &str, zone: chrono_tz::Tz) -> Result<DateTime<Utc>> {
    let s = input.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc));
    }
    let naive = parse_naive_local(s)
        .ok_or_else(|| anyhow!("Unrecognized datetime '{}'. Use RFC3339 (2026-07-20T14:00:00+02:00), local time (2026-07-20T14:00), or a bare date (2026-12-24) for an all-day event.", input))?;
    match zone.from_local_datetime(&naive) {
        chrono::LocalResult::Single(dt) => Ok(dt.with_timezone(&Utc)),
        chrono::LocalResult::Ambiguous(earliest, _) => Ok(earliest.with_timezone(&Utc)),
        chrono::LocalResult::None => Err(anyhow!(
            "Local time '{input}' does not exist in {} (DST gap)",
            zone.name()
        )),
    }
}

fn parse_naive_local(s: &str) -> Option<NaiveDateTime> {
    const FORMATS: &[&str] = &[
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ];
    FORMATS
        .iter()
        .find_map(|fmt| NaiveDateTime::parse_from_str(s, fmt).ok())
}

/// Parse an ISO 8601 duration (e.g. `PT1H`, `PT30M`, `P1DT2H`) or a short
/// human form (`1h`, `90m`, `1h30m`) into a [`chrono::Duration`].
///
/// Only positive, day/hour/minute/second granularity is supported (no months
/// or years — a calendar invite duration must be an exact span).
pub fn parse_duration(input: &str) -> Result<Duration> {
    let s = input.trim();
    if s.is_empty() {
        return Err(anyhow!("Empty duration"));
    }

    let secs = if let Some(rest) = s.strip_prefix('P').or_else(|| s.strip_prefix('p')) {
        parse_iso8601_duration(rest)
    } else {
        parse_short_duration(s)
    }
    .ok_or_else(|| {
        anyhow!(
            "Unrecognized duration '{}'. Use ISO8601 (PT1H30M) or short form (1h30m).",
            input
        )
    })?;

    if secs <= 0 {
        return Err(anyhow!("Duration must be positive: {}", input));
    }
    Ok(Duration::seconds(secs))
}

/// Parse the part after `P` in an ISO 8601 duration: `[nD][T[nH][nM][nS]]`.
fn parse_iso8601_duration(rest: &str) -> Option<i64> {
    let rest = rest.to_ascii_uppercase();
    let (date_part, time_part) = match rest.split_once('T') {
        Some((d, t)) => (d, t),
        None => (rest.as_str(), ""),
    };

    let mut total: i64 = 0;
    let mut any = false;

    // Date part supports only days (weeks/months/years are not exact spans).
    if !date_part.is_empty() {
        let mut num = String::new();
        for c in date_part.chars() {
            if c.is_ascii_digit() {
                num.push(c);
            } else if c == 'D' {
                total += num.parse::<i64>().ok()? * 86_400;
                num.clear();
                any = true;
            } else {
                return None;
            }
        }
        if !num.is_empty() {
            return None; // trailing digits with no unit
        }
    }

    // Time part: H, M, S.
    let mut num = String::new();
    for c in time_part.chars() {
        if c.is_ascii_digit() {
            num.push(c);
        } else {
            let n: i64 = num.parse().ok()?;
            num.clear();
            match c {
                'H' => total += n * 3_600,
                'M' => total += n * 60,
                'S' => total += n,
                _ => return None,
            }
            any = true;
        }
    }
    if !num.is_empty() {
        return None;
    }

    if any {
        Some(total)
    } else {
        None
    }
}

/// Parse a short human duration: `1h`, `30m`, `1h30m`, `2d`, `45s`.
fn parse_short_duration(s: &str) -> Option<i64> {
    let s = s.to_ascii_lowercase();
    let mut total: i64 = 0;
    let mut num = String::new();
    let mut any = false;
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
        } else {
            let n: i64 = num.parse().ok()?;
            num.clear();
            match c {
                'd' => total += n * 86_400,
                'h' => total += n * 3_600,
                'm' => total += n * 60,
                's' => total += n,
                _ => return None,
            }
            any = true;
        }
    }
    if !num.is_empty() {
        return None; // trailing bare number with no unit
    }
    if any {
        Some(total)
    } else {
        None
    }
}

/// Build and validate an [`InviteSpec`], then render it to `.ics` bytes.
///
/// Validation: `end` strictly after `start`, at least one attendee, non-empty
/// `SUMMARY` and `ORGANIZER`. `ORGANIZER == account primary address` is enforced
/// by the caller (it owns the account identity); see `send_invite`.
pub fn build_invite_ics(spec: &InviteSpec) -> Result<String> {
    if spec.summary.trim().is_empty() {
        return Err(anyhow!("Invite summary is empty"));
    }
    if spec.organizer.trim().is_empty() {
        return Err(anyhow!("Invite organizer is empty"));
    }
    if spec.attendees.is_empty() {
        return Err(anyhow!(
            "Invite has no attendees (need at least one --to/--cc)"
        ));
    }
    if spec.uid.trim().is_empty() {
        return Err(anyhow!("Invite UID is empty"));
    }
    spec.span.validate()?;

    let mut event = Event::new();
    event
        .uid(&spec.uid)
        .sequence(spec.sequence)
        .timestamp(Utc::now()) // DTSTAMP
        .summary(&spec.summary);
    match spec.span {
        EventSpan::Timed { start, end } => {
            event.starts(start).ends(end);
        }
        EventSpan::AllDay { first, .. } => {
            // A `NaiveDate` serialises as `;VALUE=DATE:YYYYMMDD`. DTEND is the
            // exclusive day after the last one (RFC 5545 §3.6.1), so a single
            // day is DTSTART + 1; `validate` above proved it exists.
            let dtend = spec
                .span
                .dtend_date()
                .ok_or_else(|| anyhow!("Invite last day is out of range"))?;
            event.starts(first).ends(dtend);
        }
    }

    if let Some(loc) = spec.location.as_deref().filter(|s| !s.trim().is_empty()) {
        event.location(loc);
    }
    if let Some(desc) = spec.description.as_deref().filter(|s| !s.trim().is_empty()) {
        event.description(desc);
    }

    // ORGANIZER (CAL-ADDRESS). The icalendar builder has no organizer helper,
    // so append the property directly; `mailto:` prefix per RFC 5545 §3.8.4.3.
    event.append_property(Property::new(
        "ORGANIZER",
        format!("mailto:{}", spec.organizer),
    ));

    // One ATTENDEE per recipient, RSVP=TRUE so clients surface Accept/Decline.
    for addr in &spec.attendees {
        let mut prop = Property::new("ATTENDEE", format!("mailto:{}", addr));
        prop.add_parameter("ROLE", "REQ-PARTICIPANT")
            .add_parameter("PARTSTAT", "NEEDS-ACTION")
            .add_parameter("RSVP", "TRUE");
        event.append_multi_property(prop);
    }

    // METHOD:REQUEST at the VCALENDAR level (the iMIP method), which also
    // drives the `method=REQUEST` MIME parameter in `send.rs`.
    let mut calendar = itip_calendar("REQUEST");
    calendar.push(event.done());

    Ok(calendar.to_string())
}

/// The `PRODID` of every calendar mailypoppins sends.
const PRODID: &str = "-//mailypoppins//mailypoppins//EN";

/// An empty iTIP `VCALENDAR`: `VERSION`, our `PRODID` and `METHOD`.
///
/// Built from [`Calendar::empty`] because [`Calendar::new`] prefills
/// `PRODID:ICALENDAR-RS` and `CALSCALE:GREGORIAN`; the latter is the RFC 5545
/// default, which Outlook omits too.
fn itip_calendar(method: &str) -> Calendar {
    let mut calendar = Calendar::empty();
    calendar
        .append_property(Property::new("VERSION", "2.0"))
        .append_property(Property::new("PRODID", PRODID))
        .append_property(Property::new("METHOD", method));
    calendar
}

/// The three RSVP participation statuses an attendee can reply with (D3/D6).
/// Whole-series only in v1 (no per-occurrence responses).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rsvp {
    Accepted,
    Tentative,
    Declined,
}

impl Rsvp {
    /// RFC 5545 `PARTSTAT` value for the REPLY `ATTENDEE`.
    pub fn partstat(self) -> &'static str {
        match self {
            Rsvp::Accepted => "ACCEPTED",
            Rsvp::Tentative => "TENTATIVE",
            Rsvp::Declined => "DECLINED",
        }
    }

    /// Lowercase status stored in `event.rsvp` frontmatter.
    pub fn frontmatter_status(self) -> &'static str {
        match self {
            Rsvp::Accepted => "accepted",
            Rsvp::Tentative => "tentative",
            Rsvp::Declined => "declined",
        }
    }

    /// Outlook-style subject verb prefix (`Accepted:` / `Tentative:` /
    /// `Declined:`).
    pub fn subject_verb(self) -> &'static str {
        match self {
            Rsvp::Accepted => "Accepted",
            Rsvp::Tentative => "Tentative",
            Rsvp::Declined => "Declined",
        }
    }

    /// The REPLY's one-line body prefix (`Accepted:` / `Tentatively
    /// accepted:` / `Declined:`), the subject's wording as a sentence.
    pub fn body_verb(self) -> &'static str {
        match self {
            Rsvp::Accepted => "Accepted",
            Rsvp::Tentative => "Tentatively accepted",
            Rsvp::Declined => "Declined",
        }
    }
}

/// What we extracted from a received invite's sidecar `.ics` in order to build
/// a REPLY. The sidecar is the source of truth for `UID`/`SEQUENCE`
/// (`.agents/plans/calendar-invites.md`, D2) — never the frontmatter cache.
#[derive(Debug, Clone)]
pub struct ReplyContext {
    pub uid: String,
    pub sequence: u32,
    pub summary: Option<String>,
    /// `ORGANIZER` address (bare, no `mailto:`) — the REPLY recipient.
    pub organizer: String,
    /// The `ORGANIZER`'s `CN`, echoed on the REPLY's `ORGANIZER`.
    pub organizer_cn: Option<String>,
    /// Each invited `ATTENDEE`'s address (bare, lowercased) with its `CN`,
    /// for the attendees that carry one.
    pub attendee_cns: Vec<(String, String)>,
    /// The invite's `VTIMEZONE` components that `DTSTART`/`DTEND` name by
    /// `TZID`, as the source text, folded lines and CRLF endings included.
    /// MS-OXCICAL requires a `VTIMEZONE` for every `TZID` a calendar uses,
    /// and Exchange does not process a REPLY whose `TZID` names none.
    pub timezones: Vec<String>,
    /// The invite's `DTSTART` property, cloned verbatim (value + params such as
    /// `TZID`/`VALUE=DATE`) so the REPLY echoes it exactly. RFC 5546 marks
    /// `DTSTART` optional in a REPLY, but Exchange/Outlook reject a REPLY that
    /// omits it ("Invalid ICAL element: DTSTART"), so we always re-emit it when
    /// the source invite carried one.
    pub dtstart: Option<Property>,
    /// The invite's `DTEND` property, cloned verbatim (mutually exclusive with
    /// `DURATION` in a well-formed invite).
    pub dtend: Option<Property>,
    /// The invite's `DURATION` property, cloned verbatim (used by invites that
    /// express the span as `DTSTART` + `DURATION` instead of `DTEND`).
    pub duration: Option<Property>,
    /// The invite's `RECURRENCE-ID`, cloned verbatim: a REQUEST about one
    /// occurrence of a series alone, holding no master, is answered for
    /// that occurrence.
    pub recurrence_id: Option<Property>,
}

/// Read a received invite's sidecar `.ics` bytes and pull out the fields needed
/// to build (and route) a REPLY: `UID`, `SEQUENCE`, `SUMMARY`, `ORGANIZER`.
///
/// This deliberately reads the raw `.ics` rather than the `event:` frontmatter
/// so the reply echoes the exact `UID`/`SEQUENCE` the organizer sent (the
/// frontmatter is a lossy render cache). Errors when the payload is not a
/// received `METHOD:REQUEST` invite, or is missing a `UID`/`ORGANIZER`.
pub fn reply_context_from_ics(bytes: &[u8]) -> Result<ReplyContext> {
    let text = std::str::from_utf8(bytes).context("Sidecar .ics is not valid UTF-8")?;
    let calendar =
        Calendar::from_str(text).map_err(|e| anyhow!("Failed to parse sidecar .ics: {}", e))?;

    let method = calendar
        .property_value("METHOD")
        .map(|m| m.trim().to_uppercase());
    match method.as_deref() {
        Some("REQUEST") => {}
        Some("REPLY") => {
            return Err(anyhow!(
                "This is a REPLY (an incoming RSVP), not an invitation you can respond to"
            ))
        }
        Some(other) => {
            return Err(anyhow!(
                "Cannot RSVP to a METHOD:{} calendar item (only received REQUEST invites)",
                other
            ))
        }
        None => return Err(anyhow!("Sidecar .ics has no METHOD (not an iMIP invite)")),
    }

    // The series' master when the REQUEST holds it, wherever it is
    // listed, which answers the whole series; else its first event, an
    // occurrence it invites to alone, which is answered for that one.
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
        .copied()
        .ok_or_else(|| anyhow!("Sidecar .ics has no VEVENT"))?;

    let uid = event
        .get_uid()
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("Invite has no UID; cannot build a matching REPLY"))?;
    let sequence = event.get_sequence().unwrap_or(0);
    let summary = event.get_summary().map(|s| s.to_string());
    let organizer = event
        .property_value("ORGANIZER")
        .map(crate::calendar::strip_mailto)
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("Invite has no ORGANIZER; cannot address the REPLY"))?;
    let organizer_cn = event
        .properties()
        .get("ORGANIZER")
        .and_then(|p| p.params().get("CN"))
        .map(|cn| cn.value().to_string());
    let attendee_cns = event
        .get_attendees()
        .into_iter()
        .filter_map(|att| {
            let address = crate::calendar::strip_mailto(&att.cal_address).to_lowercase();
            Some((address, att.cn?))
        })
        .collect();

    // Echo the invite's DTSTART/DTEND (or DURATION) into the REPLY. We clone the
    // parsed `Property` verbatim so its value AND parameters (`TZID`,
    // `VALUE=DATE`, ...) survive unchanged — the highest-fidelity form
    // preservation the crate allows without re-serializing datetimes ourselves.
    let dtstart = event.properties().get("DTSTART").cloned();
    let dtend = event.properties().get("DTEND").cloned();
    let duration = event.properties().get("DURATION").cloned();
    let recurrence_id = event.properties().get("RECURRENCE-ID").cloned();

    let timezones = timezones_named(text, &[&dtstart, &dtend, &recurrence_id]);

    Ok(ReplyContext {
        uid,
        sequence,
        summary,
        organizer,
        organizer_cn,
        attendee_cns,
        timezones,
        dtstart,
        dtend,
        duration,
        recurrence_id,
    })
}

/// The `VTIMEZONE` components of a calendar's `text` that `properties` name
/// by `TZID`, verbatim; none when they name no `TZID`.
fn timezones_named(text: &str, properties: &[&Option<Property>]) -> Vec<String> {
    let tzids: Vec<&str> = properties
        .iter()
        .filter_map(|p| p.as_ref())
        .filter_map(|p| p.params().get("TZID"))
        .map(|tzid| tzid.value())
        .collect();
    if tzids.is_empty() {
        return Vec::new();
    }
    vtimezone_blocks(text)
        .into_iter()
        .filter(|block| vtimezone_tzid(block).is_none_or(|tzid| tzids.contains(&tzid.as_str())))
        .collect()
}

/// A rendered iTIP calendar with `timezones` (source text) put in ahead of
/// its `VEVENT`, where RFC 5545 has them.
fn with_timezones(rendered: String, timezones: &[String]) -> Result<String> {
    if timezones.is_empty() {
        return Ok(rendered);
    }
    let at = rendered
        .find("BEGIN:VEVENT\r\n")
        .ok_or_else(|| anyhow!("the rendered calendar has no VEVENT"))?;
    let mut ics = String::with_capacity(rendered.len() + timezones.concat().len());
    ics.push_str(&rendered[..at]);
    ics.extend(timezones.iter().map(String::as_str));
    ics.push_str(&rendered[at..]);
    Ok(ics)
}

/// Every `VTIMEZONE` component of a calendar's text, verbatim, each line
/// ending in CRLF.
///
/// Read off the text rather than the parsed calendar because the `icalendar`
/// crate cannot render a parsed `VTIMEZONE` back faithfully: it sorts the
/// properties and adds a `DTSTAMP` and a `UID` to it and to each `STANDARD`
/// and `DAYLIGHT` child.
fn vtimezone_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if current.is_none() && line.eq_ignore_ascii_case("BEGIN:VTIMEZONE") {
            current = Some(String::new());
        }
        if let Some(block) = current.as_mut() {
            block.push_str(line);
            block.push_str("\r\n");
            if line.eq_ignore_ascii_case("END:VTIMEZONE") {
                blocks.extend(current.take());
            }
        }
    }
    blocks
}

/// The `TZID` a `VTIMEZONE` block declares, or `None` when it names none
/// readably (such a block is kept rather than guessed about).
///
/// The property value is a TEXT value, so Exchange writes the comma of
/// `(UTC+01:00) Amsterdam, Berlin` as `\,` there, while the `TZID` parameter
/// of `DTSTART` quotes it instead: the escapes are undone before the two are
/// compared.
fn vtimezone_tzid(block: &str) -> Option<String> {
    let unfolded = block.replace("\r\n ", "").replace("\r\n\t", "");
    unfolded
        .split("\r\n")
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            let name = name.split(';').next().unwrap_or(name);
            name.eq_ignore_ascii_case("TZID").then_some(value)
        })
        .map(|tzid| unescape_text(tzid.trim().trim_matches('"')))
        .filter(|tzid| !tzid.is_empty())
}

/// A TEXT value with its `\,`, `\;` and `\\` escapes undone (RFC 5545
/// section 3.3.11); any other backslash stays as written.
fn unescape_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some(escaped @ (',' | ';' | '\\')) => out.push(escaped),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// A `CN` parameter value: double quotes and control characters dropped (a
/// quoted parameter cannot hold them), the whole quoted when it holds a
/// comma, a colon or a semicolon (RFC 5545 section 3.1), `None` when blank.
fn cn_param(name: &str) -> Option<String> {
    let clean: String = name
        .chars()
        .filter(|c| *c != '"' && !c.is_control())
        .collect();
    let clean = clean.trim();
    if clean.is_empty() {
        None
    } else if clean.contains([',', ':', ';']) {
        Some(format!("\"{clean}\""))
    } else {
        Some(clean.to_string())
    }
}

/// Build a `METHOD:REPLY` `VCALENDAR` for an RSVP.
///
/// Copies `UID` + `SEQUENCE` verbatim from the source invite (`ctx`), echoes
/// the invite's `DTSTART` (+`DTEND`|`DURATION`) verbatim with the
/// `VTIMEZONE`s their `TZID`s name, sets a single `ATTENDEE` = the responding
/// account's address with the chosen `PARTSTAT`, and a fresh `DTSTAMP`.
/// The `ATTENDEE`'s `CN` is the one the invite gave that address, unless that
/// is just the address and `attendee_name` (the account's display name) is
/// known; the `ORGANIZER` keeps the invite's `CN`. RFC 5546 marks `DTSTART` optional in a REPLY, but
/// Exchange/Outlook reject a REPLY without it ("Invalid ICAL element:
/// DTSTART"); echoing the invite's value mirrors what Outlook itself sends.
/// The invite's `RECURRENCE-ID` is echoed too, so a REQUEST about one
/// occurrence alone is answered for it; a REQUEST that holds the series'
/// master, wherever it lists it, is answered for the whole series (D6). No `RSVP` parameter on a REPLY attendee (that lives on the REQUEST).
/// Renders to `.ics` bytes routed to the `ORGANIZER`.
pub fn build_reply_ics(
    ctx: &ReplyContext,
    attendee: &str,
    attendee_name: Option<&str>,
    rsvp: Rsvp,
) -> Result<String> {
    let attendee = attendee.trim();
    if attendee.is_empty() {
        return Err(anyhow!("REPLY attendee address is empty"));
    }

    let mut event = Event::new();
    event
        .uid(&ctx.uid)
        .sequence(ctx.sequence)
        .timestamp(Utc::now()); // DTSTAMP
    if let Some(summary) = ctx.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        event.summary(summary);
    }

    // ORGANIZER echoed back so the reply matches the request thread.
    let mut organizer = Property::new("ORGANIZER", format!("mailto:{}", ctx.organizer));
    if let Some(cn) = ctx.organizer_cn.as_deref().and_then(cn_param) {
        organizer.add_parameter("CN", &cn);
    }
    event.append_property(organizer);

    // DTSTART (+DTEND | DURATION) echoed verbatim from the invite. RFC 5546
    // permits omitting DTSTART in a REPLY, but Exchange/Outlook reject such a
    // REPLY ("Invalid ICAL element: DTSTART"); Outlook itself echoes the
    // invite's values back, so we mirror that. When the invite genuinely had no
    // DTSTART we build the REPLY without it (defensive) and warn.
    match ctx.dtstart.clone() {
        Some(dtstart) => {
            event.append_property(dtstart);
            if let Some(dtend) = ctx.dtend.clone() {
                event.append_property(dtend);
            } else if let Some(duration) = ctx.duration.clone() {
                event.append_property(duration);
            }
        }
        None => {
            log::warn!(
                "Building REPLY for UID {} without DTSTART (source invite had none); \
                 Exchange/Outlook may reject it",
                ctx.uid
            );
        }
    }

    if let Some(recurrence_id) = ctx.recurrence_id.clone() {
        event.append_property(recurrence_id);
    }

    // The single ATTENDEE line is the RSVP payload: our address + PARTSTAT.
    let mut prop = Property::new("ATTENDEE", format!("mailto:{attendee}"));
    prop.add_parameter("PARTSTAT", rsvp.partstat());
    let invited_cn = ctx
        .attendee_cns
        .iter()
        .find(|(address, _)| address.eq_ignore_ascii_case(attendee))
        .map(|(_, cn)| cn.as_str());
    let cn = match (invited_cn, attendee_name) {
        (Some(cn), Some(name)) if cn.trim().eq_ignore_ascii_case(attendee) => Some(name),
        (Some(cn), _) => Some(cn),
        (None, name) => name,
    };
    if let Some(cn) = cn.and_then(cn_param) {
        prop.add_parameter("CN", &cn);
    }
    event.append_property(prop);

    let mut calendar = itip_calendar("REPLY");
    calendar.push(event.done());
    // The VTIMEZONEs go in as the invite's own text, ahead of the VEVENT.
    with_timezones(calendar.to_string(), &ctx.timezones)
}

/// A bare calendar date, `YYYY-MM-DD`, the form that makes an event all-day.
///
/// `None` for anything else, a datetime included, so the caller falls through
/// to [`parse_datetime`].
pub fn parse_date(input: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(input.trim(), "%Y-%m-%d").ok()
}

/// One `--start`/`--end` value: a bare date, or an instant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum When {
    Date(NaiveDate),
    Instant(DateTime<Utc>),
}

/// How a `--start` or `--end` that is a time becomes an instant.
type InstantReader<'a> = &'a dyn Fn(&str) -> Result<DateTime<Utc>>;

fn parse_when(input: &str, instant: InstantReader<'_>) -> Result<When> {
    match parse_date(input) {
        Some(date) => Ok(When::Date(date)),
        None => instant(input).map(When::Instant),
    }
}

const MIXED_FORMS: &str = "--start and --end must be the same kind: two bare dates \
                           (2026-12-24) for an all-day event, or two times for a timed one";

/// Resolve `--start` + (`--end` | `--duration`) into an [`EventSpan`].
///
/// A bare-date `--start` (`2026-12-24`) makes an all-day event: `--end` is then
/// a bare date naming the last day, inclusive, `--duration` is a whole number
/// of days (`P3D`, `3d`), and neither means the one day. Any other `--start`
/// is a time and needs `--end` (a time) or `--duration`, as it always has.
pub fn resolve_span(start: &str, end: Option<&str>, duration: Option<&str>) -> Result<EventSpan> {
    span_with(start, end, duration, &parse_datetime)
}

/// [`resolve_span`] with a wall-clock time read in `zone` rather than in the
/// process's local zone ([`parse_datetime_in`]).
pub fn resolve_span_in(
    start: &str,
    end: Option<&str>,
    duration: Option<&str>,
    zone: chrono_tz::Tz,
) -> Result<EventSpan> {
    span_with(start, end, duration, &|input| {
        parse_datetime_in(input, zone)
    })
}

fn span_with(
    start: &str,
    end: Option<&str>,
    duration: Option<&str>,
    instant: InstantReader<'_>,
) -> Result<EventSpan> {
    let start_when = parse_when(start, instant).context("Invalid --start")?;
    if end.is_some() && duration.is_some() {
        return Err(anyhow!(
            "Provide exactly one of --end or --duration, not both"
        ));
    }
    match start_when {
        When::Instant(start_dt) => {
            let end_dt = match (end, duration) {
                (Some(e), _) => match parse_when(e, instant).context("Invalid --end")? {
                    When::Instant(dt) => dt,
                    When::Date(_) => return Err(anyhow!("{MIXED_FORMS}")),
                },
                (None, Some(d)) => start_dt + parse_duration(d).context("Invalid --duration")?,
                (None, None) => return Err(anyhow!("An invite needs --end or --duration")),
            };
            if end_dt <= start_dt {
                return Err(anyhow!("--end must be after --start"));
            }
            Ok(EventSpan::Timed {
                start: start_dt,
                end: end_dt,
            })
        }
        When::Date(first) => {
            let last = match (end, duration) {
                (Some(e), _) => match parse_when(e, instant).context("Invalid --end")? {
                    When::Date(date) => date,
                    When::Instant(_) => return Err(anyhow!("{MIXED_FORMS}")),
                },
                (None, Some(d)) => {
                    let span = parse_duration(d).context("Invalid --duration")?;
                    let secs = span.num_seconds();
                    if secs % 86_400 != 0 {
                        return Err(anyhow!(
                            "An all-day invite's --duration must be whole days (P3D or 3d), \
                             not '{d}'"
                        ));
                    }
                    first
                        .checked_add_days(chrono::Days::new((secs / 86_400 - 1) as u64))
                        .ok_or_else(|| anyhow!("--duration '{d}' runs past the last date"))?
                }
                (None, None) => first,
            };
            if last < first {
                return Err(anyhow!(
                    "--end must not be before --start (an all-day --end is the last day, \
                     inclusive)"
                ));
            }
            let span = EventSpan::AllDay { first, last };
            span.validate()?;
            Ok(span)
        }
    }
}

// ---------------------------------------------------------------------------
// The invitation-by-mail request (`send.invite`), shared by the client and the daemon (P4-U12)
// ---------------------------------------------------------------------------

/// `ANO-4`: Graph accounts cannot send iMIP invitations yet (Graph send is
/// #0036, blocked on tenant admin approval #0035).
///
#[cfg(test)]
mod tests {
    use super::*;

    fn spec() -> InviteSpec {
        InviteSpec {
            uid: "fixed-uid@mailypoppins".to_string(),
            sequence: 0,
            organizer: "me@example.com".to_string(),
            attendees: vec!["a@example.com".to_string(), "b@example.com".to_string()],
            summary: "LOC Day planning".to_string(),
            span: EventSpan::Timed {
                start: Utc.with_ymd_and_hms(2026, 7, 20, 12, 0, 0).unwrap(),
                end: Utc.with_ymd_and_hms(2026, 7, 20, 13, 0, 0).unwrap(),
            },
            location: Some("Room 4.12".to_string()),
            description: None,
        }
    }

    #[test]
    fn generate_uid_uses_sender_domain_and_is_unique() {
        let uid = generate_uid("me@example.com");
        assert!(uid.ends_with("@example.com"), "uid={}", uid);
        // 20 bytes -> 40 hex chars before the @domain.
        let (hex, domain) = uid.split_once('@').unwrap();
        assert_eq!(hex.len(), 40, "uid={}", uid);
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(domain, "example.com");

        // Two calls must not collide.
        assert_ne!(
            generate_uid("me@example.com"),
            generate_uid("me@example.com")
        );

        // No `@domain` in the organizer -> fixed fallback suffix.
        let fallback = generate_uid("nobody");
        assert!(fallback.ends_with("@mailypoppins"), "uid={}", fallback);
    }

    #[test]
    fn parse_datetime_rfc3339_offset() {
        let dt = parse_datetime("2026-07-20T14:00:00+02:00").unwrap();
        assert_eq!(dt, Utc.with_ymd_and_hms(2026, 7, 20, 12, 0, 0).unwrap());
    }

    #[test]
    fn parse_datetime_utc_z() {
        let dt = parse_datetime("2026-07-20T12:00:00Z").unwrap();
        assert_eq!(dt, Utc.with_ymd_and_hms(2026, 7, 20, 12, 0, 0).unwrap());
    }

    #[test]
    fn parse_datetime_local_variants_parse() {
        // Exact instant depends on the machine zone; assert only that they parse.
        assert!(parse_datetime("2026-07-20T14:00:00").is_ok());
        assert!(parse_datetime("2026-07-20T14:00").is_ok());
        assert!(parse_datetime("2026-07-20 14:00").is_ok());
        assert!(parse_datetime("not a date").is_err());
    }

    #[test]
    fn parse_duration_iso_and_short() {
        assert_eq!(parse_duration("PT1H").unwrap(), Duration::hours(1));
        assert_eq!(parse_duration("PT30M").unwrap(), Duration::minutes(30));
        assert_eq!(parse_duration("PT1H30M").unwrap(), Duration::minutes(90));
        assert_eq!(parse_duration("P1DT2H").unwrap(), Duration::hours(26));
        assert_eq!(parse_duration("1h").unwrap(), Duration::hours(1));
        assert_eq!(parse_duration("90m").unwrap(), Duration::minutes(90));
        assert_eq!(parse_duration("1h30m").unwrap(), Duration::minutes(90));
        assert_eq!(parse_duration("2d").unwrap(), Duration::days(2));
        assert!(parse_duration("PT0S").is_err()); // non-positive
        assert!(parse_duration("garbage").is_err());
        assert!(parse_duration("10").is_err()); // no unit
    }

    fn timed(span: EventSpan) -> (DateTime<Utc>, DateTime<Utc>) {
        match span {
            EventSpan::Timed { start, end } => (start, end),
            other => panic!("expected a timed span, got {other:?}"),
        }
    }

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn resolve_span_end_and_duration() {
        let (s, e) = timed(
            resolve_span("2026-07-20T12:00:00Z", Some("2026-07-20T13:00:00Z"), None).unwrap(),
        );
        assert_eq!(e - s, Duration::hours(1));
        let (s, e) = timed(resolve_span("2026-07-20T12:00:00Z", None, Some("PT90M")).unwrap());
        assert_eq!(e - s, Duration::minutes(90));
    }

    #[test]
    fn resolve_span_rejects_bad_combos() {
        assert!(resolve_span("2026-07-20T12:00:00Z", None, None).is_err());
        assert!(resolve_span(
            "2026-07-20T12:00:00Z",
            Some("2026-07-20T13:00:00Z"),
            Some("PT1H")
        )
        .is_err());
        // end before start
        assert!(resolve_span("2026-07-20T12:00:00Z", Some("2026-07-20T11:00:00Z"), None).is_err());
    }

    #[test]
    fn a_bare_date_start_alone_is_one_all_day_event() {
        assert_eq!(
            resolve_span("2026-12-24", None, None).unwrap(),
            EventSpan::AllDay {
                first: day(2026, 12, 24),
                last: day(2026, 12, 24),
            }
        );
    }

    #[test]
    fn an_all_day_end_is_the_last_day_inclusive() {
        assert_eq!(
            resolve_span("2026-12-24", Some("2027-01-08"), None).unwrap(),
            EventSpan::AllDay {
                first: day(2026, 12, 24),
                last: day(2027, 1, 8),
            }
        );
        // The same day twice is the one day.
        assert_eq!(
            resolve_span("2026-12-24", Some("2026-12-24"), None).unwrap(),
            EventSpan::AllDay {
                first: day(2026, 12, 24),
                last: day(2026, 12, 24),
            }
        );
    }

    #[test]
    fn an_all_day_duration_counts_whole_days() {
        for d in ["P3D", "3d"] {
            assert_eq!(
                resolve_span("2026-12-24", None, Some(d)).unwrap(),
                EventSpan::AllDay {
                    first: day(2026, 12, 24),
                    last: day(2026, 12, 26),
                },
                "{d}"
            );
        }
        assert_eq!(
            resolve_span("2026-12-24", None, Some("P1D")).unwrap(),
            EventSpan::AllDay {
                first: day(2026, 12, 24),
                last: day(2026, 12, 24),
            }
        );
    }

    #[test]
    fn all_day_refusals() {
        let err = |s: &str, e: Option<&str>, d: Option<&str>| {
            format!("{:#}", resolve_span(s, e, d).unwrap_err())
        };
        // A sub-day duration on an all-day start.
        assert!(err("2026-12-24", None, Some("PT5H")).contains("whole days"));
        assert!(err("2026-12-24", None, Some("1d2h")).contains("whole days"));
        // Mixed forms, both ways round.
        assert!(err("2026-12-24", Some("2026-12-25T10:00"), None).contains("same kind"));
        assert!(err("2026-12-24T10:00", Some("2026-12-25"), None).contains("same kind"));
        // Last day before the first.
        assert!(err("2026-12-24", Some("2026-12-23"), None).contains("before --start"));
        // Both ends at once, with the timed path's words.
        assert_eq!(
            err("2026-12-24", Some("2026-12-25"), Some("1d")),
            "Provide exactly one of --end or --duration, not both"
        );
        // A malformed date is not silently a datetime.
        assert!(err("2026-13-01", None, None).starts_with("Invalid --start"));
    }

    #[test]
    fn the_preview_prints_dates_for_an_all_day_span() {
        let one = EventSpan::AllDay {
            first: day(2026, 12, 24),
            last: day(2026, 12, 24),
        };
        assert_eq!(one.describe(), "2026-12-24 (all day)");
        let range = EventSpan::AllDay {
            first: day(2026, 12, 24),
            last: day(2027, 1, 8),
        };
        assert_eq!(
            range.describe(),
            "2026-12-24  \u{2192}  2027-01-08 (all day, 16 days)"
        );
        // The timed line is the one the preview has always printed.
        assert_eq!(
            spec().span.describe(),
            "2026-07-20T12:00:00+00:00  \u{2192}  2026-07-20T13:00:00+00:00"
        );
    }

    fn all_day_spec(first: NaiveDate, last: NaiveDate) -> InviteSpec {
        InviteSpec {
            span: EventSpan::AllDay { first, last },
            ..spec()
        }
    }

    #[test]
    fn an_all_day_invite_emits_value_date_with_an_exclusive_end() {
        let ics =
            unfold(&build_invite_ics(&all_day_spec(day(2026, 12, 24), day(2027, 1, 8))).unwrap());
        assert!(
            ics.contains("DTSTART;VALUE=DATE:20261224\r\n"),
            "ics=\n{ics}"
        );
        assert!(ics.contains("DTEND;VALUE=DATE:20270109\r\n"), "ics=\n{ics}");
        assert!(!ics.contains("T000000"), "no instant anywhere:\n{ics}");

        let single =
            unfold(&build_invite_ics(&all_day_spec(day(2026, 12, 24), day(2026, 12, 24))).unwrap());
        assert!(
            single.contains("DTSTART;VALUE=DATE:20261224\r\n"),
            "ics=\n{single}"
        );
        assert!(
            single.contains("DTEND;VALUE=DATE:20261225\r\n"),
            "ics=\n{single}"
        );
    }

    #[test]
    fn an_all_day_invite_roundtrips_through_the_receive_parser() {
        let ics = build_invite_ics(&all_day_spec(day(2026, 12, 24), day(2027, 1, 8))).unwrap();
        let parsed = crate::calendar::parse_ics(ics.as_bytes()).expect("parses");
        // The receive side's all-day form: a midnight wall-clock, no offset.
        assert_eq!(parsed.start.as_deref(), Some("2026-12-24T00:00:00"));
        assert_eq!(parsed.end.as_deref(), Some("2027-01-09T00:00:00"));
        // And the RSVP path echoes it verbatim.
        let ctx = reply_context_from_ics(ics.as_bytes()).unwrap();
        let reply = unfold(&build_reply_ics(&ctx, "a@example.com", None, Rsvp::Accepted).unwrap());
        assert!(
            reply.contains("DTSTART;VALUE=DATE:20261224"),
            "reply=\n{reply}"
        );
        assert!(
            reply.contains("DTEND;VALUE=DATE:20270109"),
            "reply=\n{reply}"
        );
    }

    #[test]
    fn an_update_carries_its_uid_and_sequence() {
        let update = InviteSpec {
            uid: "earlier-uid@example.com".to_string(),
            sequence: 3,
            ..spec()
        };
        let ics = unfold(&build_invite_ics(&update).unwrap());
        assert!(
            ics.contains("UID:earlier-uid@example.com\r\n"),
            "ics=\n{ics}"
        );
        assert!(ics.contains("SEQUENCE:3\r\n"), "ics=\n{ics}");
        assert!(!ics.contains("SEQUENCE:0"), "ics=\n{ics}");
        let parsed = crate::calendar::parse_ics(ics.as_bytes()).unwrap();
        assert_eq!(parsed.uid.as_deref(), Some("earlier-uid@example.com"));
        assert_eq!(parsed.sequence, 3);
    }

    /// Undo RFC 5545 line folding (`CRLF` + a leading space/tab) so property
    /// values that the `icalendar` serializer splits across 75-octet lines can
    /// be asserted as contiguous substrings.
    fn unfold(ics: &str) -> String {
        ics.replace("\r\n ", "").replace("\r\n\t", "")
    }

    #[test]
    fn build_invite_ics_has_required_properties() {
        let ics = unfold(&build_invite_ics(&spec()).unwrap());
        assert!(ics.contains("BEGIN:VCALENDAR"));
        assert!(ics.contains("METHOD:REQUEST"));
        assert!(ics.contains("BEGIN:VEVENT"));
        assert!(ics.contains("UID:fixed-uid@mailypoppins"));
        assert!(ics.contains("SEQUENCE:0"));
        assert!(ics.contains("DTSTAMP:"));
        assert!(ics.contains("SUMMARY:LOC Day planning"));
        assert!(ics.contains("DTSTART:20260720T120000Z"));
        assert!(ics.contains("DTEND:20260720T130000Z"));
        assert!(ics.contains("LOCATION:Room 4.12"));
        assert!(ics.contains("ORGANIZER:mailto:me@example.com"));
        assert!(ics.contains("mailto:a@example.com"));
        assert!(ics.contains("mailto:b@example.com"));
        assert!(ics.contains("RSVP=TRUE"));
        assert!(ics.contains("PARTSTAT=NEEDS-ACTION"));
        // Exactly one PRODID (a duplicate would be invalid RFC 5545).
        assert_eq!(ics.matches("PRODID:").count(), 1, "ics=\n{}", ics);
    }

    #[test]
    fn build_invite_ics_validates() {
        let mut s = spec();
        s.attendees.clear();
        assert!(build_invite_ics(&s).is_err(), "no attendees");

        let mut s = spec();
        if let EventSpan::Timed { start, end } = &mut s.span {
            *end = *start;
        }
        assert!(build_invite_ics(&s).is_err(), "end == start");

        let s = all_day_spec(day(2026, 12, 24), day(2026, 12, 23));
        assert!(build_invite_ics(&s).is_err(), "last day before first");

        let mut s = spec();
        s.uid = " ".to_string();
        assert!(build_invite_ics(&s).is_err(), "empty uid");

        let mut s = spec();
        s.summary = "   ".to_string();
        assert!(build_invite_ics(&s).is_err(), "empty summary");
    }

    #[test]
    fn build_invite_ics_escapes_text_per_rfc5545() {
        // Assert the icalendar crate performs RFC 5545 TEXT escaping so we do
        // not have to (comma, semicolon, newline in SUMMARY/LOCATION).
        let mut s = spec();
        s.summary = "Plan A, B; C\nnext line".to_string();
        s.location = Some("Room, 4;12".to_string());
        let ics = unfold(&build_invite_ics(&s).unwrap());
        assert!(
            ics.contains(r"SUMMARY:Plan A\, B\; C\nnext line"),
            "escaped SUMMARY missing in:\n{}",
            ics
        );
        assert!(
            ics.contains(r"LOCATION:Room\, 4\;12"),
            "escaped LOCATION missing in:\n{}",
            ics
        );
        // Raw (unescaped) forms must NOT appear.
        assert!(!ics.contains("SUMMARY:Plan A, B; C"));
    }

    // A received Outlook-style REQUEST used as the RSVP source of truth.
    const RECEIVED_REQUEST: &str = "\
BEGIN:VCALENDAR\r
PRODID:-//Microsoft Corporation//Outlook 16.0 MIMEDIR//EN\r
VERSION:2.0\r
METHOD:REQUEST\r
BEGIN:VEVENT\r
UID:040000008200E00074C5B7101A82E00800000000@outlook.com\r
SEQUENCE:3\r
SUMMARY:LOC Day planning\r
DTSTART:20260720T120000Z\r
DTEND:20260720T130000Z\r
ORGANIZER;CN=Chair:mailto:chair@tum.de\r
ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:me@example.com\r
END:VEVENT\r
END:VCALENDAR\r
";

    // A TZID-based invite (Outlook wall-clock + named zone).
    const RECEIVED_REQUEST_TZID: &str = "\
BEGIN:VCALENDAR\r
PRODID:-//Microsoft Corporation//Outlook 16.0 MIMEDIR//EN\r
VERSION:2.0\r
METHOD:REQUEST\r
BEGIN:VEVENT\r
UID:tzid-uid@outlook.com\r
SEQUENCE:1\r
SUMMARY:Zoned meeting\r
DTSTART;TZID=Europe/Berlin:20260720T140000\r
DTEND;TZID=Europe/Berlin:20260720T150000\r
ORGANIZER;CN=Chair:mailto:chair@tum.de\r
ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:me@example.com\r
END:VEVENT\r
END:VCALENDAR\r
";

    // A date-only (all-day) invite: DTSTART/DTEND carry VALUE=DATE.
    const RECEIVED_REQUEST_DATE_ONLY: &str = "\
BEGIN:VCALENDAR\r
VERSION:2.0\r
METHOD:REQUEST\r
BEGIN:VEVENT\r
UID:allday-uid@example.com\r
SEQUENCE:0\r
SUMMARY:All day\r
DTSTART;VALUE=DATE:20260720\r
DTEND;VALUE=DATE:20260721\r
ORGANIZER:mailto:chair@tum.de\r
ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:me@example.com\r
END:VEVENT\r
END:VCALENDAR\r
";

    #[test]
    fn reply_context_extracts_uid_sequence_organizer_from_sidecar() {
        let ctx = reply_context_from_ics(RECEIVED_REQUEST.as_bytes()).unwrap();
        assert_eq!(
            ctx.uid,
            "040000008200E00074C5B7101A82E00800000000@outlook.com"
        );
        assert_eq!(ctx.sequence, 3);
        assert_eq!(ctx.summary.as_deref(), Some("LOC Day planning"));
        assert_eq!(ctx.organizer, "chair@tum.de");
        // DTSTART/DTEND carried through verbatim (UTC `Z` form).
        assert_eq!(
            ctx.dtstart.as_ref().map(|p| p.value()),
            Some("20260720T120000Z")
        );
        assert_eq!(
            ctx.dtend.as_ref().map(|p| p.value()),
            Some("20260720T130000Z")
        );
        assert!(ctx.duration.is_none());
    }

    #[test]
    fn reply_context_rejects_non_request_methods() {
        let reply = RECEIVED_REQUEST.replace("METHOD:REQUEST", "METHOD:REPLY");
        assert!(reply_context_from_ics(reply.as_bytes()).is_err());
        let cancel = RECEIVED_REQUEST.replace("METHOD:REQUEST", "METHOD:CANCEL");
        assert!(reply_context_from_ics(cancel.as_bytes()).is_err());
        assert!(reply_context_from_ics(b"not a calendar").is_err());
    }

    #[test]
    fn build_reply_ics_copies_uid_sequence_and_sets_partstat() {
        let ctx = reply_context_from_ics(RECEIVED_REQUEST.as_bytes()).unwrap();
        for (rsvp, partstat) in [
            (Rsvp::Accepted, "ACCEPTED"),
            (Rsvp::Tentative, "TENTATIVE"),
            (Rsvp::Declined, "DECLINED"),
        ] {
            let ics = unfold(&build_reply_ics(&ctx, "me@example.com", None, rsvp).unwrap());
            // METHOD:REPLY at VCALENDAR level.
            assert!(ics.contains("METHOD:REPLY"), "ics=\n{}", ics);
            // UID + SEQUENCE copied verbatim from the sidecar (not regenerated).
            assert!(ics.contains("UID:040000008200E00074C5B7101A82E00800000000@outlook.com"));
            assert!(ics.contains("SEQUENCE:3"));
            // Fresh DTSTAMP present.
            assert!(ics.contains("DTSTAMP:"));
            // Exactly one ATTENDEE = our address, with the chosen PARTSTAT.
            assert_eq!(ics.matches("ATTENDEE").count(), 1, "ics=\n{}", ics);
            assert!(ics.contains("mailto:me@example.com"));
            assert!(
                ics.contains(&format!("PARTSTAT={}", partstat)),
                "missing PARTSTAT={} in\n{}",
                partstat,
                ics
            );
            // ORGANIZER echoed, with its CN, so the organizer's client threads
            // it correctly.
            assert!(
                ics.contains("ORGANIZER;CN=Chair:mailto:chair@tum.de"),
                "ics=\n{}",
                ics
            );
            // Our PRODID, once, and no CALSCALE (the RFC 5545 default).
            assert_eq!(ics.matches("PRODID:").count(), 1, "ics=\n{}", ics);
            assert!(ics.contains(&format!("PRODID:{PRODID}")), "ics=\n{}", ics);
            assert!(!ics.contains("CALSCALE"), "ics=\n{}", ics);
            // UTC times name no zone, so the REPLY declares none.
            assert!(!ics.contains("VTIMEZONE"), "ics=\n{}", ics);
            // Whole-series only: no per-occurrence RECURRENCE-ID (D6).
            assert!(!ics.contains("RECURRENCE-ID"), "ics=\n{}", ics);
            // A REPLY attendee carries no RSVP parameter (that lives on REQUEST).
            assert!(!ics.contains("RSVP=TRUE"), "ics=\n{}", ics);
            // DTSTART/DTEND echoed verbatim so Exchange/Outlook accept the REPLY
            // ("Invalid ICAL element: DTSTART" otherwise). UTC `Z` form here.
            assert!(ics.contains("DTSTART:20260720T120000Z"), "ics=\n{}", ics);
            assert!(ics.contains("DTEND:20260720T130000Z"), "ics=\n{}", ics);
        }
    }

    #[test]
    fn build_reply_ics_echoes_tzid_dtstart_dtend_verbatim() {
        let ctx = reply_context_from_ics(RECEIVED_REQUEST_TZID.as_bytes()).unwrap();
        let ics = unfold(&build_reply_ics(&ctx, "me@example.com", None, Rsvp::Accepted).unwrap());
        // TZID param and wall-clock value preserved exactly (no UTC rewrite).
        assert!(
            ics.contains("DTSTART;TZID=Europe/Berlin:20260720T140000"),
            "ics=\n{}",
            ics
        );
        assert!(
            ics.contains("DTEND;TZID=Europe/Berlin:20260720T150000"),
            "ics=\n{}",
            ics
        );
    }

    /// A REQUEST about one occurrence of a series is answered for that
    /// occurrence: the REPLY echoes its `RECURRENCE-ID` verbatim, else the
    /// organizer would read it as the answer to the whole series (RFC 5546
    /// 3.2.3, PERSO-348).
    #[test]
    fn build_reply_ics_answers_the_occurrence_a_request_names() {
        let occurrence = RECEIVED_REQUEST_TZID.replace(
            "DTSTART;TZID=Europe/Berlin:20260720T140000\r\n",
            "RECURRENCE-ID;TZID=Europe/Berlin:20260720T140000\r\n\
             DTSTART;TZID=Europe/Berlin:20260720T160000\r\n",
        );
        let ctx = reply_context_from_ics(occurrence.as_bytes()).unwrap();
        let ics = unfold(&build_reply_ics(&ctx, "me@example.com", None, Rsvp::Declined).unwrap());
        assert!(
            ics.contains("RECURRENCE-ID;TZID=Europe/Berlin:20260720T140000\r\n"),
            "ics=\n{ics}"
        );
        assert!(
            ics.contains("DTSTART;TZID=Europe/Berlin:20260720T160000\r\n"),
            "ics=\n{ics}"
        );
    }

    /// A REQUEST that holds the series' master answers the series, even
    /// when it lists an override before the master: the REPLY echoes no
    /// `RECURRENCE-ID` and carries the master's `DTSTART` (PERSO-348,
    /// review).
    #[test]
    fn build_reply_ics_answers_the_series_a_request_holds_the_master_of() {
        let override_first = RECEIVED_REQUEST_TZID.replace(
            "BEGIN:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:tzid-uid@outlook.com\r\nSEQUENCE:1\r\n\
             RECURRENCE-ID;TZID=Europe/Berlin:20260727T140000\r\n\
             DTSTART;TZID=Europe/Berlin:20260727T160000\r\n\
             DTEND;TZID=Europe/Berlin:20260727T170000\r\n\
             ORGANIZER;CN=Chair:mailto:chair@tum.de\r\n\
             ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:me@example.com\r\n\
             END:VEVENT\r\nBEGIN:VEVENT\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\n",
        );
        let ctx = reply_context_from_ics(override_first.as_bytes()).unwrap();
        let ics = unfold(&build_reply_ics(&ctx, "me@example.com", None, Rsvp::Accepted).unwrap());
        assert!(!ics.contains("RECURRENCE-ID"), "ics=\n{ics}");
        assert!(
            ics.contains("DTSTART;TZID=Europe/Berlin:20260720T140000\r\n"),
            "ics=\n{ics}"
        );
    }

    // An Exchange REQUEST: Windows zone names, each declared by a VTIMEZONE,
    // plus one the event does not use; CNs on the ORGANIZER and ATTENDEEs.
    const EXCHANGE_TZ: &str = "\
BEGIN:VTIMEZONE\r
TZID:W. Europe Standard Time\r
BEGIN:STANDARD\r
DTSTART:16010101T030000\r
TZOFFSETFROM:+0200\r
TZOFFSETTO:+0100\r
RRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=-1SU;BYMONTH=10\r
END:STANDARD\r
BEGIN:DAYLIGHT\r
DTSTART:16010101T020000\r
TZOFFSETFROM:+0100\r
TZOFFSETTO:+0200\r
RRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=-1SU;BYMONTH=3\r
END:DAYLIGHT\r
END:VTIMEZONE\r
";
    const UNUSED_TZ: &str = "\
BEGIN:VTIMEZONE\r
TZID:GMT Standard Time\r
BEGIN:STANDARD\r
DTSTART:16010101T000000\r
TZOFFSETFROM:+0000\r
TZOFFSETTO:+0000\r
END:STANDARD\r
END:VTIMEZONE\r
";

    fn exchange_request(start: &str, end: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\n\
             METHOD:REQUEST\r\n\
             PRODID:Microsoft Exchange Server 2010\r\n\
             VERSION:2.0\r\n\
             {EXCHANGE_TZ}{UNUSED_TZ}\
             BEGIN:VEVENT\r\n\
             ORGANIZER;CN=\"Hellin, Sylvain\":MAILTO:organizer@tum.de\r\n\
             ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=Other:MAILTO:other@x.com\r\n\
             ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=Sylvain H:MAILTO:Me@Example.com\r\n\
             UID:exchange-uid\r\n\
             SUMMARY;LANGUAGE=en-US:test-invitation\r\n\
             {start}\r\n\
             {end}\r\n\
             SEQUENCE:1\r\n\
             END:VEVENT\r\n\
             END:VCALENDAR\r\n"
        )
    }

    #[test]
    fn a_reply_to_zoned_times_carries_their_vtimezone_verbatim_and_the_cns() {
        let request = exchange_request(
            "DTSTART;TZID=W. Europe Standard Time:20261029T130000",
            "DTEND;TZID=W. Europe Standard Time:20261029T133000",
        );
        let ctx = reply_context_from_ics(request.as_bytes()).unwrap();
        let ics =
            build_reply_ics(&ctx, "me@example.com", Some("Fallback"), Rsvp::Tentative).unwrap();

        // The zone the times use, as the invite's own text, ahead of the
        // VEVENT; the zone they do not use stays out.
        let at = ics
            .find(EXCHANGE_TZ)
            .unwrap_or_else(|| panic!("no VTIMEZONE in\n{ics}"));
        assert!(at < ics.find("BEGIN:VEVENT").unwrap(), "ics=\n{ics}");
        assert_eq!(ics.matches("BEGIN:VTIMEZONE").count(), 1, "ics=\n{ics}");
        assert!(!ics.contains("GMT Standard Time"), "ics=\n{ics}");

        let unfolded = unfold(&ics);
        assert!(
            unfolded.contains("DTSTART;TZID=W. Europe Standard Time:20261029T130000"),
            "ics=\n{unfolded}"
        );
        // The invited CN wins over the account's display name; a CN holding
        // a comma is quoted.
        assert!(
            unfolded.contains("ATTENDEE;CN=Sylvain H;PARTSTAT=TENTATIVE:mailto:me@example.com"),
            "ics=\n{unfolded}"
        );
        assert!(
            unfolded.contains("ORGANIZER;CN=\"Hellin, Sylvain\":mailto:organizer@tum.de"),
            "ics=\n{unfolded}"
        );

        // Still one calendar the receive side reads.
        let parsed = crate::calendar::parse_ics(ics.as_bytes()).expect("parses");
        assert_eq!(parsed.method.as_deref(), Some("REPLY"));
        assert_eq!(parsed.attendees.len(), 1);
        assert_eq!(parsed.attendees[0].status, "tentative");
    }

    /// Exchange names a zone it has no Windows id for by its display name,
    /// escaped in the `VTIMEZONE` and quoted on `DTSTART`.
    #[test]
    fn a_vtimezone_whose_tzid_is_escaped_matches_the_quoted_parameter() {
        let zone = EXCHANGE_TZ.replace(
            "TZID:W. Europe Standard Time",
            "TZID:(UTC+01:00) Amsterdam\\, Berlin",
        );
        let request = exchange_request(
            "DTSTART;TZID=\"(UTC+01:00) Amsterdam, Berlin\":20261029T130000",
            "DTEND;TZID=\"(UTC+01:00) Amsterdam, Berlin\":20261029T133000",
        )
        .replace(EXCHANGE_TZ, &zone);
        let ctx = reply_context_from_ics(request.as_bytes()).unwrap();
        assert_eq!(ctx.timezones, std::slice::from_ref(&zone));
        let ics = build_reply_ics(&ctx, "me@example.com", None, Rsvp::Accepted).unwrap();
        assert!(ics.contains(&zone), "ics=\n{ics}");
    }

    #[test]
    fn the_text_escapes_of_a_tzid_are_undone() {
        assert_eq!(unescape_text(r"A\, B\; C\\D\nE\"), r"A, B; C\D\nE\");
    }

    #[test]
    fn a_reply_to_utc_times_declares_no_vtimezone() {
        let request = exchange_request("DTSTART:20261029T120000Z", "DTEND:20261029T123000Z");
        let ctx = reply_context_from_ics(request.as_bytes()).unwrap();
        assert!(ctx.timezones.is_empty());
        let ics = build_reply_ics(&ctx, "me@example.com", None, Rsvp::Accepted).unwrap();
        assert!(!ics.contains("VTIMEZONE"), "ics=\n{ics}");
        assert!(
            unfold(&ics).contains("DTSTART:20261029T120000Z"),
            "ics=\n{ics}"
        );
    }

    #[test]
    fn the_reply_cn_falls_back_to_the_display_name_and_is_otherwise_omitted() {
        // Exchange writes the bare address as the CN of an outside attendee.
        let request = exchange_request("DTSTART:20261029T120000Z", "DTEND:20261029T123000Z")
            .replace("CN=Sylvain H:", "CN=me@example.com:");
        let ctx = reply_context_from_ics(request.as_bytes()).unwrap();
        let named = unfold(
            &build_reply_ics(&ctx, "me@example.com", Some("Jane Doe"), Rsvp::Accepted).unwrap(),
        );
        assert!(
            named.contains("ATTENDEE;CN=Jane Doe;PARTSTAT=ACCEPTED:mailto:me@example.com"),
            "ics=\n{named}"
        );

        // No CN in the invite and no display name: no CN at all.
        let ctx = reply_context_from_ics(RECEIVED_REQUEST.as_bytes()).unwrap();
        let bare = unfold(&build_reply_ics(&ctx, "me@example.com", None, Rsvp::Accepted).unwrap());
        assert!(
            bare.contains("ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.com"),
            "ics=\n{bare}"
        );
    }

    #[test]
    fn build_reply_ics_echoes_date_only_dtstart_dtend_verbatim() {
        let ctx = reply_context_from_ics(RECEIVED_REQUEST_DATE_ONLY.as_bytes()).unwrap();
        let ics = unfold(&build_reply_ics(&ctx, "me@example.com", None, Rsvp::Declined).unwrap());
        // VALUE=DATE param + date-only value preserved verbatim.
        assert!(ics.contains("DTSTART;VALUE=DATE:20260720"), "ics=\n{}", ics);
        assert!(ics.contains("DTEND;VALUE=DATE:20260721"), "ics=\n{}", ics);
    }

    #[test]
    fn build_reply_ics_omits_dtstart_when_invite_had_none() {
        // Defensive: an invite with no DTSTART yields a REPLY without one
        // (rather than failing). DTEND alone is dropped too (needs a start).
        let no_start = RECEIVED_REQUEST.replace("DTSTART:20260720T120000Z\r\n", "");
        let ctx = reply_context_from_ics(no_start.as_bytes()).unwrap();
        assert!(ctx.dtstart.is_none());
        let ics = unfold(&build_reply_ics(&ctx, "me@example.com", None, Rsvp::Accepted).unwrap());
        assert!(!ics.contains("DTSTART"), "ics=\n{}", ics);
        assert!(!ics.contains("DTEND"), "ics=\n{}", ics);
    }

    #[test]
    fn build_reply_ics_roundtrips_through_receive_parser() {
        let ctx = reply_context_from_ics(RECEIVED_REQUEST.as_bytes()).unwrap();
        let ics = build_reply_ics(&ctx, "me@example.com", None, Rsvp::Accepted).unwrap();
        let parsed = crate::calendar::parse_ics(ics.as_bytes()).expect("parses");
        assert_eq!(parsed.method.as_deref(), Some("REPLY"));
        assert_eq!(
            parsed.uid.as_deref(),
            Some("040000008200E00074C5B7101A82E00800000000@outlook.com")
        );
        assert_eq!(parsed.sequence, 3);
        assert_eq!(parsed.organizer.as_deref(), Some("chair@tum.de"));
        assert_eq!(parsed.attendees.len(), 1);
        assert_eq!(parsed.attendees[0].address, "me@example.com");
        assert_eq!(parsed.attendees[0].status, "accepted");
        // DTSTART/DTEND survive the round-trip (needed for Exchange interop).
        assert_eq!(parsed.start.as_deref(), Some("2026-07-20T12:00:00Z"));
        assert_eq!(parsed.end.as_deref(), Some("2026-07-20T13:00:00Z"));
    }

    #[test]
    fn build_invite_ics_roundtrips_through_receive_parser() {
        // The sent invite must parse back through the #0027 receive path.
        let ics = build_invite_ics(&spec()).unwrap();
        assert!(crate::calendar::is_imip_invite(ics.as_bytes()));
        let parsed = crate::calendar::parse_ics(ics.as_bytes()).expect("parses");
        assert_eq!(parsed.method.as_deref(), Some("REQUEST"));
        assert_eq!(parsed.uid.as_deref(), Some("fixed-uid@mailypoppins"));
        assert_eq!(parsed.sequence, 0);
        assert_eq!(parsed.summary.as_deref(), Some("LOC Day planning"));
        assert_eq!(parsed.start.as_deref(), Some("2026-07-20T12:00:00Z"));
        assert_eq!(parsed.end.as_deref(), Some("2026-07-20T13:00:00Z"));
        assert_eq!(parsed.location.as_deref(), Some("Room 4.12"));
        assert_eq!(parsed.organizer.as_deref(), Some("me@example.com"));
        assert_eq!(parsed.attendees.len(), 2);
        assert_eq!(parsed.attendees[0].address, "a@example.com");
    }
}
