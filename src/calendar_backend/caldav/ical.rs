//! iCalendar content lines as a CalDAV server holds them (PERSO-257): a
//! component tree that keeps every property and parameter as written, so a
//! write changes what it means to and sends the rest of the server's copy
//! back byte for byte.
//!
//! The icalendar crate's parsed tree is not used for this: it unescapes a
//! `TEXT` value and writes it back unescaped, and drops the quotes around a
//! parameter value, so a description with a line break or an attendee named
//! `"Doe, John"` would not survive a round trip (checked against 0.17.12).
//!
//! A value is kept escaped as written ([`Property::value`]); [`Property::text`]
//! unescapes a `TEXT` value and [`Property::set_text`] escapes one. A
//! parameter keeps its quotes ([`Property::raw_param`]); [`Property::param`]
//! reads it without them.

use std::fmt::Write as _;

use anyhow::{anyhow, bail, Result};
use chrono::{DateTime, Duration, NaiveDate, NaiveDateTime, Utc};
use chrono_tz::Tz;

/// The longest line, in octets, [`Component::to_ics`] writes before folding
/// (RFC 5545 3.1).
const FOLD_AT: usize = 75;

/// One content line: its name in upper case, its parameters as written, and
/// its value as written (escaped).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Property {
    pub name: String,
    /// Each parameter's name in upper case and its value as written, quotes
    /// included.
    pub params: Vec<(String, String)>,
    pub value: String,
}

impl Property {
    /// A property with no parameter and `value` taken as written.
    pub fn new(name: &str, value: impl Into<String>) -> Self {
        Property {
            name: name.to_ascii_uppercase(),
            params: Vec::new(),
            value: value.into(),
        }
    }

    /// A `TEXT` property with `text` escaped.
    pub fn text_value(name: &str, text: &str) -> Self {
        Property::new(name, escape_text(text))
    }

    /// The parameter `name` as written, quotes included.
    pub fn raw_param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The parameter `name` without its quotes.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.raw_param(name).map(unquote)
    }

    /// Set the parameter `name` to `value`, quoted when it needs to be,
    /// replacing any it had.
    pub fn set_param(&mut self, name: &str, value: &str) {
        let value = quote_param(value);
        let name = name.to_ascii_uppercase();
        match self.params.iter_mut().find(|(key, _)| *key == name) {
            Some((_, held)) => *held = value,
            None => self.params.push((name, value)),
        }
    }

    /// Drop the parameter `name`.
    pub fn remove_param(&mut self, name: &str) {
        self.params
            .retain(|(key, _)| !key.eq_ignore_ascii_case(name));
    }

    /// The value read as `TEXT`: escapes resolved.
    pub fn text(&self) -> String {
        unescape_text(&self.value)
    }

    /// A calendar address (`mailto:a@b.org`) as the bare address, lower
    /// case; `None` for any other scheme.
    pub fn address(&self) -> Option<String> {
        mailto_address(&self.value)
    }

    /// The address its `SENT-BY` parameter names, as [`Property::address`]
    /// reads the value: who sends an organizer's messages for it.
    pub fn sent_by(&self) -> Option<String> {
        mailto_address(self.param("SENT-BY")?)
    }

    fn write(&self, out: &mut String) {
        let mut line = self.name.clone();
        for (key, value) in &self.params {
            let _ = write!(line, ";{key}={value}");
        }
        line.push(':');
        line.push_str(&self.value);
        fold(&line, out);
    }
}

/// One component (`VCALENDAR`, `VEVENT`, `VALARM`, ...): its properties and
/// sub-components in the order written.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Component {
    pub name: String,
    pub properties: Vec<Property>,
    pub components: Vec<Component>,
}

impl Component {
    pub fn new(name: &str) -> Self {
        Component {
            name: name.to_ascii_uppercase(),
            ..Default::default()
        }
    }

    /// The first property `name`.
    pub fn prop(&self, name: &str) -> Option<&Property> {
        self.properties
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }

    /// The first property `name`, to change it.
    pub fn prop_mut(&mut self, name: &str) -> Option<&mut Property> {
        self.properties
            .iter_mut()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }

