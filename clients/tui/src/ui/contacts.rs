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

use super::super::app::App;
use super::super::{glyphs, theme};
use super::list::{paint_row_cursor, RowCursor};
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
/// shown after its name, a fuzzy-search input line, then the ranked contact
/// list with the mail list's cursor row on the selected one. The list has
/// the focus whenever the view is up: every key of the view acts on it.
fn render_list(app: &App, frame: &mut Frame, area: Rect) {
    let cv = &app.contacts_view;
    let count = vec![Span::styled(
        cv.matches.len().to_string(),
        Style::default().fg(theme::active().text_muted),
    )];
    let block = card_titled("contacts", count, true, None);
    // The cursor fills the card's padding columns too.
    let framed = Block::bordered().inner(area);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(0)])
        .split(inner);
    let search_area = rows[0];
    let list_area = rows[1];

    // Search input line.
    let cursor = if cv.searching {
        glyphs::INPUT_CARET.get()
    } else {
        ""
    };
    let (prompt_style, query_style) = if cv.searching {
        (
            Style::default()
                .fg(theme::active().accent)
                .add_modifier(Modifier::BOLD),
            Style::default().fg(theme::active().text),
        )
    } else {
        (
            Style::default().fg(theme::active().text_faint),
            Style::default().fg(theme::active().text_muted),
        )
    };
    let cursor_reserve = super::util::display_width(cursor);
    let avail = (search_area.width as usize)
        .saturating_sub(2) // "/ " prompt
        .saturating_sub(cursor_reserve);
    let query_text = if cv.query.is_empty() && !cv.searching {
        "type / to search".to_string()
    } else {
        format!(
            "{}{}",
            super::util::scrolled_input_value(&cv.query, avail),
            cursor
        )
    };
    let search_line = Line::from(vec![
        Span::styled("/ ", prompt_style),
        Span::styled(query_text, query_style),
    ]);
    frame.render_widget(
        Paragraph::new(search_line).style(Style::default().bg(theme::active().bg)),
        search_area,
    );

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
            "No contact cache yet — press r to build the index.",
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
    let name_w = list_area.width.saturating_sub(2) as usize;
    let height = usize::from(list_area.height);
    // The window scrolls just far enough to keep the cursor on its last row.
    let first = (cv.list_index + 1).saturating_sub(height);
    let text = Style::default().fg(theme::active().text);
    let buf = frame.buffer_mut();
    for (i, addr) in cv.matches.iter().enumerate().skip(first).take(height) {
        let y = list_area.y + (i - first) as u16;
        if i == cv.list_index {
            let fill = Rect::new(framed.x, y, framed.width, 1);
            paint_row_cursor(buf, fill, RowCursor::Focused);
        }
        let label = match index.contacts.get(addr) {
            Some(c) if !c.display_name.trim().is_empty() => {
                format!("{} <{}>", c.display_name, c.address)
            }
            _ => addr.clone(),
        };
        buf.set_stringn(
            list_area.x,
            y,
            truncate(&label, name_w),
            usize::from(list_area.width),
            text,
        );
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
    let fields = [
        ("Email", contact.address.clone()),
        (
            "Interactions",
            format!(
                "sent-to {}, cc {}, received {}",
                contact.sent_to, contact.sent_cc, contact.received
            ),
        ),
        ("First seen", short_date(&contact.first_seen)),
        ("Last seen", short_date(&contact.last_seen)),
    ];
    // The values start in one column, a cell past the longest label, so no
    // label runs into its value.
    let label_width = fields
        .iter()
        .map(|(label, _)| label.len())
        .max()
        .unwrap_or(0)
        + 1;

    let mut lines: Vec<Line> = vec![
        Line::from(Span::styled(
            name.clone(),
            Style::default()
                .fg(theme::active().heading)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];
    lines.extend(fields.into_iter().map(|(label, value)| {
        Line::from(vec![
            Span::styled(format!("{label:<label_width$}"), label_style),
            Span::styled(value, value_style),
        ])
    }));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Enter compose · v vCard · r refresh",
        Style::default().fg(theme::active().text_muted),
    )));
    // Clamp to the pane height.
    lines.truncate(inner.height as usize);
    frame.render_widget(
        Paragraph::new(lines).style(Style::default().bg(theme::active().bg)),
        inner,
    );
}

/// Trim an RFC-3339 timestamp down to its `YYYY-MM-DD` date, or pass through
/// if it does not look like one.
fn short_date(ts: &str) -> String {
    ts.split('T').next().unwrap_or(ts).to_string()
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
            .position(|row| row.contains("Planung M\u{fc}ller <planung@"))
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

    /// While the search line has the keyboard, its caret is the input
    /// caret every other prompt draws, not an underscore.
    #[test]
    fn the_search_caret_is_the_input_caret() {
        let mut app = gf::contacts_fixture();
        app.contacts_view.searching = true;
        app.contacts_view.query = "an".to_string();
        let rows = text_rows(&render_buffer(&mut app, gf::WIDTH, gf::HEIGHT));
        let caret = format!("/ an{}", glyphs::INPUT_CARET.get());
        assert!(rows.contains(&caret), "{rows}");
    }

    /// Each field of the detail pane sets its value apart from its label,
    /// and the values start in one column: the longest label, `Interactions`,
    /// ran into its value when the column was narrower than it.
    #[test]
    fn the_detail_fields_set_their_values_apart_in_one_column() {
        let mut app = gf::contacts_fixture();
        let rows = text_rows(&render_buffer(&mut app, gf::WIDTH, gf::HEIGHT));
        let fields = [
            ("Email", "planung@example.org"),
            ("Interactions", "sent-to 12, cc 3, received 20"),
            ("First seen", "2026-01-04"),
            ("Last seen", "2026-07-28"),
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
}
