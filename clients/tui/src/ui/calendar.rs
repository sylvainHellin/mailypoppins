//! Calendar view rendering (#0034, PERSO-200): the events of every account in
//! three layouts on calcure's model (D10).
//!
//! - The agenda lists the days that have events, each event under every day
//!   it covers, all-day rows first, with its `account/calendar` tag.
//! - The day and week grids share one slot grid (PERSO-429): an hour
//!   gutter, a header row, an all-day band, then a row a half hour from
//!   08:00, each timed event a block tinted by its calendar's colour, the
//!   overlapping ones in lanes side by side. Today's column is the wider one
//!   and carries the orange now line; tentative, declined and cancelled
//!   events draw apart. A pane too narrow for seven columns shows the day
//!   grid of the day under the cursor instead.
//!
//! The pane holding the cursor is the focused card. Beside the agenda and the
//! day grid sits the event card, which the `Enter` overlay shows too. On the
//! wide tier a left column opens with the mini-month of the anchor's month,
//! the calendars card and the event card of the event under the cursor
//! (`cards`), which stands in for the strip under a grid, and the week card
//! counts the week's events in its title. Everything here reads
//! `App::calendar_view` and draws; the model, the days and the cursor are
//! `app::calendar`'s.

mod cards;

use chrono::{Datelike, NaiveDate, Timelike};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Padding, Paragraph, Wrap};
use ratatui::Frame;

use mp_client::format::{
    calendar_names, calendar_tag, cancelled_instances_line, online_meeting_line, response_mark,
    series_line, time_span, CalendarNames,
};

use super::super::app::{
    day_part, width_tier, App, CalendarEvent, CalendarEventTime, CalendarLayout, CalendarsOverlay,
    DayPart, Overlay, Tier, Tz,
};
use super::super::{glyphs, theme};
use super::util::{display_width, truncate};
use super::widgets::{card, card_titled, focus_style, modal_stack_areas, render_modal_shell};

/// Below this content width the agenda drops its event card.
const DETAIL_MIN_WIDTH: u16 = 56;

/// Below this content width the day grid drops its event card.
const DAY_DETAIL_MIN_WIDTH: u16 = 100;

/// Width of the agenda's time column (`HH:MM-HH:MM`, `all day`).
const TIME_WIDTH: usize = 11;

/// The all-day band's most rows, the last one saying how many more there are.
const BAND_ROWS: usize = 3;

/// Render the whole Calendar view into `area`, the narrow tier's single
/// card: the agenda beside its event card, the day grid beside it when
/// there is room, and otherwise a grid with the event under the cursor in a
/// strip below it, as on the wider tiers, down to the agenda's own minimum.
pub(super) fn render_calendar(app: &App, frame: &mut Frame, area: Rect) {
    match app.calendar_view.layout {
        CalendarLayout::Agenda if area.width >= DETAIL_MIN_WIDTH => {
            let cols = split(area, 45);
            render_agenda(app, frame, cols[0]);
            render_detail(app, frame, cols[1]);
        }
        CalendarLayout::Agenda => render_agenda(app, frame, area),
        CalendarLayout::Day if area.width >= DAY_DETAIL_MIN_WIDTH => {
            let cols = split(area, 60);
            render_day(app, frame, cols[0], None);
            render_detail(app, frame, cols[1]);
        }
        CalendarLayout::Day | CalendarLayout::Week if area.width >= DETAIL_MIN_WIDTH => {
            render_grid_and_strip(app, frame, area);
        }
        CalendarLayout::Day => render_day(app, frame, area, None),
        CalendarLayout::Week => render_week(app, frame, area),
    }
}

/// Rows of the strip under a grid on the wide tier: one line in a border.
const SELECTED_STRIP_HEIGHT: u16 = 3;

/// Width of the wide tier's left column, the mini-month's.
const LEFT_COLUMN_WIDTH: u16 = 24;

/// Medium- and wide-tier entry point: the agenda owns the left column and
/// the event card the right one, the way the Mail list and preview do; a
/// grid spans both, with the event under the cursor in a strip below it.
/// On the wide tier a 24-cell column with the mini-month, the calendars
/// card and the event card comes first, in every layout (`cards`); the
/// rest of the view splits as on the medium tier, and a grid takes its
/// whole height, the event card standing in for the strip.
pub(super) fn render_calendar_split(
    app: &App,
    frame: &mut Frame,
    list_area: Rect,
    detail_area: Rect,
) {
    let wide = width_tier(app.terminal_width) == Tier::Wide;
    let (list_area, detail_area) = if wide {
        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(LEFT_COLUMN_WIDTH), Constraint::Min(0)])
            .spacing(1)
            .split(list_area.union(detail_area));
        cards::render_left_column(app, frame, columns[0]);
        let rest = split(columns[1], 35);
        (rest[0], rest[1])
    } else {
        (list_area, detail_area)
    };
    if app.calendar_view.layout == CalendarLayout::Agenda {
        render_agenda(app, frame, list_area);
        render_detail(app, frame, detail_area);
        return;
    }
    let area = list_area.union(detail_area);
    if wide {
        render_layout_grid(app, frame, area);
    } else {
        render_grid_and_strip(app, frame, area);
    }
}

/// The day or week grid over `area`, with the event under the cursor in a
/// one-line strip below it.
fn render_grid_and_strip(app: &App, frame: &mut Frame, area: Rect) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(0),
            Constraint::Length(SELECTED_STRIP_HEIGHT),
        ])
        .spacing(1)
        .split(area);
    render_layout_grid(app, frame, rows[0]);
    render_selected_strip(app, frame, rows[1]);
}

/// The day or week grid of the layout over `area`.
fn render_layout_grid(app: &App, frame: &mut Frame, area: Rect) {
    if app.calendar_view.layout == CalendarLayout::Day {
        render_day(app, frame, area, None);
    } else {
        render_week(app, frame, area);
    }
}

fn split(area: Rect, left_percent: u16) -> std::rc::Rc<[Rect]> {
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(left_percent),
            Constraint::Percentage(100 - left_percent),
        ])
        .spacing(1)
        .split(area)
}

// ---------------------------------------------------------------------------
// The pane every layout draws in
// ---------------------------------------------------------------------------

/// The re-login line for the accounts whose server calendar lacks the scope
/// (PERSO-200), the daemon's own sentence for one account.
fn scope_banner(app: &App) -> Option<String> {
    let missing = app.calendar_scope_missing();
    match missing.as_slice() {
        [] => None,
        [one] => Some(format!(
            "{} {one}: calendar needs a re-login ({})",
            glyphs::WARNING.get(),
            mp_core::mp_command::here(&["config", "oauth2-login", "-A", one])
        )),
        many => Some(format!(
            "{} {}: calendar needs a re-login ({} <name>)",
            glyphs::WARNING.get(),
            many.join(", "),
            mp_core::mp_command::here(&["config", "oauth2-login", "-A"])
        )),
    }
}

/// Draw the pane holding the cursor as the focused card, `name` in its pill
/// and `days` after it in muted text while both fit the top border, the
/// re-login banner on its first row and the jump-to-date prompt on its last,
/// and answer the area left between. The event card and the strip beside it
/// stay unfocused.
fn pane(app: &App, frame: &mut Frame, area: Rect, name: &str, days: &str) -> Rect {
    // The title `card_titled` draws: the two corners, ` ( name ) ` and
    // `days ` after it; `days` is left out when it would not fit whole.
    let title_width = 2 + display_width(name) + 6 + display_width(days) + 1;
    let after = if days.is_empty() || title_width > area.width as usize {
        Vec::new()
    } else {
        vec![Span::styled(
            days.to_string(),
            Style::default().fg(theme::active().text_muted),
        )]
    };
    let block = card_titled(name, after, true, None);
    let mut inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 {
        return inner;
    }
    if let Some(banner) = scope_banner(app) {
        frame.render_widget(
            Paragraph::new(Span::styled(
                truncate(&banner, inner.width as usize),
                Style::default().fg(theme::active().warning),
            )),
            Rect { height: 1, ..inner },
        );
        inner.y += 1;
        inner.height -= 1;
    }
    if let Some(input) = &app.jump_date_input {
        if inner.height > 0 {
            let prompt = format!(
                "Jump to date: {input}{}  (Enter go, Esc cancel)",
                glyphs::INPUT_CARET.get()
            );
            frame.render_widget(
                Paragraph::new(Span::styled(
                    truncate(&prompt, inner.width as usize),
                    Style::default().fg(theme::active().accent),
                )),
                Rect {
                    y: inner.bottom() - 1,
                    height: 1,
                    ..inner
                },
            );
            inner.height -= 1;
        }
    }
    inner
}

/// A muted one-paragraph message filling `area`.
fn message(frame: &mut Frame, area: Rect, text: &str) {
    frame.render_widget(
        Paragraph::new(Span::styled(
            text.to_string(),
            Style::default().fg(theme::active().text_muted),
        ))
        .wrap(Wrap { trim: true }),
        area,
    );
}

/// What an empty or failed view says instead of its events, or `None`.
fn placeholder(app: &App, first: NaiveDate, last: NaiveDate) -> Option<String> {
    let cv = &app.calendar_view;
    if let Some(error) = &cv.error {
        return Some(format!("The daemon did not answer the calendar: {error}"));
    }
    if cv.entries.is_empty() {
        let span = if first == last {
            format!("on {}", first.format("%a %Y-%m-%d"))
        } else {
            format!("from {first} to {last}")
        };
        return Some(format!(
            "No events {span}. h/l move, t today, gt jump to a date, c calendars."
        ));
    }
    None
}

/// The cursor-row highlight, matching the Mail list convention (#TKT-0048).
fn cursor_style() -> Style {
    Style::default()
        .bg(theme::active().surface)
        .fg(theme::active().selection)
        .add_modifier(Modifier::BOLD)
}