    /// Every property `name`, in order.
    pub fn props<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Property> + 'a {
        self.properties
            .iter()
            .filter(move |p| p.name.eq_ignore_ascii_case(name))
    }

    /// The value of the first `name` read as `TEXT`, `None` when absent or
    /// blank.
    pub fn text(&self, name: &str) -> Option<String> {
        self.prop(name)
            .map(Property::text)
            .filter(|text| !text.trim().is_empty())
    }

    /// The value of the first `name` as written, trimmed.
    pub fn value(&self, name: &str) -> Option<&str> {
        self.prop(name).map(|p| p.value.trim())
    }

    /// Replace every property `name` with `property`, in the place the
    /// first stood, or at the end.
    pub fn set(&mut self, property: Property) {
        let at = self
            .properties
            .iter()
            .position(|p| p.name.eq_ignore_ascii_case(&property.name));
        self.remove(&property.name);
        match at {
            Some(at) => self
                .properties
                .insert(at.min(self.properties.len()), property),
            None => self.properties.push(property),
        }
    }

    /// Set `name` to the `TEXT` `text`, or drop it when `text` is `None` or
    /// blank.
    pub fn set_text(&mut self, name: &str, text: Option<&str>) {
        match text.map(str::trim).filter(|t| !t.is_empty()) {
            Some(text) => self.set(Property::text_value(name, text)),
            None => self.remove(name),
        }
    }

    /// Drop every property `name`.
    pub fn remove(&mut self, name: &str) {
        self.properties
            .retain(|p| !p.name.eq_ignore_ascii_case(name));
    }

    /// Every sub-component `name`, in order.
    pub fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Component> + 'a {
        self.components
            .iter()
            .filter(move |c| c.name.eq_ignore_ascii_case(name))
    }

    /// The component and its sub-components as content lines, folded, each
    /// ending in CRLF.
    pub fn to_ics(&self) -> String {
        let mut out = String::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut String) {
        fold(&format!("BEGIN:{}", self.name), out);
        for property in &self.properties {
            property.write(out);
        }
        for component in &self.components {
            component.write(out);
        }
        fold(&format!("END:{}", self.name), out);
    }
}

/// The root component of `text` (a `VCALENDAR` in practice). Lines are
/// unfolded first; a line that is not a content line, a component left open
/// and content after the root are errors.
pub fn parse(text: &str) -> Result<Component> {
    let mut open: Vec<Component> = Vec::new();
    let mut root: Option<Component> = None;
    for line in unfold(text) {
        if line.trim().is_empty() {
            continue;
        }
        let property = content_line(&line)?;
        if property.name == "BEGIN" {
            if root.is_some() {
                bail!("content after the end of {}", property.value);
            }
            open.push(Component::new(property.value.trim()));
        } else if property.name == "END" {
            let component = open
                .pop()
                .ok_or_else(|| anyhow!("END:{} closes nothing", property.value))?;
            if !component.name.eq_ignore_ascii_case(property.value.trim()) {
                bail!(
                    "END:{} closes BEGIN:{}",
                    property.value.trim(),
                    component.name
                );
            }
            match open.last_mut() {
                Some(parent) => parent.components.push(component),
                None => root = Some(component),
            }
        } else {
            let Some(component) = open.last_mut() else {
                bail!(
                    "the property {} stands outside any component",
                    property.name
                );
            };
            component.properties.push(property);
        }
    }
    if let Some(unclosed) = open.last() {
        bail!("the calendar ends inside {}", unclosed.name);
    }
    root.ok_or_else(|| anyhow!("the calendar holds no component"))
}

/// The logical lines of `text`: a line starting with a space or a tab
/// continues the one before it (RFC 5545 3.1), CRLF or a bare LF ending each.
fn unfold(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        match raw.strip_prefix([' ', '\t']) {
            Some(rest) if !lines.is_empty() => {
                if let Some(last) = lines.last_mut() {
                    last.push_str(rest);
                }
            }
            _ => lines.push(raw.to_string()),
        }
    }
    lines
}

