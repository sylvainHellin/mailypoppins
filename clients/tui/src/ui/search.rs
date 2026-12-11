use ratatui::layout::{Alignment, Constraint, Direction, Flex, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Padding, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

use super::super::app::{App, SearchField, SearchOverlayFocus};
use super::super::glyphs;
use super::super::theme;
use super::headers::header_line;
use super::util::truncate;
use super::widgets::{render_panel_edge, render_panel_shell};
use mp_core::parse::{readable_recipients, readable_sender};

pub(super) fn render_search_overlay(app: &mut App, frame: &mut Frame, area: Rect) {
    // Two columns wider than the frame it had, so the panel's padding leaves
    // the content its width.
    let overlay_width = (area.width * 9 / 10 + 2)
        .max(42)
        .min(area.width.saturating_sub(2));
    let overlay_height = (area.height * 85 / 100)
        .max(15)
        .min(area.height.saturating_sub(2));

    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(overlay_width)])
        .flex(Flex::Center)
        .split(area);

    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(overlay_height)])
        .flex(Flex::Center)
        .split(horizontal[0]);

    let overlay_area = vertical[0];

    let mailbox_label = &app.server_search_scope_label;

    let bottom_title = if let Some(ref status) = app.server_search_status {
        // A ParseError renders as three lines; the footer is one, so keep the
        // first (the message) and let the caret detail sit in the log. The
        // structured status strings are single-line already.
        let first = status.lines().next().unwrap_or(status);
        format!(" {} ", first)
    } else if app.server_search_focus == SearchOverlayFocus::List {
        // The list's own keys (#0104); navigating clears the status message
        // above, which is what uncovers this line. `S` names the order the
        // daemon echoed (PERSO-273), so the line keeps saying it.
        let order = crate::app::search_order_label(
            app.server_search_local_order,
            app.server_search_server_order,
        )
        .map(|label| format!("S: {label}"))
        .unwrap_or_else(|| "S: order".to_string());
        format!(
            " {order} | Enter: open | e: read | y: path | f: fetch | r/R: reply | w: forward | a: archive | b: browser | o/O: attach "
        )
    } else {
        " Tab/Shift+Tab: fields | Space: toggle | Enter: search | Esc: close ".to_string()
    };

    let title = format!("Server Search ({mailbox_label})");
    let Some(inner) = render_panel_shell(frame, overlay_area, Some(&title)) else {
        return;
    };
    render_panel_edge(
        frame,
        overlay_area,
        false,
        Line::from(Span::styled(
            bottom_title,
            Style::default().fg(theme::active().text_muted),
        ))
        .alignment(Alignment::Center),
    );

    // The form is nine one-line rows; results (once any) sit below it.
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(9), Constraint::Min(0)])
        .split(inner);

    let search_area = chunks[0];
    let results_area = chunks[1];

    render_search_form(app, frame, search_area);

    if app.server_search_results.is_empty() {
        let msg = if app.server_search_loading {
            "  Searching..."
        } else if app.search_form.is_blank() {
            "  Fill the form and press Enter to search"
        } else {
            "  No results"
        };
        let empty = Paragraph::new(msg).style(Style::default().fg(theme::active().text_muted));
        frame.render_widget(empty, results_area);
        return;
    }

    let show_right = results_area.width >= 60;
    if show_right {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
            .split(results_area);
        render_search_results_list(app, frame, cols[0]);

        let right_panels = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(6), Constraint::Min(0)])
            .split(cols[1]);
        render_search_result_headers(app, frame, right_panels[0]);
        render_search_result_body(app, frame, right_panels[1]);
    } else {
        render_search_results_list(app, frame, results_area);
    }
}

/// The Outlook-shape search form (#0086b): a scope toggle, four text fields,
/// two date fields, an attachment toggle, and the raw-grammar Advanced line.
/// A non-blank Advanced line greys the structured fields (it takes over).
fn render_search_form(app: &App, frame: &mut Frame, area: Rect) {
    let advanced_active = app.search_form.advanced_active();
    let focused = match app.server_search_focus {
        SearchOverlayFocus::Field(f) => Some(f),
        SearchOverlayFocus::List => None,
    };

    let order = [
        SearchField::Scope,
        SearchField::From,
        SearchField::To,
        SearchField::Subject,
        SearchField::Keywords,
        SearchField::After,
        SearchField::Before,
        SearchField::Attachment,
        SearchField::Advanced,
    ];

    for (i, field) in order.iter().enumerate() {
        if i as u16 >= area.height {
            break;
        }
        let row = Rect {
            y: area.y + i as u16,
            height: 1,
            ..area
        };
        // A structured field is greyed (disabled) while Advanced is active;
        // Advanced itself is never greyed.
        let greyed = advanced_active && !matches!(field, SearchField::Advanced);
        render_search_field(app, frame, row, *field, focused == Some(*field), greyed);
    }
}