/// An event's text style: struck through and muted once cancelled, muted
/// once declined, in italics while tentative.
fn event_style(event: &CalendarEvent) -> Style {
    let t = theme::active();
    match EventState::of(event) {
        EventState::Cancelled => Style::default()
            .fg(t.text_muted)
            .add_modifier(Modifier::CROSSED_OUT),
        EventState::Declined => Style::default().fg(t.text_muted),
        EventState::Tentative => Style::default().fg(t.text).add_modifier(Modifier::ITALIC),
        EventState::Plain => Style::default().fg(t.text),
    }
}

fn title_of(event: &CalendarEvent) -> String {
    if event.summary.trim().is_empty() {
        event
            .source
            .as_ref()
            .map(|source| source.subject.clone())
            .unwrap_or_else(|| "(no title)".to_string())
    } else {
        event.summary.clone()
    }
}

/// A day's heading: `Mon 2026-07-06`, marked when it is today.
fn day_heading(day: NaiveDate, today: NaiveDate) -> String {
    let mut heading = day.format("%a %Y-%m-%d").to_string();
    if day == today {
        heading.push_str("  (today)");
    }
    heading
}

/// A date of a card title, lower case: `4`, `4 aug` with `month`, then the
/// year when it is not `today`'s.
fn title_date(day: NaiveDate, today: NaiveDate, month: bool) -> String {
    let mut text = day.day().to_string();
    if month {
        text.push(' ');
        text.push_str(&day.format("%b").to_string().to_lowercase());
    }
    if day.year() != today.year() {
        text.push_str(&format!(" {}", day.year()));
    }
    text
}

/// The days a card shows, after its pill: `3 to 9 aug`, the first month
/// named only when the range crosses one, `31 aug to 6 sep`; one day reads
/// `tue 4 aug`, marked `· today` when it is.
fn title_days(first: NaiveDate, last: NaiveDate, today: NaiveDate) -> String {
    if first == last {
        let weekday = first.format("%a").to_string().to_lowercase();
        let mut text = format!("{weekday} {}", title_date(first, today, true));
        if first == today {
            text.push_str(&format!(" {} today", glyphs::SEPARATOR.get()));
        }
        return text;
    }
    let crosses = (first.year(), first.month()) != (last.year(), last.month());
    let start = if first.year() == last.year() {
        // The year, if any, goes once, after the last day.
        title_date(first, first, crosses)
    } else {
        title_date(first, today, true)
    };
    format!("{start} to {}", title_date(last, today, true))
}

/// Write `text` at (`x`, `y`) clipped to `width` cells, then fill the rest
/// of the width with `style`.
fn put(frame: &mut Frame, x: u16, y: u16, width: u16, text: &str, style: Style) {
    if width == 0 {
        return;
    }
    let buf = frame.buffer_mut();
    buf.set_style(Rect::new(x, y, width, 1), style);
    buf.set_stringn(x, y, truncate(text, width as usize), width as usize, style);
}

// ---------------------------------------------------------------------------
// The agenda
// ---------------------------------------------------------------------------

fn render_agenda(app: &App, frame: &mut Frame, area: Rect) {
    let cv = &app.calendar_view;
    let (first, last) = cv.layout.days(cv.anchor);
    let days = title_days(first, last, cv.today);
    let inner = pane(app, frame, area, "agenda", &days);
    if inner.height == 0 {
        return;
    }
    if let Some(text) = placeholder(app, first, last) {
        return message(frame, inner, &text);
    }
    let names = calendar_names(&cv.calendars);
    let width = inner.width as usize;
    // Every row, and which one the cursor is on.
    let mut lines: Vec<Line> = Vec::new();
    let mut cursor_line = 0usize;
    let mut previous: Option<NaiveDate> = None;
    for (index, entry) in cv.entries.iter().enumerate() {
        if previous != Some(entry.day) {
            if previous.is_some() {
                lines.push(Line::from(""));
            }
            let style = if entry.day == cv.today {
                Style::default()
                    .fg(theme::active().accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(theme::active().heading)
                    .add_modifier(Modifier::BOLD)
            };
            lines.push(Line::from(Span::styled(
                day_heading(entry.day, cv.today),
                style,
            )));
            previous = Some(entry.day);
        }
        let Some(event) = cv.events.get(entry.event) else {
            continue;
        };
        let time = day_part(event, entry.day, cv.zone)
            .map(|part| part.label())
            .unwrap_or_default();
        let selected = index == cv.list_index;
        lines.extend(agenda_lines(event, &time, &names, width, selected));
        if selected {
            cursor_line = lines.len() - 1;
        }
    }
    // Keep the cursor row in view, with its day's heading when it fits.
    let height = inner.height as usize;
    let offset = (cursor_line + 1).saturating_sub(height);
    frame.render_widget(
        Paragraph::new(lines.into_iter().skip(offset).collect::<Vec<_>>())
            .style(Style::default().bg(theme::active().bg)),
        inner,
    );
}

/// One event's agenda row: its time, its own-response mark and its title,
/// then its `account/calendar` tag and its place on the same line when the
/// pane is wide enough, else on a second line under the title. The cursor's
/// rows open with the orange bar.
fn agenda_lines(
    event: &CalendarEvent,
    time: &str,
    names: &CalendarNames,
    width: usize,
    selected: bool,
) -> Vec<Line<'static>> {
    let mut title = title_of(event);
    match EventState::of(event) {
        EventState::Cancelled => title.push_str(" (cancelled)"),
        EventState::Declined => title.push_str(" (declined)"),
        _ => {}
    }
    let mut detail = format!("[{}]", calendar_tag(event, names));
    if let Some(location) = event.location.as_deref().filter(|l| !l.trim().is_empty()) {
        detail.push_str(&format!("  @ {location}"));
    }
    // The bar's cell, then the rest of the lead.
    let lead = format!(
        " {time:<TIME_WIDTH$} {} ",
        response_mark(&event.own_response)
    );
    let room = width.saturating_sub(1 + display_width(&lead));
    let style = if selected {
        cursor_style()
    } else {
        event_style(event)
    };
    let faint = if selected {
        cursor_style()
    } else {
        Style::default().fg(theme::active().text_faint)
    };
    let bar = || {
        if selected {
            Span::styled(
                glyphs::CURSOR_BAR.get(),
                cursor_style().fg(theme::active().signal),
            )
        } else {
            Span::raw(" ")
        }
    };
    let one_line = display_width(&title) + 2 + display_width(&detail) <= room;
    if one_line {
        let pad = room - display_width(&title) - display_width(&detail);
        return vec![Line::from(vec![
            bar(),
            Span::styled(lead, style),
            Span::styled(title, style),
            Span::styled(" ".repeat(pad), style),
            Span::styled(detail, faint),
        ])];
    }
    let indent = " ".repeat(display_width(&lead));
    let detail = truncate(&detail, room);
    let pad = room.saturating_sub(display_width(&detail));
    let title = truncate(&title, room);
    let title_pad = room.saturating_sub(display_width(&title));
    vec![
        Line::from(vec![
            bar(),
            Span::styled(lead, style),
            Span::styled(title, style),
            Span::styled(" ".repeat(title_pad), style),
        ]),
        Line::from(vec![
            bar(),
            Span::styled(indent, style),
            Span::styled(detail, faint),
            Span::styled(" ".repeat(pad), style),
        ]),
    ]
}

// ---------------------------------------------------------------------------
// The slot grid the day and the week share
// ---------------------------------------------------------------------------

/// The hour gutter left of the grid: `HH:MM`.
const HOUR_GUTTER: u16 = 5;

/// Minutes a grid row covers.
const SLOT_MINUTES: u32 = 30;

/// The rows of a whole day.
const SLOTS_PER_DAY: u32 = 24 * 60 / SLOT_MINUTES;

/// The first row shown when the cursor's event does not need another: 08:00.
const DAY_START_SLOT: u32 = 8 * 60 / SLOT_MINUTES;

/// Today's share of the day columns' cells, in parts of `TODAY_SHARE.1`:
/// 35 of the 144 a 160-column terminal leaves them, two lanes of 17.
const TODAY_SHARE: (u32, u32) = (35, 144);

/// The narrowest day column: a bar and an `HH:MM` with room to spare.
const COLUMN_MIN: u16 = 9;

/// The cells of a timed event's block that are not its title: the bar.
const BAR_WIDTH: u16 = 1;

/// The state an event's block shows apart from its tint.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EventState {
    Plain,
    Tentative,
    Declined,
    Cancelled,
}

impl EventState {
    fn of(event: &CalendarEvent) -> Self {
        if event.cancelled {
            Self::Cancelled
        } else if event.own_response == "declined" {
            Self::Declined
        } else if event.own_response == "tentative" || event.show_as == "tentative" {
            Self::Tentative
        } else {
            Self::Plain
        }
    }

    /// Cancelled and declined events draw on the ground, their text muted.
    fn quiet(self) -> bool {
        matches!(self, Self::Declined | Self::Cancelled)
    }

    /// The word the block's last row adds after the time.
    fn note(self) -> &'static str {
        match self {
            Self::Plain => "",
            Self::Tentative => "maybe",
            Self::Declined => "declined",
            Self::Cancelled => "cancelled",
        }
    }
}

/// The calendar's own colour, the accent for one without.
fn calendar_colour(app: &App, event: &CalendarEvent) -> Color {
    app.calendar_view
        .calendars
        .iter()
        .find(|c| c.account == event.account && c.id == event.calendar)
        .and_then(|c| c.color.as_deref())
        .and_then(parse_hex)
        .unwrap_or(theme::active().accent)
}

pub(super) fn parse_hex(raw: &str) -> Option<Color> {
    let hex = raw.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok();
    Some(Color::Rgb(byte(0)?, byte(2)?, byte(4)?))
}