/// One unfolded content line: `NAME;PARAM=value;...:value`, the colon and
/// semicolons inside a quoted parameter value taken as text.
fn content_line(line: &str) -> Result<Property> {
    let mut quoted = false;
    let mut cuts: Vec<usize> = Vec::new();
    let mut colon = None;
    for (at, ch) in line.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            ';' if !quoted => cuts.push(at),
            ':' if !quoted => {
                colon = Some(at);
                break;
            }
            _ => {}
        }
    }
    let colon = colon.ok_or_else(|| anyhow!("not a content line: {line:?}"))?;
    let head = &line[..colon];
    let value = line[colon + 1..].to_string();
    let mut parts = Vec::new();
    let mut start = 0;
    for cut in cuts {
        parts.push(&head[start..cut]);
        start = cut + 1;
    }
    parts.push(&head[start..]);
    let name = parts[0].trim();
    if name.is_empty() {
        bail!("a content line without a name: {line:?}");
    }
    let mut params = Vec::new();
    for part in &parts[1..] {
        let (key, raw) = part.split_once('=').unwrap_or((part, ""));
        params.push((key.trim().to_ascii_uppercase(), raw.to_string()));
    }
    Ok(Property {
        name: name.to_ascii_uppercase(),
        params,
        value,
    })
}

/// `line` folded at [`FOLD_AT`] octets on character boundaries, each piece
/// after the first opened with a space, every piece ending in CRLF.
fn fold(line: &str, out: &mut String) {
    let mut width = 0;
    for ch in line.chars() {
        let len = ch.len_utf8();
        if width + len > FOLD_AT {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(ch);
        width += len;
    }
    out.push_str("\r\n");
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
}

/// A `mailto:` calendar address as the bare address, lower case; `None`
/// for any other scheme.
fn mailto_address(value: &str) -> Option<String> {
    let (scheme, rest) = value.trim().split_once(':')?;
    scheme
        .eq_ignore_ascii_case("mailto")
        .then(|| rest.trim().to_ascii_lowercase())
        .filter(|address| !address.is_empty())
}

/// A parameter value as written: in quotes when it holds a colon, a
/// semicolon or a comma (RFC 5545 3.2), its own quotes dropped, since a
/// parameter value cannot carry one.
fn quote_param(value: &str) -> String {
    let value = value.replace('"', "");
    if value.contains([':', ';', ',']) {
        format!("\"{value}\"")
    } else {
        value
    }
}

/// `text` escaped as a `TEXT` value (RFC 5545 3.3.11).
pub fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' | '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out
}

/// A `TEXT` value with its escapes resolved.
pub fn unescape_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// A `DATE`, `DATE-TIME` or `RECURRENCE-ID` value as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DateValue {
    Date(NaiveDate),
    Utc(DateTime<Utc>),
    /// A local time with its `TZID` as written.
    Zoned(NaiveDateTime, String),
    /// A local time with no zone: wall time wherever the reader is.
    Floating(NaiveDateTime),
}

impl DateValue {
    /// The value `property` holds, its `TZID` and `VALUE=DATE` read; `None`
    /// when unreadable. A list (`EXDATE:a,b`) is read by
    /// [`DateValue::list_of`].
    pub fn of(property: &Property) -> Option<DateValue> {
        DateValue::read(property.value.trim(), property)
    }

    /// Every value of a list property (`EXDATE`, `RDATE`), a `PERIOD`
    /// read by its start.
    pub fn list_of(property: &Property) -> Vec<DateValue> {
        property
            .value
            .split(',')
            .filter_map(|value| {
                let start = value.split('/').next().unwrap_or(value).trim();
                DateValue::read(start, property)
            })
            .collect()
    }

    fn read(value: &str, property: &Property) -> Option<DateValue> {
        if property
            .param("VALUE")
            .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
            || value.len() == 8
        {
            return NaiveDate::parse_from_str(value, "%Y%m%d")
                .ok()
                .map(DateValue::Date);
        }
        if let Some(utc) = value.strip_suffix(['Z', 'z']) {
            let at = NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S").ok()?;
            return Some(DateValue::Utc(at.and_utc()));
        }
        let at = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?;
        Some(match property.param("TZID") {
            Some(tzid) if !tzid.trim().is_empty() => DateValue::Zoned(at, tzid.trim().to_string()),
            _ => DateValue::Floating(at),
        })
    }