fn render_search_field(
    app: &App,
    frame: &mut Frame,
    area: Rect,
    field: SearchField,
    is_focused: bool,
    greyed: bool,
) {
    let theme = theme::active();
    let label_style = if greyed {
        Style::default().fg(theme.text_faint)
    } else if is_focused {
        Style::default()
            .fg(theme.emphasis)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text_muted)
    };
    let value_style = if greyed {
        Style::default().fg(theme.text_faint)
    } else {
        Style::default().fg(theme.text)
    };

    let label = format!("{:>10}: ", field.label());
    let label_width = super::util::display_width(&label);

    // The two toggles show their state instead of a text cursor.
    let value_owned: String = match field {
        SearchField::Scope => app.search_form.scope.0.label().to_string(),
        SearchField::Attachment => {
            if app.search_form.attachment {
                "[x] has attachment".to_string()
            } else {
                "[ ] has attachment".to_string()
            }
        }
        SearchField::From => app.search_form.from.clone(),
        SearchField::To => app.search_form.to.clone(),
        SearchField::Subject => app.search_form.subject.clone(),
        SearchField::Keywords => app.search_form.keywords.clone(),
        SearchField::After => app.search_form.after.clone(),
        SearchField::Before => app.search_form.before.clone(),
        SearchField::Advanced => app.search_form.advanced.clone(),
    };

    let is_toggle = matches!(field, SearchField::Scope | SearchField::Attachment);
    let cursor_reserve = if is_focused && !is_toggle { 1 } else { 0 };
    let avail = (area.width as usize)
        .saturating_sub(label_width)
        .saturating_sub(cursor_reserve);
    let value_text = super::util::scrolled_input_value(&value_owned, avail);

    let mut spans = vec![
        Span::styled(label, label_style),
        Span::styled(value_text, value_style),
    ];
    // A focused text field shows the input caret; a focused toggle shows a
    // marker so focus is still visible without a fake cursor.
    if is_focused && !is_toggle {
        spans.push(Span::styled(
            glyphs::INPUT_CARET.get(),
            Style::default().fg(theme.accent_alt),
        ));
    } else if is_focused && is_toggle {
        spans.push(Span::styled(
            format!("  {} space", glyphs::TOGGLE_FOCUS.get()),
            Style::default().fg(theme.accent),
        ));
    }
    // A placeholder hint on an empty, unfocused Advanced line.
    if field == SearchField::Advanced && value_owned.is_empty() && !is_focused {
        spans.push(Span::styled(
            format!("from:x (a OR b) has:attachment {}", glyphs::ELLIPSIS.get()),
            Style::default().fg(theme.text_faint),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The rule in `overlay_rule` above a part of the search panel (the results,
/// the hit's headers, its body), its title in muted text; the rule takes the
/// focus colour while the part has the focus.
fn rule_block(title: Option<&str>, focused: bool) -> Block<'_> {
    let theme = theme::active();
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(if focused {
            theme.border_focused
        } else {
            theme.overlay_rule
        }))
        .title_style(Style::default().fg(theme.text_muted));
    match title {
        Some(title) => block.title(title),
        None => block,
    }
}

fn render_search_results_list(app: &App, frame: &mut Frame, area: Rect) {
    let list_focus = app.server_search_focus == SearchOverlayFocus::List;
    let show_mailbox_col = app.server_search_scope_label == "All";

    let block = rule_block(None, list_focus);

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let available_width = inner.width as usize;
    let date_width = 10;
    let mb_width = if show_mailbox_col { 8 } else { 0 };
    let contact_width = 15.min(available_width.saturating_sub(date_width + mb_width + 10));
    let subject_width = available_width.saturating_sub(
        date_width + mb_width + contact_width + 2 + if show_mailbox_col { 1 } else { 0 },
    );

    let mut header_cells =
        vec![Cell::from("DATE").style(Style::default().fg(theme::active().text_muted))];
    if show_mailbox_col {
        header_cells
            .push(Cell::from("MAILBOX").style(Style::default().fg(theme::active().text_muted)));
    }
    header_cells.push(Cell::from("CONTACT").style(Style::default().fg(theme::active().text_muted)));
    header_cells.push(Cell::from("SUBJECT").style(Style::default().fg(theme::active().text_muted)));
    let header = Row::new(header_cells);

    let rows: Vec<Row> = app
        .server_search_results
        .iter()
        .enumerate()
        .map(|(i, result)| {
            let is_cursor = list_focus && i == app.server_search_index;
            let contact = truncate(&readable_sender(&result.entry.from), contact_width);
            let subject_prefix = if result.entry.has_attachments {
                glyphs::ATTACHMENT.lead()
            } else {
                String::new()
            };
            let subject = truncate(
                &format!("{}{}", subject_prefix, result.entry.subject),
                subject_width,
            );

            let style = if is_cursor {
                Style::default()
                    .bg(theme::active().surface)
                    .fg(theme::active().selection)
            } else {
                Style::default().fg(theme::active().text)
            };

            let mut cells = vec![Cell::from(result.entry.date_display.clone())];
            if show_mailbox_col {
                cells.push(
                    Cell::from(truncate(&result.source_label, mb_width))
                        .style(Style::default().fg(theme::active().text_faint)),
                );
            }
            cells.push(Cell::from(contact));
            cells.push(Cell::from(subject));

            Row::new(cells).style(style)
        })
        .collect();

    let mut constraints: Vec<Constraint> = vec![Constraint::Length(date_width as u16)];
    if show_mailbox_col {
        constraints.push(Constraint::Length(mb_width as u16));
    }
    constraints.push(Constraint::Length(contact_width as u16));
    constraints.push(Constraint::Min(subject_width as u16));

    let table = Table::new(rows, constraints)
        .header(header)
        .column_spacing(1);

    let mut state = TableState::default();
    if list_focus {
        state.select(Some(app.server_search_index));
    }
    frame.render_stateful_widget(table, inner, &mut state);
}

fn render_search_result_headers(app: &App, frame: &mut Frame, area: Rect) {
    let block = rule_block(Some(" Headers "), false).padding(Padding::left(1));

    let result = app.server_search_results.get(app.server_search_index);
    if result.is_none() {
        let inner = block.inner(area);
        frame.render_widget(block, area);
        frame.render_widget(
            Paragraph::new("  No email selected")
                .style(Style::default().fg(theme::active().text_muted)),
            inner,
        );
        return;
    }

    // A search hit carries its headers as stored, which a reply reads; the
    // pane shows them as a reader is shown them, quoted names unquoted.
    let entry = &result.unwrap().entry;
    let (from, to) = (readable_sender(&entry.from), readable_recipients(&entry.to));
    let cc = entry.cc.as_deref().map(readable_recipients);
    let mut lines: Vec<Line> = vec![header_line("From", &from), header_line("To", &to)];
    if let Some(cc) = cc.as_deref().filter(|cc| !cc.is_empty()) {
        lines.push(header_line("Cc", cc));
    }
    lines.push(header_line("Subject", &entry.subject));
    lines.push(header_line("Date", &entry.date_display));

    let content = Paragraph::new(lines)
        .block(block)
        .scroll((app.server_search_headers_scroll, 0));

    frame.render_widget(content, area);
}

fn render_search_result_body(app: &App, frame: &mut Frame, area: Rect) {
    let block = rule_block(Some(" Body "), false).padding(Padding::left(1));

    let result = app.server_search_results.get(app.server_search_index);
    if result.is_none() {
        frame.render_widget(block, area);
        return;
    }

    // A server-search hit renders the body it was fetched with, not one from
    // the store: the hit may not be a local message at all (see
    // `helpers::fetched_to_email_entry`).
    let content = Paragraph::new(result.unwrap().fetched.body_text.as_str())
        .style(Style::default().fg(theme::active().text))
        .block(block)
        .wrap(Wrap { trim: false })
        .scroll((app.server_search_scroll, 0));

    frame.render_widget(content, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{MessageRef, SearchResultEntry};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    /// A hit's quoted display names show unquoted and unescaped in the
    /// result row and the headers pane, while the hit keeps them as stored.
    #[test]
    fn a_hit_shows_its_quoted_names_unquoted() {
        let from = r#""Doe, \"JJ\" Jane" <jane@x.com>"#;
        let fetched = mp_core::parse::FetchedEmail {
            from: from.into(),
            to: r#""Roe, Rob" <rob@x.com>"#.into(),
            cc: Some(r#""c@x.com" <c@x.com>"#.into()),
            reply_to: None,
            bcc: None,
            subject: "Angebot".into(),
            date: "Mon, 01 Jan 2024 12:00:00 +0000".into(),
            body_text: String::new(),
            html_body: None,
            has_attachments: false,
            server_has_attachments: None,
            message_id: Some("<1@x.com>".into()),
            attachments: Vec::new(),
            flags: Default::default(),
            calendar_ics: None,
            event: None,
        };
        let entry =
            crate::helpers::fetched_to_email_entry(Some(MessageRef::new(1)), None, &fetched);
        let mut app = App::default_for_tests();
        app.server_search_results = vec![SearchResultEntry {
            entry,
            fetched,
            source_label: "INBOX".into(),
            seq: None,
            uid: None,
        }];
        let (w, h) = (100, 8);
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|frame| {
                let [list, headers] = Layout::vertical([Constraint::Length(3), Constraint::Min(0)])
                    .areas(frame.area());
                render_search_results_list(&app, frame, list);
                render_search_result_headers(&app, frame, headers);
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let text = (0..h)
            .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains(r#"From: Doe, "JJ" Jane <jane@x.com>"#),
            "{text}"
        );
        assert!(text.contains("To: Roe, Rob <rob@x.com>"), "{text}");
        assert!(text.contains("Cc: c@x.com"), "{text}");
        assert!(!text.contains('\\'), "{text}");
        assert_eq!(app.server_search_results[0].entry.from, from);
    }
}