/// A block's fill: a fifth of its calendar's colour over the ground, or the
/// soft fill where either is not a true colour.
fn tint(colour: Color) -> Color {
    let t = theme::active();
    match (colour, t.bg) {
        (Color::Rgb(r, g, b), Color::Rgb(br, bg, bb)) => {
            let mix = |c: u8, ground: u8| ((u16::from(c) + 4 * u16::from(ground)) / 5) as u8;
            Color::Rgb(mix(r, br), mix(g, bg), mix(b, bb))
        }
        _ => t.soft,
    }
}

/// The width of each of `count` day columns in a grid `width` cells wide:
/// the gutter and a separator before each column come off first; today's
/// column takes its share and the remainder, the others split the rest.
fn column_widths(width: u16, count: usize, today: Option<usize>) -> Vec<u16> {
    let count16 = count as u16;
    let avail = width.saturating_sub(HOUR_GUTTER + count16);
    match today {
        Some(today) if count > 1 => {
            let share = u32::from(avail) * TODAY_SHARE.0 / TODAY_SHARE.1;
            let other = (avail - share as u16) / (count16 - 1);
            let mut widths = vec![other; count];
            widths[today] = avail - other * (count16 - 1);
            widths
        }
        _ => {
            let base = avail / count16.max(1);
            let spare = avail % count16.max(1);
            (0..count16).map(|i| base + u16::from(i < spare)).collect()
        }
    }
}

/// Below this pane width the week grid falls back to the day grid: the
/// card's frame and padding, the gutter, seven separators and the cells
/// that leave the six other days `COLUMN_MIN` each beside today's share
/// (88 in all).
const WEEK_MIN_WIDTH: u16 = 4
    + HOUR_GUTTER
    + 7
    + (6 * COLUMN_MIN as u32 * TODAY_SHARE.1).div_ceil(TODAY_SHARE.1 - TODAY_SHARE.0) as u16;

/// A timed event's minutes on its day, from midnight: start and end.
fn minutes(part: &DayPart) -> Option<(u32, u32)> {
    let DayPart::Timed {
        start,
        end,
        from_before,
        past_midnight,
    } = part
    else {
        return None;
    };
    let from = if *from_before {
        0
    } else {
        start.hour() * 60 + start.minute()
    };
    let to = if *past_midnight {
        24 * 60
    } else {
        end.hour() * 60 + end.minute()
    };
    Some((from, to.max(from + 1)))
}

/// One day column's events: its all-day entries and its timed ones with
/// their minutes.
struct DayColumn {
    all_day: Vec<usize>,
    timed: Vec<(usize, u32, u32)>,
}

fn day_column(app: &App, day: NaiveDate) -> DayColumn {
    let cv = &app.calendar_view;
    let mut column = DayColumn {
        all_day: Vec::new(),
        timed: Vec::new(),
    };
    for (i, entry) in cv.entries.iter().enumerate() {
        if entry.day != day {
            continue;
        }
        match cv
            .events
            .get(entry.event)
            .and_then(|event| day_part(event, day, cv.zone))
        {
            Some(DayPart::AllDay) => column.all_day.push(i),
            Some(part) => {
                if let Some((from, to)) = minutes(&part) {
                    column.timed.push((i, from, to));
                }
            }
            None => {}
        }
    }
    column
}

/// The first row shown: 08:00, moved so the cursor's event shows, and up so
/// the rows end at midnight when they would run past it.
fn first_slot(columns: &[DayColumn], selected: usize, rows: u32) -> u32 {
    let mut first = DAY_START_SLOT.min(SLOTS_PER_DAY.saturating_sub(rows));
    let span = columns
        .iter()
        .flat_map(|column| &column.timed)
        .find(|(entry, ..)| *entry == selected);
    if let Some(&(_, from, to)) = span {
        let (top, bottom) = (from / SLOT_MINUTES, to.div_ceil(SLOT_MINUTES));
        if top < first {
            first = top / 2 * 2;
        } else if bottom > first + rows {
            first = bottom.saturating_sub(rows).min(top) / 2 * 2;
        }
    }
    first
}

/// The day and week grids: `days` side by side under a header row and an
/// all-day band, then one row a half hour from `first_slot`, today's column
/// wider and crossed by the now line. `area` is the card, `inner` its
/// content.
fn render_grid(app: &App, frame: &mut Frame, area: Rect, inner: Rect, days: &[NaiveDate]) {
    let cv = &app.calendar_view;
    let t = theme::active();
    if inner.height < 4 || inner.width < HOUR_GUTTER + days.len() as u16 * 2 {
        return;
    }
    let today = days.iter().position(|day| *day == cv.today);
    let widths = column_widths(inner.width, days.len(), today);
    let xs: Vec<u16> = (0..days.len())
        .map(|i| inner.x + HOUR_GUTTER + 1 + widths[..i].iter().sum::<u16>() + i as u16)
        .collect();
    let columns: Vec<DayColumn> = days.iter().map(|day| day_column(app, *day)).collect();
    let faint = Style::default().fg(t.text_faint);
    let border = Style::default().fg(t.border);

    // The header: the day names, today in orange.
    let header = inner.y;
    for (i, day) in days.iter().enumerate() {
        let label = format!("{} {}", day.format("%a"), day.day());
        let (x, room) = (xs[i] + 1, widths[i].saturating_sub(1));
        if Some(i) == today {
            let orange = Style::default().fg(t.signal);
            put(
                frame,
                x,
                header,
                room,
                &label,
                orange.add_modifier(Modifier::BOLD),
            );
            let used = display_width(&label) as u16;
            put(
                frame,
                x + used,
                header,
                room.saturating_sub(used),
                " today",
                orange,
            );
        } else {
            let colour = if day.weekday().number_from_monday() <= 5 {
                t.text_muted
            } else {
                t.text_faint
            };
            put(frame, x, header, room, &label, Style::default().fg(colour));
        }
    }

    // The all-day band, as deep as the busiest day's all-day events.
    let band = columns
        .iter()
        .map(|column| band_rows(column.all_day.len()))
        .max()
        .unwrap_or(0)
        .max(1) as u16;
    let band = band.min(inner.height.saturating_sub(3));
    put(frame, inner.x, header + 1, HOUR_GUTTER, "all", faint);
    for (i, column) in columns.iter().enumerate() {
        let shown = band_rows(column.all_day.len()).min(band as usize);
        for (row, &entry) in column.all_day.iter().take(shown).enumerate() {
            let y = header + 1 + row as u16;
            if column.all_day.len() > shown && row + 1 == shown {
                let more = format!("+{} more", column.all_day.len() - shown + 1);
                put(frame, xs[i], y, widths[i], &more, faint);
            } else {
                draw_all_day(app, frame, entry, xs[i], y, widths[i]);
            }
        }
    }

    // The ruler under the band, teed into the card's frame.
    let ruler = header + 1 + band;
    let left = area.x;
    let right = area.right() - 1;
    let frame_style = Style::default().fg(t.border_focused);
    put(
        frame,
        left + 1,
        ruler,
        right - left - 1,
        &glyphs::RULE.get().repeat((right - left - 1) as usize),
        border,
    );
    put(frame, left, ruler, 1, glyphs::JOIN_LEFT.get(), frame_style);
    put(
        frame,
        right,
        ruler,
        1,
        glyphs::JOIN_RIGHT.get(),
        frame_style,
    );
    // The day separators, crossing the ruler.
    for &x in &xs {
        for y in header..inner.bottom() {
            let glyph = if y == ruler {
                glyphs::JOIN_CROSS
            } else {
                glyphs::VERTICAL_RULE
            };
            put(frame, x - 1, y, 1, glyph.get(), border);
        }
    }

    // The hour labels.
    let grid = ruler + 1;
    let rows = u32::from(inner.bottom().saturating_sub(grid));
    if rows == 0 {
        return;
    }
    let first = first_slot(&columns, cv.list_index, rows);
    for row in 0..rows {
        let slot = first + row;
        if slot.is_multiple_of(2) && slot < SLOTS_PER_DAY {
            let label = format!("{:02}:00", slot * SLOT_MINUTES / 60);
            put(
                frame,
                inner.x,
                grid + row as u16,
                HOUR_GUTTER,
                &label,
                faint,
            );
        }
    }

    // The now line across today's column, under the events.
    let now = super::super::app::calendar_now().with_timezone(&cv.zone);
    if let Some(today) = today.filter(|_| now.date_naive() == cv.today) {
        let slot = (now.hour() * 60 + now.minute()) / SLOT_MINUTES;
        if (first..first + rows).contains(&slot) {
            let y = grid + (slot - first) as u16;
            let orange = Style::default().fg(t.signal);
            let clock = now.format("%H:%M").to_string();
            put(
                frame,
                inner.x,
                y,
                HOUR_GUTTER,
                &clock,
                orange.add_modifier(Modifier::BOLD),
            );
            let line = format!(
                "{}{}",
                glyphs::NOW.get(),
                glyphs::RULE
                    .get()
                    .repeat(widths[today].saturating_sub(1) as usize)
            );
            put(frame, xs[today], y, widths[today], &line, orange);
        }
    }

    // The timed events, overlapping ones in lanes side by side.
    for (i, column) in columns.iter().enumerate() {
        for &(entry, from, to) in &column.timed {
            let overlaps: Vec<&(usize, u32, u32)> = column
                .timed
                .iter()
                .filter(|(other, a, b)| *other != entry && *a < to && from < *b)
                .collect();
            let lanes = overlaps.len() as u16 + 1;
            let lane = overlaps
                .iter()
                .filter(|(other, a, _)| (*a, *other) < (from, entry))
                .count() as u16;
            let (lane, lanes) = if widths[i] / lanes > BAR_WIDTH + 1 {
                (lane, lanes)
            } else if lane == 0 {
                (0, 1)
            } else {
                continue;
            };
            let lane_w = (widths[i] - (lanes - 1)) / lanes;
            let x = xs[i] + lane * (lane_w + 1);
            let (top, bottom) = (from / SLOT_MINUTES, to.div_ceil(SLOT_MINUTES));
            if bottom <= first || top >= first + rows {
                continue;
            }
            let shown_top = top.max(first);
            let shown_bottom = bottom.min(first + rows);
            let block = Rect::new(
                x,
                grid + (shown_top - first) as u16,
                lane_w,
                (shown_bottom - shown_top).max(1) as u16,
            );
            draw_event(app, frame, entry, days[i], block, bottom > first + rows);
        }
    }

    if days.len() == 1 && columns[0].timed.is_empty() && columns[0].all_day.is_empty() {
        let text = format!("No events on {}.", days[0].format("%a %Y-%m-%d"));
        put(
            frame,
            xs[0] + 1,
            grid,
            widths[0].saturating_sub(1),
            &text,
            faint,
        );
    }
}

