//! Compose wizard overlay: 4-field form (To/Cc/Bcc/Subject) with live
//! contact autocomplete under the focused address field.

use ratatui::layout::{Alignment, Constraint, Direction, Flex, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;

use super::super::app::{App, ComposeField, ComposeMode, ComposeWizard};
use super::super::glyphs;
use super::super::theme;
use super::widgets::{render_panel_edge, render_panel_shell};

pub(super) fn render_compose_wizard(app: &mut App, frame: &mut Frame, area: Rect) {
    let Some(wizard) = app.compose_wizard() else {
        return;
    };

    // Two columns wider than the frame it had, so the panel's padding leaves
    // the content its width.
    let overlay_width = (area.width * 7 / 10 + 2)
        .max(52)
        .min(area.width.saturating_sub(2));
    let overlay_height = (area.height * 80 / 100)
        .max(20)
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

    let title = match &wizard.mode {
        ComposeMode::New => " Compose ".to_string(),
        ComposeMode::Forward {
            as_attachment: false,
            ..
        } => " Forward ".to_string(),
        ComposeMode::SearchForward(forward) if !forward.as_attachment => " Forward ".to_string(),
        ComposeMode::Forward {
            as_attachment: true,
            ..
        }
        | ComposeMode::SearchForward(_) => " Forward as attachment ".to_string(),
        ComposeMode::EditDraft { .. } => " Edit recipients ".to_string(),
    };

    let arrows = format!("{}{}", glyphs::ARROW_UP.get(), glyphs::ARROW_DOWN.get());
    let hint = if wizard.focus == ComposeField::Signature {
        format!(
            " {arrows}/Ctrl+n/Ctrl+p: pick signature | e: edit in $EDITOR | Tab: next field | Esc: cancel "
        )
    } else if wizard.focus == ComposeField::Body {
        " Enter: newline | Ctrl+g: submit | Tab: next field | Esc: cancel ".to_string()
    } else if wizard.focus == ComposeField::Subject {
        if wizard.has_body_field() {
            " Enter: next field | Ctrl+g: submit | Tab: next field | Esc: cancel ".to_string()
        } else {
            " Enter: submit | Ctrl+g: submit | Tab: next field | Esc: cancel ".to_string()
        }
    } else if !wizard.suggestions.is_empty() {
        format!(" {arrows}/Ctrl+p/Ctrl+n: pick | Enter: accept | Tab: next field | Esc: cancel ")
    } else {
        " Tab: next field | Enter: next | Ctrl+g: submit | Esc: cancel ".to_string()
    };

    let Some(inner) = render_panel_shell(frame, overlay_area, Some(&title)) else {
        return;
    };
    render_panel_edge(
        frame,
        overlay_area,
        false,
        Line::from(Span::styled(
            hint,
            Style::default().fg(theme::active().text_muted),
        ))
        .alignment(Alignment::Center),
    );

    // Layout: five field rows (2 lines each = label + input) then suggestions list.
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Length(2),
            Constraint::Length(2),
            Constraint::Length(2),
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .split(inner);

    render_field(wizard, frame, chunks[0], ComposeField::To);
    render_field(wizard, frame, chunks[1], ComposeField::Cc);
    render_field(wizard, frame, chunks[2], ComposeField::Bcc);
    render_field(wizard, frame, chunks[3], ComposeField::Subject);
    render_field(wizard, frame, chunks[4], ComposeField::Signature);

    // Separator line.
    let sep = Line::from(Span::styled(
        glyphs::RULE.get().repeat(chunks[5].width as usize),
        Style::default().fg(theme::active().text_faint),
    ));
    frame.render_widget(Paragraph::new(sep), chunks[5]);

    // The bottom area shows contact suggestions while an address field is
    // focused; otherwise, in a New compose, it hosts the inline body editor
    // (#0097). Forward / EditDraft keep the old Subject placeholder.
    if !wizard.focus.is_address()
        && wizard.focus != ComposeField::Signature
        && wizard.has_body_field()
    {
        render_body(wizard, frame, chunks[6]);
    } else {
        render_suggestions(wizard, frame, chunks[6]);
    }
}

/// Render the multi-line inline body field (#0097) in the bottom area: a
/// `Body:` label, then the typed text wrapped to the pane width, with a cursor
/// block on the last line while focused. An empty body shows a faint hint that
/// submitting will open `$EDITOR`.
fn render_body(wizard: &ComposeWizard, frame: &mut Frame, area: Rect) {
    if area.height == 0 {
        return;
    }
    let is_focused = wizard.focus == ComposeField::Body;
    let label_style = if is_focused {
        Style::default()
            .fg(theme::active().emphasis)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::active().text_muted)
    };
    let cursor_style = Style::default().fg(theme::active().accent_alt);
    let text_style = Style::default().fg(theme::active().text);
    let faint = Style::default().fg(theme::active().text_faint);

    let mut lines: Vec<Line> = vec![Line::from(Span::styled(
        format!("{:>7}: ", "Body"),
        label_style,
    ))];

    if wizard.body.is_empty() {
        let mut spans = Vec::new();
        if is_focused {
            spans.push(Span::styled(glyphs::BLOCK_CURSOR.get(), cursor_style));
        }
        spans.push(Span::styled(
            "  Type a short message, or leave empty to open $EDITOR",
            faint,
        ));
        lines.push(Line::from(spans));
    } else {
        let body_lines: Vec<&str> = wizard.body.split('\n').collect();
        let last = body_lines.len().saturating_sub(1);
        for (i, bl) in body_lines.iter().enumerate() {
            let mut spans = vec![Span::styled((*bl).to_string(), text_style)];
            if is_focused && i == last {
                spans.push(Span::styled(glyphs::BLOCK_CURSOR.get(), cursor_style));
            }
            lines.push(Line::from(spans));
        }
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn render_field(wizard: &ComposeWizard, frame: &mut Frame, area: Rect, field: ComposeField) {
    let is_focused = wizard.focus == field;
    let label_style = if is_focused {
        Style::default()
            .fg(theme::active().emphasis)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::active().text_muted)
    };

    // The Signature field is a selector, not a text input: render the selected
    // name (or "(none)") without a cursor block (#0106).
    if field == ComposeField::Signature {
        render_signature_field(wizard, frame, area, label_style, is_focused);
        return;
    }

    let value = match field {
        ComposeField::To => &wizard.to,
        ComposeField::Cc => &wizard.cc,
        ComposeField::Bcc => &wizard.bcc,
        ComposeField::Subject => &wizard.subject,
        ComposeField::Signature => unreachable!("signature handled above"),
        ComposeField::Body => &wizard.body,
    };

    let label = format!("{:>7}: ", field.label());
    // The label is ASCII, 9 display cells ("    To: " etc.). Reserve a cell for
    // the cursor block on the focused field so text never overwrites it.
    let label_width = super::util::display_width(&label);
    let cursor_reserve = if is_focused { 1 } else { 0 };
    let avail = (area.width as usize)
        .saturating_sub(label_width)
        .saturating_sub(cursor_reserve);

    // Append-only editing model: the cursor is always at the end of the field,
    // so scroll the window to keep the tail visible.
    let value_text = super::util::scrolled_input_value(value, avail);

    let mut spans = vec![
        Span::styled(label, label_style),
        Span::styled(value_text, Style::default().fg(theme::active().text)),
    ];
    if is_focused {
        spans.push(Span::styled(
            glyphs::INPUT_CARET.get(),
            Style::default().fg(theme::active().accent_alt),
        ));
    }

    let label_row = Rect { height: 1, ..area };
    frame.render_widget(Paragraph::new(Line::from(spans)), label_row);
}

/// Render the Signature selector row (#0106): the label plus the selected
/// signature name framed as `< name >`, or `(none)` when the account has no
/// signatures or none is selected. No cursor block: this field is cycled, not
/// typed into.
fn render_signature_field(
    wizard: &ComposeWizard,
    frame: &mut Frame,
    area: Rect,
    label_style: Style,
    is_focused: bool,
) {
    let label = format!("{:>7}: ", "Signature");
    let selector_style = if is_focused {
        Style::default().fg(theme::active().accent_alt)
    } else {
        Style::default().fg(theme::active().text)
    };
    let faint = Style::default().fg(theme::active().text_faint);

    let mut spans = vec![Span::styled(label, label_style)];
    match wizard.signature_name.as_deref() {
        Some(name) if !wizard.available_signatures.is_empty() => {
            spans.push(Span::styled(format!("< {name} >"), selector_style));
        }
        _ => {
            spans.push(Span::styled("(none)", faint));
        }
    }

    let label_row = Rect { height: 1, ..area };
    frame.render_widget(Paragraph::new(Line::from(spans)), label_row);
}

fn render_suggestions(wizard: &ComposeWizard, frame: &mut Frame, area: Rect) {
    if area.height == 0 {
        return;
    }

    // Placeholder text when we can't show a list.
    if wizard.focus == ComposeField::Subject {
        let msg = Paragraph::new("  Press Enter to submit the draft (or Tab to go back)")
            .style(Style::default().fg(theme::active().text_muted));
        frame.render_widget(msg, area);
        return;
    }

    if wizard.focus == ComposeField::Signature {
        let text = if wizard.available_signatures.is_empty() {
            "  No signatures yet (add one as a .md file in the signatures directory)".to_string()
        } else {
            format!(
                "  {}{} to pick among {} signature(s), e to edit the selected one in $EDITOR",
                glyphs::ARROW_UP.get(),
                glyphs::ARROW_DOWN.get(),
                wizard.available_signatures.len()
            )
        };
        let msg = Paragraph::new(text).style(Style::default().fg(theme::active().text_muted));
        frame.render_widget(msg, area);
        return;
    }

    if wizard.contacts.is_none() {
        let msg = Paragraph::new(Line::from(vec![
            Span::styled("  ", Style::default()),
            Span::styled(
                "No contact cache for this account. Run ",
                Style::default().fg(theme::active().text_muted),
            ),
            Span::styled(
                "mp contacts rebuild",
                Style::default().fg(theme::active().emphasis),
            ),
            Span::styled(
                " to enable autocomplete.",
                Style::default().fg(theme::active().text_muted),
            ),
        ]));
        frame.render_widget(msg, area);
        return;
    }

    if wizard.suggestions.is_empty() {
        let msg = Paragraph::new(format!(
            "  Type to filter contacts{}",
            glyphs::ELLIPSIS.get()
        ))
        .style(Style::default().fg(theme::active().text_muted));
        frame.render_widget(msg, area);
        return;
    }

    let markers = !tier_marker(0).is_empty();
    let rows: Vec<Row> = wizard
        .suggestions
        .iter()
        .enumerate()
        .map(|(i, sug)| {
            let is_cursor = i == wizard.suggestion_idx;
            let marker = tier_marker(sug.tier);
            let marker_style = tier_marker_style(sug.tier);
            let name = if sug.display_name.is_empty() {
                Span::styled(
                    "(no name)".to_string(),
                    Style::default().fg(theme::active().text_faint),
                )
            } else {
                Span::styled(
                    sug.display_name.clone(),
                    Style::default().fg(theme::active().text),
                )
            };
            let addr = Span::styled(
                format!("<{}>", sug.address),
                Style::default().fg(theme::active().text_muted),
            );

            let cell_style = if is_cursor {
                Style::default().bg(theme::active().surface)
            } else {
                Style::default()
            };

            let mut cells = Vec::with_capacity(3);
            if markers {
                cells.push(Cell::from(Line::from(Span::styled(marker, marker_style))));
            }
            cells.push(Cell::from(Line::from(name)));
            cells.push(Cell::from(Line::from(addr)));
            Row::new(cells).style(cell_style)
        })
        .collect();

    // The plain glyph set has no tier markers: their column goes with them.
    let mut widths = Vec::with_capacity(3);
    if markers {
        widths.push(Constraint::Length(2));
    }
    widths.extend([Constraint::Percentage(45), Constraint::Percentage(55)]);
    let table = Table::new(rows, widths).column_spacing(1);

    let mut state = TableState::default();
    state.select(Some(wizard.suggestion_idx));
    frame.render_stateful_widget(table, area, &mut state);
}

fn tier_marker(tier: u8) -> &'static str {
    match tier {
        2 => glyphs::RECIPIENT_KNOWN.get(),
        1 => glyphs::RECIPIENT_SEEN.get(),
        _ => glyphs::RECIPIENT_ADDRESS.get(),
    }
}

fn tier_marker_style(tier: u8) -> Style {
    match tier {
        2 => Style::default().fg(theme::active().success),
        1 => Style::default().fg(theme::active().accent_alt),
        _ => Style::default().fg(theme::active().accent),
    }
}
