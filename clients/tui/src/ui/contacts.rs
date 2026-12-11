//! Contacts view rendering (#0033): read-only list + fuzzy search + detail
//! pane over the account's contact index, as the daemon's `contact.search`
//! ranks it.
//!
//! Layout follows the mail spirit and the three width tiers. Given a single
//! content `area`, this splits it into a list column (with an incremental
//! fuzzy-search input line on top) and a detail pane for the selected contact.
//! When the area is too narrow for two columns, only the list is shown.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

use chrono::{DateTime, Utc};
use unicode_width::UnicodeWidthStr;

use super::super::app::{width_tier, App, Tier, Tz};
use super::super::{glyphs, theme};
use super::list::{
    input_line, paint_row_cursor, position_counter, relative_day, NameColumns, RowCursor,
};
use super::util::truncate;
use super::widgets::{card, card_titled};

/// Below this content width we drop the detail pane and show the list only.
const DETAIL_MIN_WIDTH: u16 = 56;

/// Render the whole Contacts view into `area`. Splits into list + detail when
/// wide enough; list-only otherwise. Used by the narrow tier; the wider tiers
/// drive the two columns directly via [`render_contacts_split`].
pub(super) fn render_contacts(app: &App, frame: &mut Frame, area: Rect) {
    if area.width >= DETAIL_MIN_WIDTH {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
            .spacing(1)
            .split(area);
        render_list(app, frame, cols[0]);
        render_detail(app, frame, cols[1]);
    } else {
        render_list(app, frame, area);
    }
}

/// Wide-tier entry point: the ranked list owns the left column and the detail
/// pane the right one, so the view fills the frame the way the Mail list +
/// preview do, instead of leaving the old blank left-middle slot beside a
/// cramped detail pane (#TKT-0048).
pub(super) fn render_contacts_split(
    app: &App,
    frame: &mut Frame,
    list_area: Rect,
    detail_area: Rect,
) {
    render_list(app, frame, list_area);
    render_detail(app, frame, detail_area);
}

/// The list column: a card titled `contacts` with the number of contacts
/// shown after its name and the cursor's place on its bottom border, the
/// search line while a search is on, then the ranked contact list in the
/// mail list's forms: the name in the sender column, the address muted
/// after it, the mail list's cursor row on the selected one. The list has
/// the focus whenever the view is up: every key of the view acts on it.
fn render_list(app: &App, frame: &mut Frame, area: Rect) {
    let cv = &app.contacts_view;
    let count = vec![Span::styled(
        cv.matches.len().to_string(),
        Style::default().fg(theme::active().text_muted),
    )];
    let bottom = position_counter(cv.list_index, cv.matches.len());
    let block = card_titled("contacts", count, true, bottom);
    // The cursor fills the card's padding columns too.
    let framed = Block::bordered().inner(area);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // The search line, as the mail list's: there while the search has the
    // keyboard or narrows the list, the list starting on the first line
    // otherwise.
    let list_area = if cv.searching || !cv.query.is_empty() {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(0)])
            .split(inner);
        let caret = cv.searching.then(|| glyphs::INPUT_CARET.get());
        frame.render_widget(
            Paragraph::new(input_line("/", &cv.query, rows[0].width, caret)),
            rows[0],
        );
        rows[1]
    } else {
        inner
    };

    // The list body.
    if cv.index.is_none() && cv.loading {
        let msg = Paragraph::new(Line::from(Span::styled(
            "Loading contacts...",
            Style::default().fg(theme::active().text_muted),
        )))
        .style(Style::default().bg(theme::active().bg));
        frame.render_widget(msg, list_area);
        return;
    }
    // The daemon is still opening the account's store (PERSO-109): its
    // contacts load once it is ready, so the cache is not missing.
    if let Some(opening) = app
        .accounts
        .get(app.active_account)
        .filter(|account| cv.index.is_none() && account.opening)
    {
        let msg = Paragraph::new(Line::from(Span::styled(
            format!("Opening {}...", opening.account_config.name),
            Style::default().fg(theme::active().text_muted),
        )))
        .style(Style::default().bg(theme::active().bg));
        frame.render_widget(msg, list_area);
        return;
    }
    if cv.index.is_none() {
        let msg = Paragraph::new(Line::from(Span::styled(
            "No contact cache yet. Press r to build the index.",
            Style::default().fg(theme::active().text_muted),
        )))
        .style(Style::default().bg(theme::active().bg));
        frame.render_widget(msg, list_area);
        return;
    }
    if cv.matches.is_empty() {
        let msg = Paragraph::new(Line::from(Span::styled(
            "No matching contacts.",
            Style::default().fg(theme::active().text_muted),
        )))
        .style(Style::default().bg(theme::active().bg));
        frame.render_widget(msg, list_area);
        return;
    }

    let index = cv.index.as_ref().unwrap();
    let cols = NameColumns::new(
        list_area.width,
        width_tier(app.terminal_width) == Tier::Narrow,
    );
    let rest_w = usize::from(list_area.width.saturating_sub(cols.rest_x));
    let height = usize::from(list_area.height);
    // The window scrolls just far enough to keep the cursor on its last row.
    let first = (cv.list_index + 1).saturating_sub(height);
    let text = Style::default().fg(theme::active().text);
    let muted = Style::default().fg(theme::active().text_muted);
    let buf = frame.buffer_mut();
    for (i, addr) in cv.matches.iter().enumerate().skip(first).take(height) {
        let y = list_area.y + (i - first) as u16;
        if i == cv.list_index {
            let fill = Rect::new(framed.x, y, framed.width, 1);
            paint_row_cursor(buf, fill, RowCursor::Focused);
        }
        // A contact with no name shows its address in the name column.
        let (name, address) = match index.contacts.get(addr) {
            Some(c) if !c.display_name.trim().is_empty() => {
                (c.display_name.as_str(), addr.as_str())
            }
            _ => (addr.as_str(), ""),
        };
        let name_w = usize::from(cols.name_w);
        buf.set_stringn(list_area.x, y, truncate(name, name_w), name_w, text);
        if !address.is_empty() && rest_w > 0 {
            buf.set_stringn(
                list_area.x + cols.rest_x,
                y,
                truncate(address, rest_w),
                rest_w,
                muted,
            );
        }
    }
}