/// An all-day event on the band: tinted, its calendar's bar, its title.
fn draw_all_day(app: &App, frame: &mut Frame, entry: usize, x: u16, y: u16, width: u16) {
    let cv = &app.calendar_view;
    let Some(event) = cv.entries.get(entry).and_then(|e| cv.events.get(e.event)) else {
        return;
    };
    let t = theme::active();
    let selected = entry == cv.list_index;
    let state = EventState::of(event);
    let colour = calendar_colour(app, event);
    let fill = if selected {
        t.surface
    } else if state.quiet() {
        t.bg
    } else {
        tint(colour)
    };
    let bar = if selected { t.signal } else { colour };
    let mut style = event_style(event).bg(fill);
    if selected {
        style = style.add_modifier(Modifier::BOLD);
    }
    put(frame, x, y, width, "", Style::default().bg(fill));
    put(
        frame,
        x,
        y,
        1,
        bar_glyph(state),
        Style::default().fg(bar).bg(fill),
    );
    put(
        frame,
        x + 1,
        y,
        width.saturating_sub(1),
        &title_of(event),
        style,
    );
}

fn bar_glyph(state: EventState) -> &'static str {
    if state == EventState::Tentative {
        glyphs::TENTATIVE_EDGE.get()
    } else {
        glyphs::CURSOR_BAR.get()
    }
}

/// A timed event's block: its fill, the bar down its left edge, the title
/// wrapped over every row but the last, which keeps the time and the
/// state's word; `↓` in the corner when it runs on below the grid.
fn draw_event(
    app: &App,
    frame: &mut Frame,
    entry: usize,
    day: NaiveDate,
    block: Rect,
    runs_on: bool,
) {
    let cv = &app.calendar_view;
    let Some(event) = cv.entries.get(entry).and_then(|e| cv.events.get(e.event)) else {
        return;
    };
    let Some(DayPart::Timed {
        start,
        end,
        past_midnight,
        ..
    }) = day_part(event, day, cv.zone)
    else {
        return;
    };
    if block.width == 0 {
        return;
    }
    let t = theme::active();
    let selected = entry == cv.list_index;
    let state = EventState::of(event);
    let colour = calendar_colour(app, event);
    let fill = if selected {
        t.surface
    } else if state.quiet() {
        t.bg
    } else {
        tint(colour)
    };
    let ground = Style::default().bg(fill);
    let bar = if selected {
        t.signal
    } else if state.quiet() {
        t.text_faint
    } else {
        colour
    };
    for y in block.y..block.bottom() {
        put(frame, block.x, y, block.width, "", ground);
        put(frame, block.x, y, 1, bar_glyph(state), ground.fg(bar));
    }
    let room = block.width.saturating_sub(BAR_WIDTH);
    if room == 0 {
        return;
    }
    let mut title_style = event_style(event).bg(fill);
    if selected {
        title_style = title_style.add_modifier(Modifier::BOLD);
    }
    let title = if event.own_response == "needs-action" {
        format!("{}{}", glyphs::INVITE.lead(), title_of(event))
    } else {
        title_of(event)
    };
    let lines = wrap(&title, room as usize);
    let keep = (block.height.saturating_sub(1) as usize).max(1);
    let mut shown: Vec<String> = lines.iter().take(keep).cloned().collect();
    if lines.len() > keep {
        let last = shown.len() - 1;
        shown[last] = truncate(&format!("{} {}", shown[last], lines[keep]), room as usize);
    }
    let x = block.x + BAR_WIDTH;
    for (k, line) in shown.iter().enumerate() {
        put(frame, x, block.y + k as u16, room, line, title_style);
    }
    let y = block.y + shown.len() as u16;
    if y < block.bottom() {
        let from = start.format("%H:%M").to_string();
        let until = if past_midnight {
            "24:00".to_string()
        } else {
            end.format("%H:%M").to_string()
        };
        let span = format!("{from} {until}");
        let note = state.note();
        let quiet = if state.quiet() {
            t.text_faint
        } else {
            t.text_muted
        };
        let time_style = ground.fg(quiet);
        let note_style = if state.quiet() {
            ground.fg(t.text_faint)
        } else {
            ground.fg(t.text_muted).add_modifier(Modifier::ITALIC)
        };
        let fits = |text: &str| display_width(text) + 1 + display_width(note) <= room as usize;
        // The end too when it fits, then the word after the time, else
        // the word on the next row, else the time alone.
        let when = if block.width >= 13 && (note.is_empty() || fits(&span)) {
            span
        } else {
            from
        };
        put(frame, x, y, room, &when, time_style);
        let used = display_width(&when) as u16;
        if !note.is_empty() && fits(&when) {
            put(frame, x + used + 1, y, room - used - 1, note, note_style);
        } else if !note.is_empty() && y + 1 < block.bottom() {
            put(frame, x, y + 1, room, note, note_style);
        }
    }
    if runs_on {
        put(
            frame,
            block.right() - 1,
            block.bottom() - 1,
            1,
            glyphs::RUNS_ON.get(),
            ground.fg(t.text_muted).add_modifier(Modifier::BOLD),
        );
    }
}

/// `text` in lines of at most `width` cells, broken between words, a word
/// longer than a line cut with an ellipsis.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let word = truncate(word, width);
        if line.is_empty() {
            line = word;
        } else if display_width(&line) + 1 + display_width(&word) <= width {
            line.push(' ');
            line.push_str(&word);
        } else {
            lines.push(std::mem::replace(&mut line, word));
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// How many rows the all-day band takes for `count` events.
fn band_rows(count: usize) -> usize {
    count.min(BAND_ROWS)
}

/// The week's count after its days in the week card's title.
fn event_count(count: usize) -> String {
    match count {
        0 => "no events".to_string(),
        1 => "1 event".to_string(),
        n => format!("{n} events"),
    }
}

/// How many events the shown week holds: each event the grid draws counted
/// once however many days it covers, the cancelled and declined ones too,
/// as the grid shows them.
fn week_events(app: &App) -> usize {
    let mut events: Vec<usize> = app
        .calendar_view
        .entries
        .iter()
        .map(|entry| entry.event)
        .collect();
    events.sort_unstable();
    events.dedup();
    events.len()
}

// ---------------------------------------------------------------------------
// The day grid
// ---------------------------------------------------------------------------

/// The day grid of the anchor day under a `day` pill, or of `day` under the
/// pill `name` when the week grid falls back to it.
fn render_day(app: &App, frame: &mut Frame, area: Rect, fallback: Option<(NaiveDate, String)>) {
    let cv = &app.calendar_view;
    let (day, name) = fallback.unwrap_or_else(|| (cv.anchor, "day".to_string()));
    let days = title_days(day, day, cv.today);
    let inner = pane(app, frame, area, &name, &days);
    if inner.height == 0 {
        return;
    }
    if let Some(error) = &cv.error {
        return message(
            frame,
            inner,
            &format!("The daemon did not answer the calendar: {error}"),
        );
    }
    render_grid(app, frame, area, inner, &[day]);
}

// ---------------------------------------------------------------------------
// The week grid
// ---------------------------------------------------------------------------

fn render_week(app: &App, frame: &mut Frame, area: Rect) {
    let cv = &app.calendar_view;
    let (monday, sunday) = cv.layout.days(cv.anchor);
    let week = monday.iso_week().week();
    if area.width < WEEK_MIN_WIDTH {
        // Seven columns do not fit: the day grid of the day under the cursor.
        let day = app
            .selected_calendar_entry()
            .map(|entry| entry.day)
            .unwrap_or(cv.anchor);
        return render_day(app, frame, area, Some((day, format!("week {week}"))));
    }
    let mut days = title_days(monday, sunday, cv.today);
    if cv.error.is_none() {
        // A week the daemon did not answer has no count to give.
        days.push_str(&format!(
            " {} {}",
            glyphs::SEPARATOR.get(),
            event_count(week_events(app))
        ));
    }
    let inner = pane(app, frame, area, &format!("week {week}"), &days);
    if inner.height == 0 {
        return;
    }
    if let Some(error) = &cv.error {
        return message(
            frame,
            inner,
            &format!("The daemon did not answer the calendar: {error}"),
        );
    }
    let days: Vec<NaiveDate> = monday.iter_days().take(7).collect();
    render_grid(app, frame, area, inner, &days);
}

/// The colour of an own-response mark: yes, maybe, no, not yet.
fn mark_colour(own_response: &str) -> Color {
    let t = theme::active();
    match own_response {
        "accepted" => t.success,
        "tentative" => t.warning,
        "declined" => t.error,
        _ => t.accent,
    }
}

/// The strip under a grid on the wide tier, a small card: the event under
/// the cursor in one line, `Enter for the card` at its right end.
fn render_selected_strip(app: &App, frame: &mut Frame, area: Rect) {
    if area.height == 0 || area.width < 4 {
        return;
    }
    // A small card: one line, no padding rows, so it fits its three rows.
    let block = card("Event", false, None).padding(Padding::horizontal(1));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let cv = &app.calendar_view;
    let (Some(entry), Some(event)) = (app.selected_calendar_entry(), app.selected_event()) else {
        return message(frame, inner, "No event selected");
    };
    let t = theme::active();
    let time = day_part(event, entry.day, cv.zone)
        .map(|part| part.label())
        .unwrap_or_default();
    let width = inner.width as usize;
    let hint = [
        Span::styled(
            "Enter",
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" for the card", Style::default().fg(t.text_faint)),
    ];
    let lead = vec![
        Span::styled(
            glyphs::CURSOR_BAR.get(),
            Style::default().fg(calendar_colour(app, event)),
        ),
        Span::styled(
            format!("{} {}  ", entry.day.format("%a"), entry.day.day()),
            Style::default().fg(t.text),
        ),
        Span::styled(format!("{time}  "), Style::default().fg(t.text_muted)),
        Span::styled(
            format!("{}  ", response_mark(&event.own_response)),
            Style::default()
                .fg(mark_colour(&event.own_response))
                .add_modifier(Modifier::BOLD),
        ),
    ];
    let lead_w: usize = lead.iter().map(|s| display_width(&s.content)).sum();
    let hint_w: usize = hint.iter().map(|s| display_width(&s.content)).sum();
    let with_hint = width >= lead_w + 12 + hint_w;
    let room = width.saturating_sub(lead_w + if with_hint { hint_w + 2 } else { 0 });
    let title = truncate(&title_of(event), room);
    let pad = room.saturating_sub(display_width(&title)) + if with_hint { 2 } else { 0 };
    let mut spans = lead;
    spans.push(Span::styled(
        title,
        event_style(event).add_modifier(Modifier::BOLD),
    ));
    if with_hint {
        spans.push(Span::raw(" ".repeat(pad)));
        spans.extend(hint);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), inner);
}