    pub fn is_date(&self) -> bool {
        matches!(self, DateValue::Date(_))
    }

    /// The zone a timed value is written in: its `TZID` resolved
    /// ([`zone_named`], `host` when the name is unknown), UTC, or `host`
    /// for a floating time; `None` for a date.
    pub fn zone(&self, host: Tz) -> Option<Tz> {
        match self {
            DateValue::Date(_) => None,
            DateValue::Utc(_) => Some(chrono_tz::UTC),
            DateValue::Zoned(_, tzid) => Some(zone_named(tzid).unwrap_or(host)),
            DateValue::Floating(_) => Some(host),
        }
    }

    /// The instant of a timed value, a date read as its midnight in `host`.
    pub fn instant(&self, host: Tz) -> DateTime<Utc> {
        match self {
            DateValue::Utc(at) => *at,
            DateValue::Date(date) => local_instant(host, date.and_time(chrono::NaiveTime::MIN)),
            DateValue::Zoned(at, _) | DateValue::Floating(at) => {
                local_instant(self.zone(host).unwrap_or(host), *at)
            }
        }
    }
}

/// The instant a UTC `DATE-TIME` text names (`20261029T120000Z`), as a
/// `FREEBUSY` period writes its ends.
pub fn utc_of(text: &str) -> Option<DateTime<Utc>> {
    let at = text.trim().strip_suffix(['Z', 'z'])?;
    NaiveDateTime::parse_from_str(at, "%Y%m%dT%H%M%S")
        .ok()
        .map(|at| at.and_utc())
}

/// The instant of the wall time `local` in `zone` as mp reads one
/// everywhere ([`crate::calendar::resolve_local`]): the earlier of two in a
/// fold, and one in a gap with the offset before it (RFC 5545 3.3.5).
pub fn local_instant(zone: Tz, local: NaiveDateTime) -> DateTime<Utc> {
    crate::calendar::resolve_local(&zone, &local)
        .map_or_else(|| local.and_utc(), |at| at.with_timezone(&Utc))
}

/// The IANA zone a `TZID` names: an IANA name, one behind a vendor prefix
/// (`/mozilla.org/20050126_1/Europe/Berlin`, `/citadel.org/.../Europe/Berlin`),
/// or a Windows name (`W. Europe Standard Time`).
pub fn zone_named(tzid: &str) -> Option<Tz> {
    let tzid = unquote(tzid.trim());
    if let Some(zone) = crate::calendar_model::parse_zone(tzid) {
        return Some(zone);
    }
    let segments: Vec<&str> = tzid.split('/').filter(|s| !s.is_empty()).collect();
    for take in [3, 2, 1] {
        if segments.len() >= take {
            let tail = segments[segments.len() - take..].join("/");
            if let Some(zone) = crate::calendar_model::parse_zone(&tail) {
                return Some(zone);
            }
        }
    }
    crate::windows_zones::windows_zone_to_iana(tzid).and_then(crate::calendar_model::parse_zone)
}

/// A `DURATION` value (`PT15M`, `-P1D`, `P1W`, `-P1DT2H`) as a signed
/// duration; `None` when unreadable.
pub fn duration(value: &str) -> Option<Duration> {
    let value = value.trim();
    let (negative, rest) = match value.as_bytes().first()? {
        b'-' => (true, &value[1..]),
        b'+' => (false, &value[1..]),
        _ => (false, value),
    };
    let rest = rest.strip_prefix(['P', 'p'])?;
    let mut total = Duration::zero();
    let mut number = String::new();
    let mut timed = false;
    let mut any = false;
    for ch in rest.chars() {
        match ch.to_ascii_uppercase() {
            '0'..='9' => number.push(ch),
            'T' => timed = true,
            unit => {
                let n: i64 = number.parse().ok()?;
                number.clear();
                any = true;
                total += match (unit, timed) {
                    ('W', false) => Duration::weeks(n),
                    ('D', false) => Duration::days(n),
                    ('H', true) => Duration::hours(n),
                    ('M', true) => Duration::minutes(n),
                    ('S', true) => Duration::seconds(n),
                    _ => return None,
                };
            }
        }
    }
    (any && number.is_empty()).then_some(if negative { -total } else { total })
}