/// The detail pane for the selected contact: available fields.
fn render_detail(app: &App, frame: &mut Frame, area: Rect) {
    let block = card("details", false, None);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(contact) = app.selected_contact() else {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "Select a contact to see details.",
                Style::default().fg(theme::active().text_muted),
            )))
            .style(Style::default().bg(theme::active().bg)),
            inner,
        );
        return;
    };

    let label_style = Style::default().fg(theme::active().text_faint);
    let value_style = Style::default().fg(theme::active().text);
    let name = if contact.display_name.trim().is_empty() {
        "(no name)".to_string()
    } else {
        contact.display_name.clone()
    };
    let now = crate::app::calendar_now();
    let zone = app.calendar_view.zone;
    let fields = [
        ("email", contact.address.clone()),
        (
            "interactions",
            format!(
                "sent-to {}, cc {}, received {}",
                contact.sent_to, contact.sent_cc, contact.received
            ),
        ),
        ("first seen", seen_day(&contact.first_seen, now, zone)),
        ("last seen", seen_day(&contact.last_seen, now, zone)),
    ];
    // The values start in one column, a cell past the longest label, so no
    // label runs into its value.
    let label_width = fields
        .iter()
        .map(|(label, _)| label.len())
        .max()
        .unwrap_or(0)
        + 1;

    // The name in the reader subject's style; the status line names the keys.
    let mut lines: Vec<Line> = vec![
        Line::from(Span::styled(
            name,
            Style::default()
                .fg(theme::active().text)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];
    // A value wider than its column wraps on under it (PERSO-429), so the
    // three interaction totals all show in the 80-column details card.
    let value_width = usize::from(inner.width).saturating_sub(label_width);
    for (label, value) in fields {
        let rows = wrap_value(&value, value_width);
        let rows = if rows.is_empty() { vec![value] } else { rows };
        for (i, row) in rows.into_iter().enumerate() {
            let label = if i == 0 { label } else { "" };
            lines.push(Line::from(vec![
                Span::styled(format!("{label:<label_width$}"), label_style),
                Span::styled(row, value_style),
            ]));
        }
    }
    // Clamp to the pane height.
    lines.truncate(inner.height as usize);
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::active().bg)),
        inner,
    );
}