// ---------------------------------------------------------------------------
// The event card
// ---------------------------------------------------------------------------

/// The card beside the agenda and the day grid.
fn render_detail(app: &App, frame: &mut Frame, area: Rect) {
    let block = card("Event", false, None);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let Some(event) = app.selected_event() else {
        return message(frame, inner, "Select an event to see its details.");
    };
    let names = calendar_names(&app.calendar_view.calendars);
    frame.render_widget(
        Paragraph::new(event_lines(event, app.calendar_view.zone, &names, None))
            .wrap(Wrap { trim: false })
            .style(Style::default().bg(theme::active().bg)),
        inner,
    );
}

/// The `Enter` overlay: the same card, scrollable, with its keys. The scroll
/// is clamped here, where the rows the wrapped lines take are known, so the
/// last line stops on the area's bottom row and `k` moves the view at once
/// however often `j` was pressed past it (PERSO-270), the help overlay's
/// pattern.
pub(super) fn render_event_card(app: &mut App, frame: &mut Frame, area: Rect) {
    let Overlay::EventCard(card) = &app.overlay else {
        return;
    };
    let names = calendar_names(&app.calendar_view.calendars);
    // The proposal `p` takes is marked when there is more than one to pick.
    let chosen = (card.proposals().len() > 1).then_some(card.proposal);
    let lines = event_lines(&card.event, app.calendar_view.zone, &names, chosen);
    let keys = card
        .key_hints()
        .iter()
        .map(|(keys, label)| format!("{keys} {label}"))
        .collect::<Vec<_>>()
        .join(&format!(" {} ", glyphs::SEPARATOR.get()));
    let width = area.width.saturating_sub(8).clamp(40, 96);
    // The card's lines, the border and the footer, up to the frame.
    let height = (lines.len() as u16 + 4).min(area.height.saturating_sub(4));
    let Some((_, inner)) = render_modal_shell(frame, area, width, height) else {
        return;
    };
    let stack = modal_stack_areas(inner, 0, 1);
    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let rows = u16::try_from(paragraph.line_count(stack.content.width)).unwrap_or(u16::MAX);
    let max_scroll = rows.saturating_sub(stack.content.height);
    let Overlay::EventCard(card) = &mut app.overlay else {
        return;
    };
    card.scroll = card.scroll.min(max_scroll);
    frame.render_widget(paragraph.scroll((card.scroll, 0)), stack.content);
    if let Some(footer) = stack.footer {
        let keys = format!("  {keys}");
        frame.render_widget(
            Paragraph::new(Span::styled(
                keys,
                Style::default().fg(theme::active().text_muted),
            )),
            footer,
        );
    }
}

/// When an event happens, read in `zone`: `Tue 2026-07-07 09:00-10:00`, or
/// its two ends when it spans days, or its dates when it is all-day.
fn when(event: &CalendarEvent, zone: Tz) -> String {
    let date = |raw: &str| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok();
    match &event.time {
        CalendarEventTime::AllDay { start, end } => {
            let (Some(first), Some(end)) = (date(start), date(end)) else {
                return format!("{start} to {end}, all day");
            };
            let last = end.pred_opt().filter(|last| *last > first).unwrap_or(first);
            if last == first {
                format!("{}, all day", first.format("%a %Y-%m-%d"))
            } else {
                format!(
                    "{} to {}, all day",
                    first.format("%a %Y-%m-%d"),
                    last.format("%a %Y-%m-%d")
                )
            }
        }
        CalendarEventTime::Timed { start, end, .. } => time_span(start, end, &zone),
    }
}

fn person(name: Option<&str>, email: &str) -> String {
    match name.filter(|name| !name.trim().is_empty()) {
        Some(name) => format!("{name} <{email}>"),
        None => email.to_string(),
    }
}

fn status_style(status: &str) -> Style {
    let theme = theme::active();
    match status {
        "accepted" => Style::default().fg(theme.success),
        "declined" => Style::default().fg(theme.error),
        "tentative" => Style::default().fg(theme.warning),
        _ => Style::default().fg(theme.text_muted),
    }
}

/// The card's lines: the title, then when, where, the calendar, the
/// organizer, the attendees with their answers and proposed times, the
/// user's own answer, whether new times may be proposed, the series, the
/// online meeting, the links, the invitation mail, and the body. `chosen`
/// marks the proposal `p` takes, counted among the proposals.
pub(super) fn event_lines(
    event: &CalendarEvent,
    zone: Tz,
    names: &CalendarNames,
    chosen: Option<usize>,
) -> Vec<Line<'static>> {
    let theme = theme::active();
    let label = Style::default().fg(theme.text_muted);
    let value = Style::default().fg(theme.text);
    let mut title = vec![Span::styled(
        title_of(event),
        Style::default()
            .fg(theme.accent)
            .add_modifier(Modifier::BOLD),
    )];
    if event.cancelled {
        title.push(Span::styled(
            "  cancelled by the organizer",
            Style::default().fg(theme.error),
        ));
    }
    let mut lines = vec![Line::from(title), Line::from("")];
    let field = |lines: &mut Vec<Line<'static>>, name: &str, text: String, style: Style| {
        lines.push(Line::from(vec![
            Span::styled(format!("{name:<11} "), label),
            Span::styled(text, style),
        ]));
    };
    field(&mut lines, "When", when(event, zone), value);
    if let Some(location) = event.location.as_deref().filter(|l| !l.trim().is_empty()) {
        field(&mut lines, "Where", location.to_string(), value);
    }
    field(&mut lines, "Calendar", calendar_tag(event, names), value);
    if let Some(organizer) = &event.organizer {
        field(
            &mut lines,
            "Organizer",
            person(organizer.name.as_deref(), &organizer.email),
            value,
        );
    }
    let mut proposal = 0;
    for (n, attendee) in event.attendees.iter().enumerate() {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{:<11} ", if n == 0 { "Attendees" } else { "" }),
                label,
            ),
            Span::styled(
                format!("{}  ", person(attendee.name.as_deref(), &attendee.email)),
                value,
            ),
            Span::styled(attendee.status.clone(), status_style(&attendee.status)),
        ]));
        if let Some(slot) = &attendee.proposed_time {
            let marker = if chosen == Some(proposal) {
                glyphs::CHOSEN.get()
            } else {
                " "
            };
            proposal += 1;
            field(
                &mut lines,
                "",
                format!(
                    "{marker} proposes {}",
                    time_span(&slot.start, &slot.end, &zone)
                ),
                Style::default().fg(theme.warning),
            );
        }
    }
    let mut response = format!(
        "{} {}",
        response_mark(&event.own_response),
        event.own_response
    );
    if !event.response_requested && !event.is_organizer {
        response.push_str(" (no answer requested)");
    }
    field(
        &mut lines,
        "Response",
        response,
        status_style(&event.own_response),
    );
    if !event.allow_new_time_proposals {
        field(
            &mut lines,
            "Proposals",
            "new times not accepted".to_string(),
            value,
        );
    }
    if let Some(series) = series_line(event) {
        field(&mut lines, "Recurrence", series, value);
    }
    if !event.cancelled && !event.cancelled_instances.is_empty() {
        let warning = Style::default().fg(theme.warning);
        field(
            &mut lines,
            "",
            cancelled_instances_line(&event.cancelled_instances),
            warning,
        );
    }
    if let Some(online) = online_meeting_line(event) {
        field(&mut lines, "Online", online, value);
    }
    if let Some(link) = event.web_link.as_deref() {
        field(&mut lines, "Link", link.to_string(), value);
    }
    if let Some(source) = &event.source {
        field(&mut lines, "Mail", source.subject.clone(), value);
    }
    if let Some(body) = event
        .body
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
    {
        lines.push(Line::from(""));
        lines.extend(body.lines().map(|line| Line::from(line.to_string())));
    }
    lines
}

