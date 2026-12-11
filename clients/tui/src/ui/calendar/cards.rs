//! The wide tier's left column (PERSO-429): the mini-month of the anchor's
//! month, the calendars card under it, then the event card of the event
//! under the cursor, which takes the place of the strip under the grid.
//!
//! The cards only read: showing a calendar, answering an event and opening
//! the event's whole card stay with the `c`, `V` and `Enter` overlays.

use chrono::{DateTime, NaiveDate, Utc};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use mp_client::format::{calendar_names, calendar_tag};
use mp_protocol::calendar::IMIP_EVENT_PREFIX;

use super::super::super::app::{day_part, App, CalendarEvent, CalendarEventTime, DayPart, Tz};
use super::super::super::{glyphs, theme};
use super::super::mini_month::{self, MINI_MONTH_HEIGHT};
use super::super::util::{display_width, truncate};
use super::super::widgets::{card_titled, pill};
use super::{calendar_colour, event_style, message, parse_hex, status_style, title_of, wrap};

/// The rows a card's frame takes: the border and the padding row on each
/// side.
const CARD_FRAME: u16 = 4;

/// The event card's least height, kept before the calendars card gets any
/// room: its frame, the title and the date.
const EVENT_CARD_MIN_HEIGHT: u16 = CARD_FRAME + 2;

/// The left column over `area`: the mini-month's ten rows, then the
/// calendars card as tall as its calendars, then the event card in the
/// rest. On a short column the calendars card gives up its rows first,
/// down to none, so the event card keeps its title and date.
pub(super) fn render_left_column(app: &App, frame: &mut Frame, area: Rect) {
    let cv = &app.calendar_view;
    let month = Rect {
        height: area.height.min(MINI_MONTH_HEIGHT),
        ..area
    };
    // The month of the day under the cursor; with no row under it, today's
    // when the view holds today, else the anchor's.
    let (first, last) = cv.layout.days(cv.anchor);
    let day = app.selected_calendar_entry().map_or_else(
        || {
            if (first..=last).contains(&cv.today) {
                cv.today
            } else {
                cv.anchor
            }
        },
        |entry| entry.day,
    );
    mini_month::render_mini_month(frame, month, day, cv.today);
    let below = area.height.saturating_sub(MINI_MONTH_HEIGHT + 1);
    if below == 0 {
        return;
    }
    let mut rest = Rect {
        y: area.y + MINI_MONTH_HEIGHT + 1,
        height: below,
        ..area
    };
    let wanted = u16::try_from(cv.calendars.len())
        .unwrap_or(u16::MAX)
        .saturating_add(CARD_FRAME);
    let height = wanted.min(rest.height.saturating_sub(EVENT_CARD_MIN_HEIGHT + 1));
    if !cv.calendars.is_empty() && height > CARD_FRAME {
        render_calendars_card(app, frame, Rect { height, ..rest });
        rest.y += height + 1;
        rest.height -= height + 1;
    }
    render_event_card(app, frame, rest);
}