/// Wrap a detail value into rows of at most `width` display cells, breaking
/// only between its comma-separated parts so a count such as `received 20`
/// stays on one row; a part wider than `width` wraps on its words. A `width`
/// of zero yields no rows.
fn wrap_value(value: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let parts: Vec<&str> = value.split(", ").collect();
    let last = parts.len().saturating_sub(1);
    let mut rows: Vec<String> = Vec::new();
    let mut row = String::new();
    for (i, part) in parts.into_iter().enumerate() {
        let part = if i < last {
            format!("{part},")
        } else {
            part.to_string()
        };
        let joined = if row.is_empty() {
            part.clone()
        } else {
            format!("{row} {part}")
        };
        if joined.width() <= width {
            row = joined;
            continue;
        }
        if !row.is_empty() {
            rows.push(std::mem::take(&mut row));
        }
        if part.width() <= width {
            row = part;
        } else {
            rows.extend(super::sidebar::wrap_words(&part, width));
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// An RFC-3339 timestamp of the contact index as the list names a day
/// ([`relative_day`]): `Today`, `Yesterday`, `Tue`, `3 Dec`, `4 Jan 2025`,
/// in `zone` against `now`; its `YYYY-MM-DD` date, or the text itself, when
/// it does not parse.
fn seen_day(ts: &str, now: DateTime<Utc>, zone: Tz) -> String {
    DateTime::parse_from_rfc3339(ts)
        .ok()
        .and_then(|at| {
            let sort = at.with_timezone(&Utc).format("%Y-%m-%dT%H:%M:%S");
            relative_day(&sort.to_string(), now, zone)
        })
        .unwrap_or_else(|| ts.split('T').next().unwrap_or(ts).to_string())
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::style::Modifier;

    use super::super::super::app::Focus;
    use super::super::super::{glyphs, theme};
    use super::super::golden_frames::{self as gf, render_buffer, text_rows};

    /// The `x` of every top-left corner `╭` on row `y`, left to right.
    fn corners_on(buffer: &Buffer, y: u16) -> Vec<u16> {
        (0..buffer.area().width)
            .filter(|&x| buffer[(x, y)].symbol() == "\u{256D}")
            .collect()
    }

    /// The row of the cards' top borders: the first one holding a `╭`.
    fn card_top(buffer: &Buffer) -> u16 {
        (0..buffer.area().height)
            .find(|&y| !corners_on(buffer, y).is_empty())
            .unwrap_or_else(|| panic!("no card in\n{}", text_rows(buffer)))
    }

    /// The text of row `y` from column `from` up to the next corner `╮`.
    fn border_text(buffer: &Buffer, from: u16, y: u16) -> String {
        (from..buffer.area().width)
            .map(|x| buffer[(x, y)].symbol())
            .take_while(|symbol| *symbol != "\u{256E}")
            .collect()
    }

    /// The list card has the focus: its frame is the focus colour and its
    /// name sits in a focus pill, ink on the focus fill, between the caps;
    /// the details card beside it keeps the plain frame and a muted title.
    #[test]
    fn the_list_card_has_the_focus_frame_and_its_name_in_a_pill() {
        let t = theme::active();
        let mut app = gf::contacts_fixture();
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let y = card_top(&buffer);
        let corners = corners_on(&buffer, y);
        assert_eq!(corners.len(), 2, "{}", text_rows(&buffer));
        let (list, detail) = (corners[0], corners[1]);
        assert_eq!(buffer[(list, y)].fg, t.border_focused, "list frame");
        assert_eq!(buffer[(list, y + 1)].fg, t.border_focused, "list side");
        assert_eq!(buffer[(list + 2, y)].symbol(), glyphs::PILL_LEFT.rich);
        assert_eq!(buffer[(list + 2, y)].fg, t.border_focused);
        for (i, ch) in " contacts ".chars().enumerate() {
            let cell = &buffer[(list + 3 + i as u16, y)];
            assert_eq!(cell.symbol(), ch.to_string(), "pill text at {i}");
            assert_eq!(cell.fg, t.ink, "pill ink at {i}");
            assert_eq!(cell.bg, t.border_focused, "pill fill at {i}");
            assert!(cell.modifier.contains(Modifier::BOLD));
        }
        assert_eq!(buffer[(list + 13, y)].symbol(), glyphs::PILL_RIGHT.rich);
        assert_eq!(buffer[(detail, y)].fg, t.border, "details frame");
        let title = border_text(&buffer, detail + 2, y);
        assert!(title.starts_with("details "), "{title}");
        assert_eq!(buffer[(detail + 2, y)].fg, t.text_muted);
        assert_eq!(buffer[(detail + 2, y)].bg, t.bg, "no pill, the canvas");
    }

    /// The list card's title names the contacts it lists after its pill, as
    /// the mail list names its unread letters: ` contacts  3`, the count in
    /// muted text. The search narrows the count with the list.
    #[test]
    fn the_list_title_counts_the_contacts_shown() {
        let t = theme::active();
        let mut app = gf::contacts_fixture();
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let y = card_top(&buffer);
        let list = corners_on(&buffer, y)[0];
        let title = border_text(&buffer, list + 1, y);
        let after_pill = title
            .split(glyphs::PILL_RIGHT.rich)
            .nth(1)
            .unwrap_or_else(|| panic!("no pill in {title}"));
        assert!(after_pill.starts_with(" 3 \u{2500}"), "{title}");
        assert_eq!(buffer[(list + 15, y)].symbol(), "3");
        assert_eq!(buffer[(list + 15, y)].fg, t.text_muted);
        assert!(!title.contains("Contacts ("), "{title}");

        let mut app = gf::contacts_fixture();
        app.contacts_view.matches.truncate(1);
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        assert_eq!(buffer[(list + 15, y)].symbol(), "1");
    }

    /// The selected contact wears the mail list's focused cursor row: the
    /// same fill across the card's padding columns, the same orange bar in
    /// the left one, and its text in its own colour and weight, not the
    /// bold `selection` foreground of before. The other rows have no fill.
    #[test]
    fn the_selected_contact_wears_the_mail_lists_cursor_row() {
        let mut mail = gf::mail_fixture();
        mail.focus = Focus::List;
        let mail = render_buffer(&mut mail, gf::WIDTH, gf::HEIGHT);
        let (mail_bar, mail_y) = (0..mail.area().height)
            .find_map(|y| {
                (0..mail.area().width)
                    .find(|&x| mail[(x, y)].symbol() == glyphs::CURSOR_BAR.rich)
                    .map(|x| (x, y))
            })
            .expect("the mail list's cursor bar");
        let mail_fill = mail[(mail_bar + 1, mail_y)].bg;

        let mut app = gf::contacts_fixture();
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let rows = text_rows(&buffer);
        let y = rows
            .lines()
            .position(|row| row.contains("Planung M\u{fc}ller"))
            .unwrap_or_else(|| panic!("no selected row in\n{rows}")) as u16;
        let list = corners_on(&buffer, card_top(&buffer))[0];
        let bar = &buffer[(list + 1, y)];
        assert_eq!(bar.symbol(), glyphs::CURSOR_BAR.rich, "{rows}");
        assert_eq!(bar.fg, mail[(mail_bar, mail_y)].fg, "the bar's colour");
        assert_eq!(bar.bg, mail[(mail_bar, mail_y)].bg, "the bar's ground");
        let name = &buffer[(list + 2, y)];
        assert_eq!(name.symbol(), "P");
        assert_eq!(name.bg, mail_fill, "the cursor fill");
        assert_eq!(name.fg, theme::active().text, "the name keeps its colour");
        assert!(!name.modifier.contains(Modifier::BOLD), "no bold cursor");
        let right = (list + 1..buffer.area().width)
            .find(|&x| buffer[(x, y)].symbol() == "\u{2502}")
            .expect("the list's right side");
        assert_eq!(buffer[(right - 1, y)].bg, mail_fill, "the right padding");
        assert_eq!(buffer[(right, y)].bg, theme::active().bg, "frame on canvas");
        assert_ne!(buffer[(list + 2, y + 1)].bg, mail_fill, "the next row");
    }

    /// The `n` cells of row `y` from column `x`, untrimmed.
    fn text_at(buffer: &Buffer, x: u16, y: u16, n: u16) -> String {
        (x..x + n).map(|x| buffer[(x, y)].symbol()).collect()
    }

    /// The first row holding `needle`.
    fn row_of(buffer: &Buffer, needle: &str) -> u16 {
        let rows = text_rows(buffer);
        rows.lines()
            .position(|row| row.contains(needle))
            .unwrap_or_else(|| panic!("no {needle:?} in\n{rows}")) as u16
    }

    /// The mail list's sender column on a wide terminal, which the name
    /// column of a contact row takes.
    const NAME_W: u16 = 18;

    /// A row sets the name in default text in a column as wide as the mail
    /// list's sender column, then the address in muted text after a one-cell
    /// gap, with no angle brackets; both are cut by the list's ellipsis. A
    /// contact with no name shows its address in the name column.
    #[test]
    fn a_row_sets_the_name_and_the_address_in_two_columns() {
        let t = theme::active();
        let mut app = gf::contacts_fixture();
        let index = app.contacts_view.index.as_mut().unwrap();
        let unnamed = index.contacts.get_mut("buchhaltung@example.org").unwrap();
        unnamed.display_name = String::new();
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let rows = text_rows(&buffer);
        let list = corners_on(&buffer, card_top(&buffer))[0];
        let (name_x, address_x) = (list + 2, list + 2 + NAME_W + 1);
        let y = row_of(&buffer, "Anna Weber");
        assert_eq!(
            text_at(&buffer, name_x, y, NAME_W + 1),
            "Anna Weber         "
        );
        assert_eq!(buffer[(name_x, y)].fg, t.text, "the name in default text");
        assert_eq!(
            text_at(&buffer, address_x, y, 20),
            "anna.weber@example\u{2026} ",
            "the address cut by the list's ellipsis: {rows}"
        );
        assert_eq!(buffer[(address_x, y)].fg, t.text_muted, "the address muted");
        assert!(!rows.contains('<') && !rows.contains('>'), "{rows}");

        let y = row_of(&buffer, "buchhaltung@");
        assert_eq!(
            text_at(&buffer, name_x, y, NAME_W),
            "buchhaltung@examp\u{2026}",
            "the address in the name column, cut: {rows}"
        );
        assert_eq!(buffer[(name_x, y)].fg, t.text);
        assert_eq!(text_at(&buffer, address_x, y, 4), "    ", "{rows}");
    }

    /// The counter on a bottom border: the last token before the corner
    /// `╯` of the first card on `buffer` whose bottom border holds a `/`,
    /// the cell it starts at, and how many `─` stand between it and the
    /// corner.
    fn bottom_counter(buffer: &Buffer) -> (String, (u16, u16), usize) {
        for y in 0..buffer.area().height {
            for x in 0..buffer.area().width {
                if buffer[(x, y)].symbol() != "\u{2570}" {
                    continue;
                }
                let border = border_until(buffer, x + 1, y, "\u{256F}");
                if !border.contains('/') {
                    continue;
                }
                let dashes = border
                    .chars()
                    .rev()
                    .take_while(|c| *c == '\u{2500}')
                    .count();
                let body = border.trim_end_matches('\u{2500}').trim_end();
                let token = body.rsplit(' ').next().unwrap().to_string();
                let at = x + 1 + (body.chars().count() - token.chars().count()) as u16;
                return (token, (at, y), dashes);
            }
        }
        panic!("no counter on a bottom border in\n{}", text_rows(buffer));
    }

    /// The text of row `y` from column `from` up to the next `end`.
    fn border_until(buffer: &Buffer, from: u16, y: u16, end: &str) -> String {
        (from..buffer.area().width)
            .map(|x| buffer[(x, y)].symbol())
            .take_while(|symbol| *symbol != end)
            .collect()
    }

    /// The list card's bottom border names the cursor's place, ` 2/3 `, in
    /// the mail list's colour and at its distance from the corner.
    #[test]
    fn the_bottom_border_names_the_cursors_place_as_the_mail_list_does() {
        let mut mail = gf::mail_fixture();
        mail.focus = Focus::List;
        let mail = render_buffer(&mut mail, gf::WIDTH, gf::HEIGHT);
        let (_, mail_at, mail_dashes) = bottom_counter(&mail);

        let mut app = gf::contacts_fixture();
        app.contacts_view.list_index = 1;
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let (counter, at, dashes) = bottom_counter(&buffer);
        assert_eq!(counter, "2/3", "{}", text_rows(&buffer));
        assert_eq!(
            dashes, mail_dashes,
            "the mail list's distance to the corner"
        );
        assert_eq!(buffer[at].fg, mail[mail_at].fg, "its colour");
    }

    /// With no search the list has no search line: the first contact sits on
    /// the line the mail list's first line sits on, under the one blank line
    /// below the title.
    #[test]
    fn with_no_search_the_first_contact_sits_where_the_mail_lists_first_line_does() {
        let mut mail = gf::mail_fixture();
        mail.focus = Focus::List;
        let mail = render_buffer(&mut mail, gf::WIDTH, gf::HEIGHT);
        let mail_bar = (0..mail.area().height)
            .find_map(|y| {
                (0..mail.area().width).find(|&x| mail[(x, y)].symbol() == glyphs::CURSOR_BAR.rich)
            })
            .expect("the mail list's cursor bar");
        let mail_top = (0..mail.area().height)
            .find(|&y| mail[(mail_bar - 1, y)].symbol() == "\u{256D}")
            .unwrap();
        let mail_first = (mail_top + 1..mail.area().height)
            .find(|&y| text_at(&mail, mail_bar + 1, y, 10).trim() != "")
            .unwrap();

        let mut app = gf::contacts_fixture();
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let rows = text_rows(&buffer);
        assert!(!rows.contains("to search"), "{rows}");
        let top = card_top(&buffer);
        assert_eq!(
            row_of(&buffer, "Planung M\u{fc}ller") - top,
            mail_first - mail_top,
            "{rows}"
        );
    }

    /// While searching, the query line reads as the mail list's search line,
    /// `/` in the accent, the query in text, then the input caret; the list
    /// starts on the line below it.
    #[test]
    fn the_search_line_reads_as_the_mail_lists_with_the_input_caret() {
        let t = theme::active();
        let mut app = gf::contacts_fixture();
        app.contacts_view.searching = true;
        app.contacts_view.query = "an".to_string();
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let rows = text_rows(&buffer);
        let top = card_top(&buffer);
        let list = corners_on(&buffer, top)[0];
        let (x, y) = (list + 2, top + 2);
        let caret = glyphs::INPUT_CARET.get();
        assert_eq!(text_at(&buffer, x, y, 4), format!("/an{caret}"), "{rows}");
        assert_eq!(buffer[(x, y)].fg, t.accent, "the slash");
        assert_eq!(buffer[(x + 1, y)].fg, t.text, "the query");
        assert_eq!(buffer[(x + 3, y)].fg, t.accent, "the caret");
        assert_ne!(text_at(&buffer, x, y + 1, 4).trim(), "", "{rows}");
    }

    /// The details card names the contact in the reader subject's style,
    /// bold default text, and holds no key line: the status line names the
    /// keys.
    #[test]
    fn the_details_card_names_the_contact_in_the_reader_subjects_style() {
        let t = theme::active();
        let mut app = gf::contacts_fixture();
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let rows = text_rows(&buffer);
        let top = card_top(&buffer);
        let detail = corners_on(&buffer, top)[1];
        let name = &buffer[(detail + 2, top + 2)];
        assert_eq!(name.symbol(), "P", "{rows}");
        assert_eq!(name.fg, t.text, "default text, not the heading pink");
        assert!(name.modifier.contains(Modifier::BOLD));
        assert!(!rows.contains("Enter compose"), "{rows}");
    }

    /// First and last seen read in the list's day names: `Today`,
    /// `Yesterday`, the weekday within the week (`Tue` for the fixture's
    /// 28 July, three days back), the day and month within the year, the
    /// full year before.
    #[test]
    fn the_seen_dates_take_the_lists_day_names() {
        let mut app = gf::contacts_fixture();
        let index = app.contacts_view.index.as_mut().unwrap();
        let contact = index.contacts.get_mut("planung@example.org").unwrap();
        contact.first_seen = "2025-01-04T08:00:00+00:00".into();
        contact.last_seen = "2026-07-30T09:00:00+00:00".into();
        let rows = text_rows(&render_buffer(&mut app, gf::WIDTH, gf::HEIGHT));
        let field = |label: &str| {
            let row = rows
                .lines()
                .find(|row| row.contains(&format!("│ {label} ")))
                .unwrap_or_else(|| panic!("no {label} in\n{rows}"));
            let value = row.split_once(label).unwrap().1;
            value.trim_matches(['│', ' ']).to_string()
        };
        assert_eq!(field("first seen"), "4 Jan 2025");
        assert_eq!(field("last seen"), "Yesterday");

        let mut app = gf::contacts_fixture();
        let index = app.contacts_view.index.as_mut().unwrap();
        let contact = index.contacts.get_mut("planung@example.org").unwrap();
        contact.last_seen = "2026-07-31T08:00:00+00:00".into();
        let rows = text_rows(&render_buffer(&mut app, gf::WIDTH, gf::HEIGHT));
        assert!(rows.contains("last seen    Today"), "{rows}");
    }

    /// The status line names the view's keys in the mail view's short words.
    #[test]
    fn the_status_line_hints_in_the_mail_views_short_words() {
        let mut app = gf::contacts_fixture();
        let buffer = render_buffer(&mut app, 300, gf::HEIGHT);
        let row = gf::row_text(&buffer, gf::HEIGHT - 1);
        for hint in [
            "j/k Navigate",
            "/ Search",
            "Enter / n Compose",
            "v vCard",
            "c Copy",
            "r Refresh",
            "Space Views",
        ] {
            assert!(
                row.contains(&format!("  {hint}  ")) || row.trim_end().ends_with(hint),
                "{hint:?} in {row}"
            );
        }
    }

    /// The `g` leader names its continuation, as the mail view's names its
    /// own, and the help keeps the one `gg / G` row.
    #[test]
    fn the_g_leader_hints_its_jump_as_the_mail_views_does() {
        use crossterm::event::{KeyCode, KeyEvent};
        let mut app = gf::contacts_fixture();
        app.handle_key(KeyEvent::from(KeyCode::Char('g')));
        let buffer = render_buffer(&mut app, 300, gf::HEIGHT);
        let row = gf::row_text(&buffer, gf::HEIGHT - 1);
        assert!(row.contains("  gg Jump to top"), "{row}");
        let sections = crate::app::help_sections();
        let (_, contacts) = sections
            .iter()
            .find(|(title, _)| *title == "CONTACTS")
            .expect("a CONTACTS section");
        let keys: Vec<&str> = contacts.iter().map(|(keys, _)| *keys).collect();
        assert!(
            keys.contains(&"gg / G") && !keys.contains(&"gg"),
            "{keys:?}"
        );
    }

    /// Each field of the detail pane sets its value apart from its label,
    /// and the values start in one column: the longest label, `interactions`,
    /// ran into its value when the column was narrower than it. The labels
    /// are lower case, as the reader's and the event card's are.
    #[test]
    fn the_detail_fields_set_their_values_apart_in_one_column() {
        let mut app = gf::contacts_fixture();
        let rows = text_rows(&render_buffer(&mut app, gf::WIDTH, gf::HEIGHT));
        let fields = [
            ("email", "planung@example.org"),
            ("interactions", "sent-to 12, cc 3, received 20"),
            ("first seen", "4 Jan"),
            ("last seen", "Tue"),
        ];
        let mut columns = Vec::new();
        for (label, value) in fields {
            let row = rows
                .lines()
                .find(|row| row.contains(&format!("│ {label}")))
                .unwrap_or_else(|| panic!("no {label} field in\n{rows}"));
            let (before, after) = row
                .split_once(label)
                .map(|(before, after)| (before, after.trim_end_matches(['│', ' '])))
                .unwrap();
            let gap = after.len() - after.trim_start().len();
            assert!(gap >= 1, "{label} runs into its value: {row}");
            assert_eq!(after.trim_start(), value, "{row}");
            columns.push(before.chars().count() + label.len() + gap);
        }
        assert!(
            columns.iter().all(|column| *column == columns[0]),
            "the values start in one column: {columns:?}"
        );
    }

    /// At 80 columns the interaction totals do not fit on one row of the
    /// details card: the value wraps under its column and all three counts
    /// show (PERSO-429).
    #[test]
    fn the_three_interaction_totals_show_at_80_columns() {
        let mut app = gf::contacts_fixture();
        let contact = app.selected_contact().expect("a contact").clone();
        let text = text_rows(&render_buffer(&mut app, 80, 24));
        for count in [
            format!("sent-to {}", contact.sent_to),
            format!("cc {}", contact.sent_cc),
            format!("received {}", contact.received),
        ] {
            assert!(text.contains(&count), "{count:?}:\n{text}");
        }
    }
}