// ---------------------------------------------------------------------------
// The calendars overlay
// ---------------------------------------------------------------------------

/// `c`: every calendar with its account and whether it is shown.
pub(super) fn render_calendars_overlay(overlay: &CalendarsOverlay, frame: &mut Frame, area: Rect) {
    let height = overlay.calendars.len() as u16 + 5;
    let Some((_, inner)) = render_modal_shell(frame, area, 64, height) else {
        return;
    };
    let stack = modal_stack_areas(inner, 2, 1);
    frame.render_widget(
        Paragraph::new(Span::styled(
            "Calendars",
            Style::default()
                .fg(theme::active().accent)
                .add_modifier(Modifier::BOLD),
        )),
        stack.header,
    );
    let width = stack.content.width as usize;
    let lines: Vec<Line> = overlay
        .calendars
        .iter()
        .enumerate()
        .map(|(i, calendar)| {
            let selected = i == overlay.selected;
            let marker = if selected { glyphs::CHOSEN.get() } else { " " };
            let check = if calendar.visible { "[x]" } else { "[ ]" };
            let mut text = format!("{marker} {check} {}/{}", calendar.account, calendar.name);
            if calendar.is_default {
                text.push_str("  (default)");
            }
            let style = if selected {
                focus_style(theme::active())
            } else if calendar.visible {
                Style::default().fg(theme::active().text)
            } else {
                Style::default().fg(theme::active().text_muted)
            };
            Line::from(Span::styled(truncate(&text, width), style))
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), stack.content);
    if let Some(footer) = stack.footer {
        frame.render_widget(
            Paragraph::new(Span::styled(
                format!("  Space show / hide {} Esc close", glyphs::SEPARATOR.get()),
                Style::default().fg(theme::active().text_muted),
            )),
            footer,
        );
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use ratatui::buffer::Buffer;
    use ratatui::style::Modifier;

    use super::super::super::app::test_clock::PinnedNow;
    use super::super::super::app::{App, CalendarLayout};
    use super::super::super::{glyphs, theme};
    use super::super::golden_frames::{
        calendar_event, calendar_fixture, calendar_week_app, render_buffer, timed,
    };
    use super::parse_hex;

    /// The frozen week with one event in each state the grid draws apart:
    /// a tentative one on the Wednesday and a declined one on the Thursday
    /// beside the fixture's cancelled Friday meeting.
    fn week_with_states() -> App {
        let mut app = calendar_fixture();
        let mut maybe = calendar_event(
            "evoqs",
            "cal-main",
            "ev-maybe",
            "Vielleicht",
            timed("2026-08-05T12:00:00Z", "2026-08-05T13:00:00Z"),
        );
        maybe.own_response = "tentative".into();
        let mut declined = calendar_event(
            "evoqs",
            "cal-main",
            "ev-declined",
            "Abgelehnt",
            timed("2026-08-06T12:00:00Z", "2026-08-06T13:00:00Z"),
        );
        declined.own_response = "declined".into();
        let cv = &mut app.calendar_view;
        // `calendar.view`'s order: by start.
        cv.events.insert(4, maybe);
        cv.events.insert(6, declined);
        cv.layout = CalendarLayout::Week;
        app.recompute_calendar_entries(None);
        app
    }

    fn row(buf: &Buffer, y: u16) -> Vec<String> {
        (0..buf.area.width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    }

    /// The first cell where `text` starts, one char a cell.
    fn find(buf: &Buffer, text: &str) -> Option<(u16, u16)> {
        let want: Vec<String> = text.chars().map(String::from).collect();
        (0..buf.area.height).find_map(|y| {
            let cells = row(buf, y);
            cells
                .windows(want.len())
                .position(|w| w == want.as_slice())
                .map(|x| (x as u16, y))
        })
    }

    #[test]
    fn week_grid_cards_160x44() {
        let now: DateTime<Utc> = "2026-08-04T07:41:00Z".parse().unwrap();
        let _now = PinnedNow::set(now);
        let mut app = week_with_states();
        let buf = render_buffer(&mut app, 160, 44);
        let t = theme::active();
        let dump = (0..buf.area.height)
            .map(|y| row(&buf, y).concat())
            .collect::<Vec<_>>()
            .join("\n");

        // Today's column is the wide one: the week card is 135 cells at 160
        // beside the 24-cell left column, which leaves 119 to the columns,
        // 29 of them today's and 15 each of the others'.
        let mon = find(&buf, "Mon 3").unwrap_or_else(|| panic!("no Mon 3:\n{dump}"));
        let tue = find(&buf, "Tue 4").unwrap_or_else(|| panic!("no Tue 4:\n{dump}"));
        let wed = find(&buf, "Wed 5").unwrap_or_else(|| panic!("no Wed 5:\n{dump}"));
        assert_eq!(tue.0 - mon.0 - 1, 15, "Monday's width\n{dump}");
        assert_eq!(wed.0 - tue.0 - 1, 29, "today's width\n{dump}");
        assert!(find(&buf, "Tue 4 today").is_some(), "today marked\n{dump}");
        assert_eq!(buf[tue].fg, t.signal, "today's label in orange");

        // The now line: 09:41 sits on the 09:30 row, under 09:00, in orange.
        let nine = find(&buf, "09:00").unwrap_or_else(|| panic!("no 09:00:\n{dump}"));
        let clock = find(&buf, "09:41").unwrap_or_else(|| panic!("no 09:41:\n{dump}"));
        assert_eq!(clock.1, nine.1 + 1, "now row\n{dump}");
        assert_eq!(buf[clock].fg, t.signal);
        let dot = find(&buf, glyphs::NOW.rich).unwrap_or_else(|| panic!("no now dot:\n{dump}"));
        assert_eq!(dot.1, clock.1);
        assert_eq!(dot.0, tue.0 - 1, "the dot opens today's column");
        assert_eq!(buf[dot].fg, t.signal);
        assert_eq!(buf[(dot.0 + 1, dot.1)].symbol(), "\u{2500}");

        // Tentative: the dashed edge, the title in italics, `maybe`.
        let maybe = find(&buf, "Vielleicht").unwrap_or_else(|| panic!("no tentative:\n{dump}"));
        assert_eq!(
            buf[(maybe.0 - 1, maybe.1)].symbol(),
            glyphs::TENTATIVE_EDGE.rich
        );
        assert!(buf[maybe].modifier.contains(Modifier::ITALIC));
        assert!(find(&buf, "maybe").is_some(), "tentative note\n{dump}");

        // Cancelled: struck through, with its note where the column has room
        // for it beside the time: not in the 15-cell Friday beside the wide
        // tier's left column, but on the medium tier's 16 cells at 149.
        let gone = find(&buf, "Abgesagter").unwrap_or_else(|| panic!("no cancelled:\n{dump}"));
        assert!(buf[gone].modifier.contains(Modifier::CROSSED_OUT));
        let medium = render_buffer(&mut app, 149, 44);
        let gone = find(&medium, "Abgesagter")
            .unwrap_or_else(|| panic!("no cancelled:\n{}", self::dump(&medium)));
        assert!(medium[gone].modifier.contains(Modifier::CROSSED_OUT));
        assert!(
            find(&medium, "cancelled").is_some(),
            "cancelled note\n{}",
            self::dump(&medium)
        );

        // Declined: muted, with the word.
        let no = find(&buf, "Abgelehnt").unwrap_or_else(|| panic!("no declined:\n{dump}"));
        assert_eq!(buf[no].fg, t.text_muted);
        assert!(find(&buf, "declined").is_some(), "declined note\n{dump}");

        // A timed block is tinted, apart from the ground.
        let jour = find(&buf, "Baustellen").unwrap_or_else(|| panic!("no handover:\n{dump}"));
        assert_ne!(buf[(jour.0, jour.1 + 1)].bg, t.bg, "tinted block\n{dump}");
    }

    fn dump(buf: &Buffer) -> String {
        (0..buf.area.height)
            .map(|y| row(buf, y).concat())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The mini-month is the month of the day under the cursor, not the
    /// view's anchor: in the week of Mon 31 Aug to Sun 6 Sep with today on
    /// Thu 3 Sep it shows August on the Monday and September on the
    /// Thursday, the week's row on the `soft` fill and today in `signal`
    /// either way.
    #[test]
    fn the_mini_month_follows_the_cursor_across_a_month_boundary() {
        let _now = PinnedNow::set("2026-09-03T07:00:00Z".parse().unwrap());
        let mut app = calendar_fixture();
        let cv = &mut app.calendar_view;
        cv.today = "2026-09-03".parse().unwrap();
        cv.anchor = "2026-08-31".parse().unwrap();
        cv.layout = CalendarLayout::Week;
        cv.events = vec![
            calendar_event(
                "evoqs",
                "cal-main",
                "ev-monday",
                "Montag",
                timed("2026-08-31T08:00:00Z", "2026-08-31T09:00:00Z"),
            ),
            calendar_event(
                "evoqs",
                "cal-main",
                "ev-thursday",
                "Donnerstag",
                timed("2026-09-03T08:00:00Z", "2026-09-03T09:00:00Z"),
            ),
        ];
        app.recompute_calendar_entries(None);
        let t = theme::active();
        for (index, month, other) in [
            (0, "august 2026", "september 2026"),
            (1, "september 2026", "august 2026"),
        ] {
            app.calendar_view.list_index = index;
            let buf = render_buffer(&mut app, 160, 44);
            let title = find(&buf, month).unwrap_or_else(|| panic!("no {month}:\n{}", dump(&buf)));
            assert!(title.0 < 24, "{month} in the left column\n{}", dump(&buf));
            assert!(find(&buf, other).is_none(), "{other}\n{}", dump(&buf));
            let week = find(&buf, "31  1  2  3  4  5  6")
                .unwrap_or_else(|| panic!("no week row:\n{}", dump(&buf)));
            assert!(week.0 < 24, "{month}: the week in the mini-month");
            assert_eq!(buf[week].bg, t.soft, "{month}: the week's row");
            assert_eq!(buf[(week.0 + 10, week.1)].fg, t.signal, "{month}: today");
        }
    }

    /// The top-left corner of the focused card: the grid's or the agenda's,
    /// right of the wide tier's left column.
    fn focused_corner(buf: &Buffer) -> (u16, u16) {
        let t = theme::active();
        (0..buf.area.height)
            .find_map(|y| {
                (0..buf.area.width)
                    .find(|&x| {
                        let cell = &buf[(x, y)];
                        cell.symbol() == "\u{256d}" && cell.fg == t.border_focused
                    })
                    .map(|x| (x, y))
            })
            .unwrap_or_else(|| panic!("no focused card:\n{}", dump(buf)))
    }

    /// The card title of the calendar in `layout` at `anchor`, 160x44: the
    /// text in the focus pill and the muted text after it, on the card's
    /// top border.
    fn card_title(layout: CalendarLayout, anchor: &str) -> (String, String) {
        let mut app = calendar_fixture();
        app.calendar_view.layout = layout;
        app.calendar_view.anchor = anchor.parse().unwrap();
        app.recompute_calendar_entries(None);
        let buf = render_buffer(&mut app, 160, 44);
        let t = theme::active();
        let (x0, y) = focused_corner(&buf);
        let cells: Vec<_> = (x0 + 1..buf.area.width - 1).map(|x| &buf[(x, y)]).collect();
        let pill: String = cells
            .iter()
            .filter(|c| c.bg == t.border_focused)
            .map(|c| c.symbol())
            .collect();
        let after: String = cells
            .iter()
            .skip_while(|c| c.bg != t.border_focused)
            .skip_while(|c| c.bg == t.border_focused)
            .take_while(|c| c.symbol() != "\u{2500}")
            .filter(|c| c.fg == t.text_muted)
            .map(|c| c.symbol())
            .collect();
        let after = after.trim().to_string();
        if !after.is_empty() {
            // One space after the pill and one before the line resumes.
            let line = row(&buf, y).concat();
            let want = format!("{} {after} \u{2500}", glyphs::PILL_RIGHT.rich);
            assert!(line.contains(&want), "{line}");
        }
        (pill.trim().to_string(), after)
    }

    /// The week card names the week in its pill and the days beside it in
    /// muted text, lower case, the month once unless the week crosses one,
    /// the year only when it is not the current one, then how many events
    /// the week holds.
    #[test]
    fn the_week_card_title_is_a_week_pill_then_its_days() {
        let week = CalendarLayout::Week;
        // The fixture's six events: the two-day Sommerfest counts once, the
        // cancelled meeting counts.
        assert_eq!(
            card_title(week, "2026-08-04"),
            ("week 32".into(), "3 to 9 aug \u{b7} 6 events".into())
        );
        assert_eq!(
            card_title(week, "2026-09-01"),
            ("week 36".into(), "31 aug to 6 sep \u{b7} no events".into())
        );
        assert_eq!(
            card_title(week, "2025-08-05"),
            ("week 32".into(), "4 to 10 aug 2025 \u{b7} no events".into())
        );
        assert_eq!(
            card_title(week, "2027-01-01"),
            (
                "week 53".into(),
                "28 dec to 3 jan 2027 \u{b7} no events".into()
            )
        );
    }

    /// The week's count reads `no events`, `1 event`, then `N events`.
    #[test]
    fn the_week_count_is_singular_for_one_event() {
        assert_eq!(super::event_count(0), "no events");
        assert_eq!(super::event_count(1), "1 event");
        assert_eq!(super::event_count(14), "14 events");
    }

    /// A week the daemon did not answer gives no count.
    #[test]
    fn a_failed_week_has_no_count() {
        let mut app = calendar_week_app();
        app.calendar_view.error = Some("timeout".into());
        let buf = render_buffer(&mut app, 160, 44);
        let (_, y) = focused_corner(&buf);
        let title = row(&buf, y).concat();
        assert!(title.contains("3 to 9 aug \u{2500}"), "{title}");
        assert!(!title.contains("events"), "{title}");
    }

    /// The left column with the mini-month comes with the wide tier, from
    /// 150 columns, in every layout; the week card starts after it and a
    /// one-cell gap.
    #[test]
    fn the_left_column_comes_with_the_wide_tier() {
        let header = super::super::mini_month::WEEKDAYS;
        for layout in [
            CalendarLayout::Week,
            CalendarLayout::Day,
            CalendarLayout::Agenda,
        ] {
            let mut app = calendar_week_app();
            app.calendar_view.layout = layout;
            app.recompute_calendar_entries(None);
            let narrow = render_buffer(&mut app, 149, 44);
            assert!(find(&narrow, header).is_none(), "{}", dump(&narrow));
            assert!(find(&narrow, "august 2026").is_none(), "{}", dump(&narrow));
            assert_eq!(focused_corner(&narrow).0, 0, "{layout:?} at 149");

            let wide = render_buffer(&mut app, 150, 44);
            let (x, y) = find(&wide, header).unwrap_or_else(|| panic!("{}", dump(&wide)));
            assert_eq!(x, 2, "{layout:?}\n{}", dump(&wide));
            let corner = focused_corner(&wide);
            assert_eq!(corner.0, 25, "{layout:?}\n{}", dump(&wide));
            assert_eq!(
                y,
                corner.1 + 2,
                "{layout:?}: the column's top is the card's"
            );
            let title = row(&wide, corner.1).concat();
            assert!(title.starts_with("\u{256d} august 2026 "), "{title}");
        }
    }

    /// The week card's title row is the one `card_titled` draws for the
    /// list card's unread count: the `week 32` pill, one space, the days in
    /// muted text, one space, then the frame line, cell for cell.
    #[test]
    fn the_week_card_title_is_drawn_by_card_titled() {
        use ratatui::layout::Rect;
        use ratatui::style::{Color, Style};
        use ratatui::text::Span;
        use ratatui::widgets::Widget;

        let mut app = calendar_fixture();
        app.calendar_view.layout = CalendarLayout::Week;
        app.calendar_view.anchor = "2026-08-04".parse().unwrap();
        app.recompute_calendar_entries(None);
        let buf = render_buffer(&mut app, 160, 44);
        let (left, y) = focused_corner(&buf);
        let right = (left + 1..buf.area.width)
            .find(|&x| buf[(x, y)].symbol() == "\u{256e}")
            .unwrap_or_else(|| panic!("no card corner:\n{}", dump(&buf)));

        let line: String = row(&buf, y).into_iter().skip(left as usize).collect();
        let want = format!(
            "\u{256d} {} week 32 {} 3 to 9 aug \u{b7} 6 events \u{2500}",
            glyphs::PILL_LEFT.rich,
            glyphs::PILL_RIGHT.rich
        );
        assert!(line.starts_with(&want), "{line}");

        let area = Rect::new(0, 0, right - left + 1, 3);
        let mut expected = Buffer::empty(area);
        let muted = Style::default().fg(theme::active().text_muted);
        super::card_titled(
            "week 32",
            vec![Span::styled("3 to 9 aug \u{b7} 6 events", muted)],
            true,
            None,
        )
        .render(area, &mut expected);
        for x in left..=right {
            let (got, want) = (&buf[(x, y)], &expected[(x - left, 0)]);
            assert_eq!(got.symbol(), want.symbol(), "cell {x}\n{line}");
            assert_eq!(got.fg, want.fg, "fg of cell {x}\n{line}");
            assert_eq!(got.modifier, want.modifier, "modifier of cell {x}\n{line}");
            if want.bg != Color::Reset {
                assert_eq!(got.bg, want.bg, "bg of cell {x}\n{line}");
            }
        }
    }

    /// The day card names its day beside a `day` pill, marked when it is
    /// today; the agenda gives its days beside an `agenda` pill.
    #[test]
    fn the_day_and_agenda_card_titles_follow_the_week_form() {
        assert_eq!(
            card_title(CalendarLayout::Day, "2026-08-04"),
            ("day".into(), "tue 4 aug · today".into())
        );
        assert_eq!(
            card_title(CalendarLayout::Day, "2026-08-05"),
            ("day".into(), "wed 5 aug".into())
        );
        assert_eq!(
            card_title(CalendarLayout::Agenda, "2026-08-04"),
            ("agenda".into(), "4 to 18 aug".into())
        );
    }

    /// The event strip writes the day as the grid header does: `Mon 3`. The
    /// strip lives below the wide tier, so the frame is the medium tier's.
    #[test]
    fn the_event_strip_writes_the_day_as_the_grid_header() {
        let mut app = super::super::golden_frames::calendar_week_app();
        let buf = render_buffer(&mut app, 149, 44);
        let text = dump(&buf);
        assert!(text.contains("Mon 3  09:00"), "{text}");
        assert!(!text.contains("Mon 03"), "{text}");
    }

    /// The wide tier's left column, cells 0 to 23, one string a row.
    fn left_column(buf: &Buffer) -> Vec<String> {
        (0..buf.area.height)
            .map(|y| (0..24).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    /// The row of the left column holding `text`, if any.
    fn left_row(buf: &Buffer, text: &str) -> Option<usize> {
        left_column(buf).iter().position(|line| line.contains(text))
    }

    /// The week fixture with the cursor on its `index`th entry.
    fn week_at(index: usize) -> App {
        let mut app = calendar_week_app();
        app.calendar_view.list_index = index;
        app
    }

    /// The calendars card counts the calendars shown in its title and lists
    /// each one behind a round check mark in its own colour (figure
    /// cards-03), a blank one for a hidden calendar.
    #[test]
    fn the_calendars_card_counts_the_shown_calendars() {
        let mut app = calendar_week_app();
        // Calendar and Holidays shown, Birthdays hidden.
        app.calendar_view.calendars.truncate(3);
        let buf = render_buffer(&mut app, 160, 44);
        let text = left_column(&buf).join("\n");
        assert!(
            left_row(&buf, "calendars \u{b7} 2 shown").is_some(),
            "{text}"
        );
        let shown = find(&buf, "Holidays").unwrap_or_else(|| panic!("{text}"));
        assert!(shown.0 < 24, "{text}");
        let mark = &buf[(shown.0 - 2, shown.1)];
        assert_eq!(mark.symbol(), glyphs::CHECKBOX_CHECKED_OUTLINE.rich);
        let lilac = app.calendar_view.calendars[1].color.as_deref();
        assert_eq!(Some(mark.fg), lilac.and_then(parse_hex), "{lilac:?}");
        // The row above, the main calendar, has none and takes the accent.
        assert_ne!(
            buf[(shown.0 - 2, shown.1 - 1)].fg,
            mark.fg,
            "each calendar in its own colour"
        );
        let hidden = find(&buf, "Birthdays").unwrap_or_else(|| panic!("{text}"));
        assert!(hidden.0 < 24, "{text}");
        assert_eq!(
            buf[(hidden.0 - 2, hidden.1)].symbol(),
            glyphs::CHECKBOX_BLANK_CIRCLE.rich
        );
        assert_eq!(
            buf[(hidden.0 - 2, hidden.1)].fg,
            theme::active().accent,
            "the box in the calendar's colour"
        );
    }

    /// More calendars than rows: the last row counts the ones cut.
    #[test]
    fn the_calendars_card_counts_the_calendars_it_cuts() {
        let mut app = calendar_week_app();
        let more: Vec<_> = (0..30)
            .map(|n| {
                let mut extra = app.calendar_view.calendars[0].clone();
                extra.id = format!("cal-{n}");
                extra.name = format!("Extra {n}");
                extra
            })
            .collect();
        app.calendar_view.calendars.extend(more);
        let buf = render_buffer(&mut app, 160, 44);
        let text = left_column(&buf).join("\n");
        assert!(left_row(&buf, "more").is_some(), "{text}");
        assert!(left_row(&buf, "Extra 29").is_none(), "{text}");
        // The event card keeps its place under it.
        assert!(left_row(&buf, "Baustellen").is_some(), "{text}");
    }

    /// The event card shows the event under the cursor and follows it.
    #[test]
    fn the_event_card_follows_the_cursor() {
        let buf = render_buffer(&mut week_at(0), 160, 44);
        let text = left_column(&buf).join("\n");
        assert!(left_row(&buf, "event \u{b7} yes").is_some(), "{text}");
        assert!(left_row(&buf, "Baustellen").is_some(), "{text}");
        assert!(left_row(&buf, "Mon 3 Aug").is_some(), "{text}");
        assert!(left_row(&buf, "09:00 to 10:00").is_some(), "{text}");
        assert!(left_row(&buf, "Raum 2.14").is_some(), "{text}");
        assert!(left_row(&buf, "guests \u{b7} 2").is_some(), "{text}");

        let buf = render_buffer(&mut week_at(1), 160, 44);
        let text = left_column(&buf).join("\n");
        assert!(left_row(&buf, "event \u{b7} to answer").is_some(), "{text}");
        assert!(left_row(&buf, "Jour fixe").is_some(), "{text}");
        assert!(left_row(&buf, "Baustellen").is_none(), "{text}");
        assert!(left_row(&buf, "Tue 4 Aug").is_some(), "{text}");
        assert!(left_row(&buf, "10:00 to 11:00").is_some(), "{text}");
    }

    /// An event the cursor's event overlaps is named under `overlaps · N`.
    #[test]
    fn the_event_card_names_the_overlapping_events() {
        let buf = render_buffer(&mut week_at(1), 160, 44);
        let text = left_column(&buf).join("\n");
        let head = left_row(&buf, "overlaps \u{b7} 1").unwrap_or_else(|| panic!("{text}"));
        let name = left_row(&buf, "PhD Kolloquium").unwrap_or_else(|| panic!("{text}"));
        assert_eq!(name, head + 1, "{text}");
        assert!(left_row(&buf, "10:30 to 12:00").is_some(), "{text}");
    }

    /// An event without guests and with nothing to answer, the all-day
    /// Sommerfest, has no guests block and no `V` row, and a plain title.
    #[test]
    fn an_event_without_guests_has_no_guests_or_answer_rows() {
        let mut app = week_at(3);
        assert_eq!(app.selected_event().unwrap().summary, "Sommerfest");
        let buf = render_buffer(&mut app, 160, 44);
        let text = left_column(&buf).join("\n");
        assert!(left_row(&buf, "Sommerfest").is_some(), "{text}");
        assert!(left_row(&buf, "all day").is_some(), "{text}");
        assert!(left_row(&buf, "guests").is_none(), "{text}");
        assert!(left_row(&buf, "maybe").is_none(), "{text}");
        let title = left_row(&buf, " event ").unwrap_or_else(|| panic!("{text}"));
        assert!(!left_column(&buf)[title].contains('\u{b7}'), "{text}");
    }

    /// An event to answer ends with the `V` row, its answer a filled pill.
    #[test]
    fn the_answer_row_fills_the_current_answer() {
        let buf = render_buffer(&mut week_at(0), 160, 44);
        let text = left_column(&buf).join("\n");
        // The last `maybe`: Ada's answer among the guests comes first.
        let y = left_column(&buf)
            .iter()
            .rposition(|line| line.contains("maybe"))
            .unwrap_or_else(|| panic!("{text}")) as u16;
        assert_eq!(buf[(2, y)].symbol(), "V", "{text}");
        let t = theme::active();
        let yes = (0..24)
            .find(|&x| buf[(x, y)].symbol() == "y")
            .unwrap_or_else(|| panic!("{text}"));
        assert_eq!(buf[(yes, y)].bg, t.success);
        assert_eq!(buf[(yes, y)].fg, t.ink);
        let maybe = (0..24)
            .find(|&x| buf[(x, y)].symbol() == "m")
            .unwrap_or_else(|| panic!("{text}"));
        assert_eq!(buf[(maybe, y)].bg, t.soft);
        assert_eq!(buf[(maybe, y)].fg, t.text);
    }

    /// The bottom row of the focused card's frame.
    fn focused_bottom(buf: &Buffer) -> u16 {
        let (x, y) = focused_corner(buf);
        (y..buf.area.height)
            .find(|&y| buf[(x, y)].symbol() == "\u{2570}")
            .unwrap_or_else(|| panic!("no bottom corner:\n{}", dump(buf)))
    }

    /// On the wide tier the event card replaces the strip under the grid,
    /// so the week card reaches the last row above the status line and its
    /// gap, where the strip ends at 149 columns, below the wide tier, where
    /// the strip stays.
    #[test]
    fn the_event_card_replaces_the_strip_on_the_wide_tier() {
        let mut app = calendar_week_app();
        let medium = render_buffer(&mut app, 149, 44);
        assert!(dump(&medium).contains("for the card"), "{}", dump(&medium));
        let strip_bottom = (0..medium.area.height)
            .rev()
            .find(|&y| medium[(0, y)].symbol() == "\u{2570}")
            .unwrap_or_else(|| panic!("no strip:\n{}", dump(&medium)));
        assert_eq!(strip_bottom, 41, "{}", dump(&medium));
        assert!(focused_bottom(&medium) < strip_bottom, "{}", dump(&medium));

        let wide = render_buffer(&mut app, 160, 44);
        assert!(!dump(&wide).contains("for the card"), "{}", dump(&wide));
        assert_eq!(focused_bottom(&wide), strip_bottom, "{}", dump(&wide));
    }

    /// A short frame keeps the mini-month's ten rows, drops the calendars
    /// card first, and draws nothing past the left column.
    #[test]
    fn a_short_frame_keeps_the_left_column_inside_it() {
        let mut app = calendar_week_app();
        let buf = render_buffer(&mut app, 160, 24);
        let text = dump(&buf);
        let (_, top) = focused_corner(&buf);
        let column = left_column(&buf);
        assert!(column[top as usize].contains("august 2026"), "{text}");
        assert!(column[top as usize + 9].starts_with('\u{2570}'), "{text}");
        assert!(left_row(&buf, "Baustellen").is_some(), "{text}");
        for y in top..buf.area.height - 1 {
            assert_eq!(buf[(24, y)].symbol(), " ", "gap cell on row {y}\n{text}");
        }
        let last = column
            .iter()
            .rposition(|line| line.starts_with('\u{2570}'))
            .unwrap();
        assert!(last <= buf.area.height as usize - 2, "{text}");

        // Shorter still: no panic, nothing past the column.
        for height in [12, 14, 16, 18, 20] {
            let buf = render_buffer(&mut app, 160, height);
            for y in 0..buf.area.height - 1 {
                let cell = buf[(24, y)].symbol();
                assert!(y == 0 || cell == " ", "row {y} at {height}\n{}", dump(&buf));
            }
        }
    }

    /// No event under the cursor: the event card says so in one line.
    #[test]
    fn the_event_card_without_an_event_says_so() {
        let mut app = calendar_week_app();
        app.calendar_view.anchor = "2026-09-01".parse().unwrap();
        app.calendar_view.events.clear();
        app.recompute_calendar_entries(None);
        let buf = render_buffer(&mut app, 160, 44);
        let text = left_column(&buf).join("\n");
        assert!(left_row(&buf, "no event selected").is_some(), "{text}");
    }
}