/// `at` as a UTC `DATE-TIME` value (`20261222T020000Z`).
pub fn utc_value(at: DateTime<Utc>) -> String {
    at.format("%Y%m%dT%H%M%SZ").to_string()
}

/// `date` as a `DATE` value (`20261222`).
pub fn date_value(date: NaiveDate) -> String {
    date.format("%Y%m%d").to_string()
}

/// `local` as a local `DATE-TIME` value (`20261222T030000`).
pub fn local_value(local: NaiveDateTime) -> String {
    local.format("%Y%m%dT%H%M%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    const ZIMBRA: &str = "BEGIN:VCALENDAR\r\nPRODID:Zimbra-Calendar-Provider\r\nVERSION:2.0\r\n\
        BEGIN:VEVENT\r\nUID:040000008200E00074C5B7101A82E008000000005CF064C79A67DD010000000000000000\r\n \
        100000004942B4AF37E4444D8889FDD703925E16\r\nSUMMARY:test-invitation\r\n\
        DESCRIPTION:line one\\nline two\\, with a comma\\; and a semicolon\r\n\
        ATTENDEE;CN=\"Doe, John\";ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RS\r\n VP=TRUE:mailto:John@Example.org\r\n\
        DTSTART;TZID=\"Europe/Berlin\":20261029T130000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    /// A server's copy reads back with its folded lines joined, its quoted
    /// parameters kept, and writes back as it came, folded at 75 octets.
    #[test]
    fn a_server_copy_round_trips_as_written() {
        let calendar = parse(ZIMBRA).unwrap();
        assert_eq!(calendar.name, "VCALENDAR");
        let event = calendar.children("VEVENT").next().unwrap();
        assert_eq!(
            event.value("UID"),
            Some(
                "040000008200E00074C5B7101A82E008000000005CF064C79A67DD010000000000000000\
                 100000004942B4AF37E4444D8889FDD703925E16"
            )
        );
        assert_eq!(
            event.text("DESCRIPTION").as_deref(),
            Some("line one\nline two, with a comma; and a semicolon")
        );
        let attendee = event.prop("ATTENDEE").unwrap();
        assert_eq!(attendee.raw_param("CN"), Some("\"Doe, John\""));
        assert_eq!(attendee.param("CN"), Some("Doe, John"));
        assert_eq!(attendee.param("RSVP"), Some("TRUE"));
        assert_eq!(attendee.address().as_deref(), Some("john@example.org"));
        let written = calendar.to_ics();
        assert!(
            written.lines().all(|line| line.len() <= FOLD_AT + 1),
            "{written}"
        );
        assert_eq!(parse(&written).unwrap(), calendar);
        assert!(written.contains("DESCRIPTION:line one\\nline two\\, with a comma\\; and a"));
        assert!(written.contains("ATTENDEE;CN=\"Doe, John\";ROLE=REQ-PARTICIPANT;"));
    }

    /// A text set through the tree is escaped, a parameter value with a
    /// comma quoted, and a long line of multi-byte characters folded on
    /// character boundaries.
    #[test]
    fn a_change_escapes_its_text_and_quotes_its_parameters() {
        let mut event = Component::new("vevent");
        event.set_text("SUMMARY", Some("mp test; a, b\\c\nnext"));
        let mut attendee = Property::new("ATTENDEE", "mailto:info@mailypoppins.com");
        attendee.set_param("cn", "Info, Mailypoppins");
        attendee.set_param("PARTSTAT", "ACCEPTED");
        attendee.set_param("partstat", "DECLINED");
        event.properties.push(attendee);
        event.set_text("LOCATION", Some("ü".repeat(60).as_str()));
        let written = event.to_ics();
        assert!(written.starts_with("BEGIN:VEVENT\r\nSUMMARY:mp test\\; a\\, b\\\\c\\nnext\r\n"));
        assert!(written.contains("ATTENDEE;CN=\"Info, Mailypoppins\";PARTSTAT=DECLINED:mailto:"));
        assert!(written.lines().all(|line| line.len() <= FOLD_AT + 1));
        let back = parse(&written).unwrap();
        assert_eq!(
            back.text("SUMMARY").as_deref(),
            Some("mp test; a, b\\c\nnext")
        );
        assert_eq!(back.text("LOCATION"), Some("ü".repeat(60)));
        event.set_text("LOCATION", Some("  "));
        assert!(event.prop("LOCATION").is_none());
    }

    #[test]
    fn a_broken_calendar_is_an_error() {
        for broken in [
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nEND:VCALENDAR\r\n",
            "BEGIN:VCALENDAR\r\n",
            "SUMMARY:x\r\n",
            "BEGIN:VCALENDAR\r\nnot a line\r\nEND:VCALENDAR\r\n",
            "",
        ] {
            assert!(parse(broken).is_err(), "{broken:?}");
        }
    }

    /// Dates, UTC times, zoned and floating times, and the zone names
    /// servers write.
    #[test]
    fn date_values_and_zones_read_as_servers_write_them() {
        let read = |line: &str| DateValue::of(&content_line(line).unwrap()).unwrap();
        let berlin: Tz = "Europe/Berlin".parse().unwrap();
        assert_eq!(
            read("DTSTART;VALUE=DATE:20261222"),
            DateValue::Date(NaiveDate::from_ymd_opt(2026, 12, 22).unwrap())
        );
        let zoned = read("DTSTART;TZID=\"Europe/Berlin\":20261222T030000");
        assert_eq!(zoned.zone(chrono_tz::UTC), Some(berlin));
        assert_eq!(
            zoned.instant(chrono_tz::UTC),
            Utc.with_ymd_and_hms(2026, 12, 22, 2, 0, 0).unwrap()
        );
        assert_eq!(
            read("DTSTART:20261222T020000Z").instant(berlin),
            Utc.with_ymd_and_hms(2026, 12, 22, 2, 0, 0).unwrap()
        );
        assert_eq!(
            read("DTSTART:20261222T030000").instant(berlin),
            Utc.with_ymd_and_hms(2026, 12, 22, 2, 0, 0).unwrap()
        );
        assert_eq!(
            zone_named("/mozilla.org/20050126_1/Europe/Berlin"),
            Some(berlin)
        );
        assert_eq!(zone_named("W. Europe Standard Time"), Some(berlin));
        assert_eq!(zone_named("Nowhere/Special"), None);
        let list = DateValue::list_of(
            &content_line("EXDATE;TZID=Europe/Berlin:20261229T030000,20270105T030000").unwrap(),
        );
        assert_eq!(list.len(), 2);
    }

    /// A wall time in a gap reads with the offset before it (RFC 5545
    /// 3.3.5): 02:30 on Berlin's spring-forward day is 01:30 UTC, as the
    /// rest of mp reads it ([`crate::calendar::resolve_local`]); one in a
    /// fold is the earlier.
    #[test]
    fn a_wall_time_in_a_gap_reads_with_the_offset_before_it() {
        let berlin: Tz = "Europe/Berlin".parse().unwrap();
        let local = |text: &str| NaiveDateTime::parse_from_str(text, "%Y%m%dT%H%M%S").unwrap();
        assert_eq!(
            local_instant(berlin, local("20270328T023000")),
            Utc.with_ymd_and_hms(2027, 3, 28, 1, 30, 0).unwrap()
        );
        assert_eq!(
            local_instant(berlin, local("20271031T023000")),
            Utc.with_ymd_and_hms(2027, 10, 31, 0, 30, 0).unwrap()
        );
    }

    #[test]
    fn durations_read_with_their_sign() {
        assert_eq!(duration("-PT15M"), Some(Duration::minutes(-15)));
        assert_eq!(duration("P1D"), Some(Duration::days(1)));
        assert_eq!(
            duration("-P1DT2H"),
            Some(-(Duration::days(1) + Duration::hours(2)))
        );
        assert_eq!(duration("P2W"), Some(Duration::weeks(2)));
        assert_eq!(duration("PT0S"), Some(Duration::zero()));
        assert_eq!(duration("PT"), None);
        assert_eq!(duration("15M"), None);
    }
}