/// The calendars card: `calendars · N shown`, then each calendar behind a
/// checkbox in its colour, checked when it is shown. When the rows run out
/// the last one counts the calendars left out: `+N more`.
fn render_calendars_card(app: &App, frame: &mut Frame, area: Rect) {
    let t = theme::active();
    let calendars = &app.calendar_view.calendars;
    let shown = calendars.iter().filter(|c| c.visible).count();
    let block = card_titled(
        "calendars",
        vec![Span::styled(
            format!("{shown} shown"),
            Style::default().fg(t.text_muted),
        )],
        false,
        None,
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let rows = usize::from(inner.height);
    let width = usize::from(inner.width);
    let listed = if calendars.len() > rows {
        rows.saturating_sub(1)
    } else {
        calendars.len()
    };
    let mut lines: Vec<Line> = calendars
        .iter()
        .take(listed)
        .map(|calendar| {
            let colour = calendar
                .color
                .as_deref()
                .and_then(parse_hex)
                .unwrap_or(t.accent);
            let (glyph, fg) = if calendar.visible {
                (glyphs::CHECKBOX_CHECKED_OUTLINE.get(), t.text)
            } else {
                (glyphs::CHECKBOX_BLANK_CIRCLE.get(), t.text_muted)
            };
            Line::from(vec![
                Span::styled(format!("{glyph} "), Style::default().fg(colour)),
                Span::styled(
                    truncate(&calendar.name, width.saturating_sub(2)),
                    Style::default().fg(fg),
                ),
            ])
        })
        .collect();
    if listed < calendars.len() {
        lines.push(Line::styled(
            format!("+{} more", calendars.len() - listed),
            Style::default().fg(t.text_faint),
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

/// One row of the event card.
enum Row {
    Text(Line<'static>),
    Blank,
    /// A hairline across the card, frame to frame.
    Rule,
}

/// The event card of the event under the cursor, titled with my answer
/// when I am a guest; a muted line when there is no event under it.
fn render_event_card(app: &App, frame: &mut Frame, area: Rect) {
    if area.height <= CARD_FRAME || area.width <= CARD_FRAME {
        return;
    }
    let t = theme::active();
    let selected = app.selected_calendar_entry().zip(app.selected_event());
    let after = selected
        .and_then(|(_, event)| own_answer(event))
        .map(|word| vec![Span::styled(word, Style::default().fg(t.text_muted))])
        .unwrap_or_default();
    let block = card_titled("event", after, false, None);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let Some((entry, event)) = selected else {
        return message(frame, inner, "no event selected");
    };
    let mut rows = event_rows(app, entry.day, event, usize::from(inner.width));
    rows.truncate(usize::from(inner.height));
    // A cut card ends on its last line of text, not on a section's rule.
    while matches!(rows.last(), Some(Row::Blank | Row::Rule)) {
        rows.pop();
    }
    for (row, y) in rows.into_iter().zip(inner.y..inner.bottom()) {
        match row {
            Row::Text(line) => {
                frame.render_widget(
                    Paragraph::new(line),
                    Rect {
                        y,
                        height: 1,
                        ..inner
                    },
                );
            }
            Row::Blank => {}
            Row::Rule => hairline(frame, area, y),
        }
    }
}

/// A hairline across `area`'s card on row `y`, joined to its frame.
fn hairline(frame: &mut Frame, area: Rect, y: u16) {
    let style = Style::default().fg(theme::active().border);
    let right = area.right() - 1;
    let buf = frame.buffer_mut();
    for x in area.x..=right {
        let symbol = if x == area.x {
            glyphs::JOIN_LEFT
        } else if x == right {
            glyphs::JOIN_RIGHT
        } else {
            glyphs::RULE
        };
        buf[(x, y)].set_symbol(symbol.get()).set_style(style);
    }
}

/// The event card's rows for `event` on `day`, `width` cells wide: the
/// title, when, where and the calendar; then the guests, the events it
/// overlaps and the answer pills, each in a section of its own when it has
/// anything to show.
fn event_rows(app: &App, day: NaiveDate, event: &CalendarEvent, width: usize) -> Vec<Row> {
    let t = theme::active();
    let cv = &app.calendar_view;
    let text = Style::default().fg(t.text);
    let muted = Style::default().fg(t.text_muted);
    let faint = Style::default().fg(t.text_faint);
    let mut rows = Vec::new();

    let mut title = wrap(&title_of(event), width);
    if title.len() > 2 {
        let rest = title[1..].join(" ");
        title.truncate(1);
        title.push(truncate(&rest, width));
    }
    let bold = event_style(event).add_modifier(Modifier::BOLD);
    rows.extend(title.into_iter().map(|l| Row::Text(Line::styled(l, bold))));
    rows.push(Row::Text(Line::styled(
        day.format("%a %-d %b").to_string(),
        text,
    )));
    if let Some(part) = day_part(event, day, cv.zone) {
        rows.push(Row::Text(Line::styled(clock_range(part), muted)));
    }
    if let Some(place) = event.location.as_deref().map(str::trim) {
        if !place.is_empty() {
            rows.push(Row::Text(Line::styled(truncate(place, width), text)));
        }
    }
    let name = cv
        .calendars
        .iter()
        .find(|c| c.account == event.account && c.id == event.calendar)
        .map(|c| c.name.clone())
        .unwrap_or_else(|| calendar_tag(event, &calendar_names(&cv.calendars)));
    rows.push(Row::Text(Line::from(vec![
        Span::styled(
            glyphs::CURSOR_BAR.get(),
            Style::default().fg(calendar_colour(app, event)),
        ),
        Span::styled(truncate(&name, width.saturating_sub(1)), text),
    ])));

    if !event.attendees.is_empty() {
        section(&mut rows, "guests", event.attendees.len());
        for attendee in &event.attendees {
            let who = attendee
                .name
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(&attendee.email);
            let word = guest_answer(&attendee.status);
            let room = width.saturating_sub(display_width(word) + 1);
            let who = truncate(who, room);
            let pad = width.saturating_sub(display_width(&who) + display_width(word));
            rows.push(Row::Text(Line::from(vec![
                Span::styled(who, text),
                Span::raw(" ".repeat(pad)),
                Span::styled(word, status_style(&attendee.status)),
            ])));
        }
    }

    let overlaps = overlapping(app, event);
    if !overlaps.is_empty() {
        section(&mut rows, "overlaps", overlaps.len());
        for other in overlaps {
            rows.push(Row::Text(Line::from(vec![
                Span::styled(
                    glyphs::CURSOR_BAR.get(),
                    Style::default().fg(calendar_colour(app, other)),
                ),
                Span::styled(truncate(&title_of(other), width.saturating_sub(1)), muted),
            ])));
            if let Some((start, end)) = span(other) {
                rows.push(Row::Text(Line::styled(
                    format!(" {}", instant_range(start, end, cv.zone)),
                    faint,
                )));
            }
        }
    }

    if answerable(event) {
        rows.extend([Row::Blank, Row::Rule, Row::Blank]);
        let mut spans = vec![Span::styled("V", text.add_modifier(Modifier::BOLD))];
        for (word, status) in [
            ("yes", "accepted"),
            ("maybe", "tentative"),
            ("no", "declined"),
        ] {
            spans.push(Span::raw(" "));
            spans.extend(if event.own_response == status {
                pill(word.to_string(), t.success, t.ink, true)
            } else {
                pill(word.to_string(), t.soft, t.text, false)
            });
        }
        rows.push(Row::Text(Line::from(spans)));
    }
    rows
}

/// A section's opening: a hairline between blank rows, then its name and
/// count, `guests · 2`, the way an unfocused card names itself.
fn section(rows: &mut Vec<Row>, name: &str, count: usize) {
    let t = theme::active();
    rows.extend([Row::Blank, Row::Rule, Row::Blank]);
    rows.push(Row::Text(Line::from(vec![
        Span::styled(name.to_string(), Style::default().fg(t.text_muted)),
        Span::styled(
            format!(" {} ", glyphs::SEPARATOR.get()),
            Style::default().fg(t.text_faint),
        ),
        Span::styled(count.to_string(), Style::default().fg(t.text_muted)),
    ])));
}

/// `10:00 to 11:00` on the day, `all day` for an all-day event.
fn clock_range(part: DayPart) -> String {
    match part {
        DayPart::AllDay => "all day".to_string(),
        DayPart::Timed {
            start,
            end,
            past_midnight,
            ..
        } => {
            let until = if past_midnight {
                "24:00".to_string()
            } else {
                end.format("%H:%M").to_string()
            };
            format!("{} to {until}", start.format("%H:%M"))
        }
    }
}

/// `10:30 to 12:00`, two instants read in `zone`.
fn instant_range(start: DateTime<Utc>, end: DateTime<Utc>, zone: Tz) -> String {
    format!(
        "{} to {}",
        start.with_timezone(&zone).format("%H:%M"),
        end.with_timezone(&zone).format("%H:%M")
    )
}

/// A timed event's start and end, `None` for an all-day one.
fn span(event: &CalendarEvent) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let CalendarEventTime::Timed { start, end, .. } = &event.time else {
        return None;
    };
    let instant = |raw: &str| {
        DateTime::parse_from_rfc3339(raw)
            .ok()
            .map(|i| i.with_timezone(&Utc))
    };
    Some((instant(start)?, instant(end)?))
}

/// The events the view shows whose time crosses `event`'s, in the view's
/// order: timed ones only, a cancelled one taking no time.
fn overlapping<'a>(app: &'a App, event: &CalendarEvent) -> Vec<&'a CalendarEvent> {
    let cv = &app.calendar_view;
    let Some((start, end)) = span(event) else {
        return Vec::new();
    };
    let mut seen: Vec<usize> = Vec::new();
    for entry in &cv.entries {
        if !seen.contains(&entry.event) {
            seen.push(entry.event);
        }
    }
    seen.into_iter()
        .filter_map(|index| cv.events.get(index))
        .filter(|other| !std::ptr::eq(*other, event) && !other.cancelled)
        .filter(|other| span(other).is_some_and(|(s, e)| s < end && start < e))
        .collect()
}

/// My answer in the event card's title when I am a guest.
fn own_answer(event: &CalendarEvent) -> Option<&'static str> {
    if event.is_organizer {
        return None;
    }
    match event.own_response.as_str() {
        "accepted" => Some("yes"),
        "tentative" => Some("maybe"),
        "declined" => Some("no"),
        "needs-action" => Some("to answer"),
        _ => None,
    }
}

/// A guest's answer in words.
fn guest_answer(status: &str) -> &'static str {
    match status {
        "accepted" => "yes",
        "tentative" => "maybe",
        "declined" => "no",
        _ => "no answer",
    }
}

/// Whether `V` has an answer to give, the respond overlay's own rule
/// (`App::open_rsvp_overlay_for`).
fn answerable(event: &CalendarEvent) -> bool {
    !event.cancelled
        && !event.is_organizer
        && event.own_response != "organizer"
        && (event.own_response != "none" || event.id.starts_with(IMIP_EVENT_PREFIX))
}
