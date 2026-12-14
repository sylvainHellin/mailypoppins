use std::borrow::Cow;

use ratatui::layout::{Alignment, Constraint, Direction, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::super::app::{
    AccountPicker, AccountState, App, AttachmentPicker, AttachmentPickerMode, BlockChooser,
    BlockedSendersOverlay, CommandPalette, ConfirmAction, ConfirmDialog, DirPicker, DirPickerMode,
    EventForm, EventFormRow, EventRemoveOverlay, EventScopeChooser, MailboxPicker, NotesOverlay,
    PaletteRow, PersistentError, PickerPurpose, RsvpOverlay, RsvpRow, SignaturesMode,
    SignaturesOverlay, ThreadEntry, ThreadOverlay,
};
use super::super::glyphs;
use super::super::theme;
use super::util::truncate;
use super::widgets::{
    centered_modal_rect, focus_style, modal_stack_areas, pill, render_action_button,
    render_modal_shell, render_panel_edge, render_panel_rule, render_panel_shell,
    render_panel_title, PANEL_PAD_X,
};

/// Render the respond overlay (#0029, PERSO-200): Accept / Tentative /
/// Decline, a comment line, on a tentative or a decline that may propose
/// one the proposed start and end (PERSO-255), on a server event whether the
/// organizer is told, and why the last `Enter` did not answer. Opened with
/// `V`; Enter answers, Esc cancels.
pub(super) fn render_rsvp_overlay(overlay: &RsvpOverlay, frame: &mut Frame, area: Rect) {
    let height = 10
        + u16::from(overlay.server)
        + 2 * u16::from(overlay.proposing())
        + u16::from(overlay.error.is_some());
    let Some((_, inner)) = render_modal_shell(frame, area, 60, height) else {
        return;
    };

    let stack = modal_stack_areas(inner, 0, 1);
    let inner_width = inner.width as usize;
    let normal = Style::default().fg(theme::active().text);
    let focused = focus_style(theme::active());
    let muted = Style::default().fg(theme::active().text_muted);

    let mut lines = vec![
        Line::from(Span::styled(
            truncate(&overlay.summary, inner_width),
            Style::default()
                .fg(theme::active().accent)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];

    let choices = ["Accept", "Tentative", "Decline"];
    for (i, label) in choices.iter().enumerate() {
        let chosen = i == overlay.selected;
        let marker = if chosen {
            format!("{} ", glyphs::CHOSEN.get())
        } else {
            "  ".to_string()
        };
        let style = if overlay.row == RsvpRow::Choice(i) {
            focused
        } else if chosen {
            normal.add_modifier(Modifier::BOLD)
        } else {
            normal
        };
        lines.push(Line::from(Span::styled(format!("{marker}{label}"), style)));
    }

    // While typing, a text row shows its tail so the caret stays in view;
    // otherwise its start, cut with an ellipsis, or what an empty one means.
    let text_row = |row: RsvpRow, prefix: &str, text: &str, empty: &str| {
        let typing = overlay.row == row;
        let avail = inner_width.saturating_sub(prefix.chars().count());
        let shown = if typing {
            super::util::scrolled_input_value(
                &format!("{text}{}", glyphs::INPUT_CARET.get()),
                avail,
            )
        } else if text.is_empty() {
            empty.to_string()
        } else {
            truncate(text, avail)
        };
        Line::from(vec![
            Span::styled(prefix.to_string(), if typing { focused } else { muted }),
            Span::styled(shown, if typing { focused } else { normal }),
        ])
    };
    lines.push(text_row(
        RsvpRow::Comment,
        "  Comment: ",
        &overlay.comment,
        "(none)",
    ));
    if overlay.proposing() {
        lines.push(text_row(
            RsvpRow::ProposeStart,
            "  Propose: ",
            &overlay.proposed_start,
            "(none: YYYY-MM-DDTHH:MM)",
        ));
        lines.push(text_row(
            RsvpRow::ProposeEnd,
            "  Until:   ",
            &overlay.proposed_end,
            "(the event's length)",
        ));
    }
    if overlay.server {
        let toggle = if overlay.send_response {
            "[x] yes"
        } else {
            "[ ] no"
        };
        let on = overlay.row == RsvpRow::SendResponse;
        lines.push(Line::from(vec![
            Span::styled("  Send response: ", if on { focused } else { muted }),
            Span::styled(toggle, if on { focused } else { normal }),
        ]));
    }
    if let Some(error) = &overlay.error {
        lines.push(Line::from(Span::styled(
            truncate(&format!("  {error}"), inner_width),
            Style::default().fg(theme::active().error),
        )));
    }

    frame.render_widget(Paragraph::new(lines), stack.content);
    if let Some(footer) = stack.footer {
        let dot = glyphs::SEPARATOR.get();
        let keys = if overlay.server {
            format!("  Enter answer {dot} Tab next {dot} Space toggle {dot} Esc cancel")
        } else {
            format!("  Enter answer {dot} Tab next {dot} Esc cancel")
        };
        frame.render_widget(Paragraph::new(Span::styled(keys, muted)), footer);
    }
}

/// Render the event form (PERSO-255, `n` in the Calendar view): one row
/// per field, the cursor row highlighted, the availability rows of its
/// people on its day, the first problem with the fields as typed (or the
/// daemon's refusal) under them, and the keys. The problem line and the
/// keys keep their own bottom rows, and the availability rows get only the
/// height the fields leave, so a short terminal hides rows, never them.
/// A terminal too short for every field (80x24 has room for the title and
/// fifteen lines) still keeps one line for the availability, its count of
/// the rows, and shows a window of the fields that holds the cursor row, an
/// arrow after the title telling which way the hidden ones lie.
pub(super) fn render_event_form(
    form: &EventForm,
    availability: &crate::app::Availability,
    frame: &mut Frame,
    area: Rect,
) {
    let rows = form.rows();
    let wanted =
        super::availability::availability_lines(form, availability, usize::MAX, usize::MAX).len();
    // Title and blank, the fields, a blank and the availability, a blank,
    // the problem line, the keys and the two borders.
    let gap = usize::from(wanted > 0);
    let height = (rows.len() + 7 + gap + wanted) as u16;
    let Some((_, inner)) = render_modal_shell(frame, area, 72, height) else {
        return;
    };
    let stack = modal_stack_areas(inner, 0, 1);
    let [body, problem_row] = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(0), Constraint::Length(1)])
        .areas(stack.content);
    let width = inner.width as usize;
    let normal = Style::default().fg(theme::active().text);
    let focused = focus_style(theme::active());
    let muted = Style::default().fg(theme::active().text_muted);

    let title = match (&form.editing, &form.transaction_id) {
        (Some(edit), _) if !edit.is_organizer => "Edit event (your reminder and show-as)",
        (Some(_), _) if form.scope() == Some("series") => "Edit the whole series",
        (Some(_), _) if form.scope() == Some("occurrence") => "Edit this occurrence",
        (Some(_), _) => "Edit event",
        (None, Some(_)) => "New event (retry)",
        (None, None) => "New event",
    };
    let mut fields: Vec<Line> = Vec::with_capacity(rows.len());
    let cursor = rows.iter().position(|row| *row == form.row).unwrap_or(0);
    let switch = |on: bool| if on { "[x]" } else { "[ ]" };
    let choice = |value: String| {
        format!(
            "{} {value} {}",
            glyphs::CHOICE_LEFT.get(),
            glyphs::CHOICE_RIGHT.get()
        )
    };
    for row in rows {
        let on = form.row == row;
        let (label, value) = match row {
            // An edit keeps the event in its calendar.
            EventFormRow::Calendar if form.editing.is_some() => ("Calendar", form.chosen().label()),
            EventFormRow::Calendar => ("Calendar", choice(form.chosen().label())),
            EventFormRow::Title => ("Title", form.title.clone()),
            EventFormRow::AllDay => ("All day", switch(form.all_day).to_string()),
            EventFormRow::Date => ("Date", form.date.clone()),
            EventFormRow::Start => ("Start", form.start.clone()),
            EventFormRow::End if form.all_day => ("Last day", form.end.clone()),
            EventFormRow::End => ("End", form.end.clone()),
            EventFormRow::Location => ("Location", form.location.clone()),
            EventFormRow::To => ("Attendees", form.to.clone()),
            EventFormRow::Optional => ("Optional", form.optional.clone()),
            EventFormRow::Rooms => ("Rooms", form.rooms.clone()),
            EventFormRow::Teams if form.editing.as_ref().is_some_and(|e| e.online) => {
                ("Teams", "[x] (stays on)".to_string())
            }
            EventFormRow::Teams => ("Teams", switch(form.teams).to_string()),
            EventFormRow::Reminder => ("Reminder", form.reminder.clone()),
            EventFormRow::ShowAs => ("Show as", choice(form.show_as_label().to_string())),
            EventFormRow::Repeat if form.scope() == Some("occurrence") => {
                ("Repeats", form.repeat_label())
            }
            EventFormRow::Repeat => ("Repeats", choice(form.repeat_label())),
            EventFormRow::Every => ("Every", form.every.clone()),
            EventFormRow::RepeatOn => ("On", form.repeat_on.clone()),
            EventFormRow::Ends => ("Ends", form.ends.clone()),
            EventFormRow::Description => {
                let first = form.body.lines().next().unwrap_or_default();
                let more = form.body.lines().count().saturating_sub(1);
                let value = match (first.is_empty(), more) {
                    (true, _) => "(none; Enter edits in $EDITOR)".to_string(),
                    (false, 0) => first.to_string(),
                    (false, n) => format!("{first} (+{n} lines)"),
                };
                ("Description", value)
            }
        };
        let prefix = format!("  {label:<13}");
        let avail = width.saturating_sub(prefix.chars().count());
        let shown = if on && row.is_text() {
            super::util::scrolled_input_value(
                &format!("{value}{}", glyphs::INPUT_CARET.get()),
                avail,
            )
        } else if value.is_empty() {
            match row {
                EventFormRow::Reminder if form.editing.is_some() => "(none)".to_string(),
                EventFormRow::Reminder => "(the mailbox default; minutes or none)".to_string(),
                EventFormRow::End if form.all_day => "(one day)".to_string(),
                EventFormRow::RepeatOn => "(its own weekday; Mo, We, ...)".to_string(),
                EventFormRow::Ends => "(never; a last day or a number of times)".to_string(),
                _ => String::new(),
            }
        } else {
            truncate(&value, avail)
        };
        let value_style = if on {
            focused
        } else if value.is_empty() {
            muted
        } else {
            normal
        };
        fields.push(Line::from(vec![
            Span::styled(prefix, if on { focused } else { muted }),
            Span::styled(shown, value_style),
        ]));
    }
    // The availability takes what the fields leave of the body; the blank
    // lines around it go first when the terminal is short, then the one
    // under the title. Shorter still, the availability keeps one line for
    // the count of its rows and the fields show the window of them that
    // holds the cursor.
    let height = body.height as usize;
    let reserve = usize::from(wanted > 0);
    let blank_under_title = 2 + fields.len() + reserve <= height;
    let room = height.saturating_sub(1 + reserve);
    let (first, last) = if blank_under_title || fields.len() <= room {
        (0, fields.len())
    } else {
        let first = (cursor + 1).saturating_sub(room);
        (first, first + room)
    };
    let mut heading = vec![Span::styled(
        title,
        Style::default()
            .fg(theme::active().accent)
            .add_modifier(Modifier::BOLD),
    )];
    let hidden = match (first > 0, last < fields.len()) {
        (true, true) => Some(glyphs::ARROW_UP_DOWN),
        (true, false) => Some(glyphs::ARROW_UP),
        (false, true) => Some(glyphs::ARROW_DOWN),
        (false, false) => None,
    };
    if let Some(arrow) = hidden {
        heading.push(Span::styled(
            format!("  {} more fields", arrow.get()),
            muted,
        ));
    }
    let mut lines = vec![Line::from(heading)];
    if blank_under_title {
        lines.push(Line::from(""));
    }
    lines.extend(fields.drain(first..last));
    let spare = height.saturating_sub(lines.len());
    let available = super::availability::availability_lines(form, availability, width, spare);
    let blanks = spare - available.len();
    if !available.is_empty() && blanks > 0 {
        lines.push(Line::from(""));
    }
    lines.extend(available);
    frame.render_widget(Paragraph::new(lines), body);
    let (problem, style) = match (&form.error, form.problem()) {
        (Some(error), _) => (error.clone(), Style::default().fg(theme::active().error)),
        (None, Some(problem)) => (problem, Style::default().fg(theme::active().warning)),
        (None, None) => (format!("Times in {}", form.zone), muted),
    };
    frame.render_widget(
        Paragraph::new(Span::styled(
            format!("  {}", truncate(&problem, width.saturating_sub(2))),
            style,
        )),
        problem_row,
    );
    if let Some(footer) = stack.footer {
        let dot = glyphs::SEPARATOR.get();
        let action = if form.editing.is_some() {
            "save"
        } else {
            "create"
        };
        let keys = format!(
            "  Enter {action} {dot} Tab next {dot} Space toggle {dot} {}/{} choose {dot} Esc cancel",
            glyphs::ARROW_LEFT.get(),
            glyphs::ARROW_RIGHT.get()
        );
        frame.render_widget(Paragraph::new(Span::styled(keys, muted)), footer);
    }
}

/// Render the scope chooser `E` and `D` open on an occurrence of a series
/// (PERSO-255): this occurrence, selected by default, or the whole series,
/// each with its key.
pub(super) fn render_event_scope(chooser: &EventScopeChooser, frame: &mut Frame, area: Rect) {
    let Some((_, inner)) = render_modal_shell(frame, area, 52, 9) else {
        return;
    };
    let stack = modal_stack_areas(inner, 0, 1);
    let width = inner.width as usize;
    let focused = focus_style(theme::active());
    let normal = Style::default().fg(theme::active().text);
    let muted = Style::default().fg(theme::active().text_muted);
    let title = if chooser.remove {
        "Cancel or delete a recurring event"
    } else {
        "Edit a recurring event"
    };
    let mut lines = vec![
        Line::from(Span::styled(
            title,
            Style::default()
                .fg(theme::active().accent)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            truncate(&chooser.event.summary, width),
            normal,
        )),
        Line::from(""),
    ];
    for (series, label, key) in [
        (false, "This occurrence", "o"),
        (true, "The whole series", "s"),
    ] {
        let on = chooser.series == series;
        let mark = format!("({})", if on { glyphs::BULLET.get() } else { " " });
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {mark} {label:<20}"),
                if on { focused } else { normal },
            ),
            Span::styled(key, muted),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), stack.content);
    if let Some(footer) = stack.footer {
        frame.render_widget(
            Paragraph::new(Span::styled(
                format!(
                    "  o/s choose {dot} Enter take {dot} Esc keep",
                    dot = glyphs::SEPARATOR.get()
                ),
                muted,
            )),
            footer,
        );
    }
}

/// Render the `D` confirmation (PERSO-255): a cancel names how many people
/// it tells and takes a comment for them; a delete says it tells nobody.
/// One opened again after a failure says why under it, wrapped.
pub(super) fn render_event_remove(overlay: &EventRemoveOverlay, frame: &mut Frame, area: Rect) {
    // The modal's inner width, as `render_modal_shell` will size it: 62 or
    // the area less its margin, less the padding.
    let inner_width = 62.min(area.width.saturating_sub(2)).saturating_sub(4) as usize;
    let error = overlay
        .error
        .as_deref()
        .map(|why| wrap_words(why, inner_width, 3))
        .unwrap_or_default();
    let extra = if error.is_empty() {
        0
    } else {
        error.len() as u16 + 1
    };
    let height = if overlay.cancel { 9 } else { 8 } + extra;
    let Some((_, inner)) = render_modal_shell(frame, area, 60, height) else {
        return;
    };
    let stack = modal_stack_areas(inner, 0, 1);
    let width = inner.width as usize;
    let normal = Style::default().fg(theme::active().text);
    let focused = focus_style(theme::active());
    let muted = Style::default().fg(theme::active().text_muted);
    let title = match (overlay.cancel, overlay.scope.as_deref()) {
        (true, Some("series")) => "Cancel the whole series?",
        (true, Some("occurrence")) => "Cancel this occurrence?",
        (true, _) => "Cancel the meeting?",
        (false, Some("series")) => "Delete the whole series?",
        (false, Some("occurrence")) => "Delete this occurrence?",
        (false, _) => "Delete the event?",
    };
    let mut lines = vec![
        state_title(title, theme::active().error),
        Line::from(""),
        Line::from(Span::styled(truncate(&overlay.summary, width), normal)),
    ];
    if overlay.cancel {
        let people = match overlay.attendees {
            1 => "its attendee".to_string(),
            n => format!("its {n} attendees"),
        };
        lines.push(Line::from(Span::styled(
            format!("The server sends {people} the cancellation."),
            muted,
        )));
        let prefix = "Comment: ";
        let avail = width.saturating_sub(prefix.len());
        lines.push(Line::from(vec![
            Span::styled(prefix, focused),
            Span::styled(
                super::util::scrolled_input_value(
                    &format!("{}{}", overlay.comment, glyphs::INPUT_CARET.get()),
                    avail,
                ),
                focused,
            ),
        ]));
    } else {
        lines.push(Line::from(Span::styled("The server tells nobody.", muted)));
    }
    if !error.is_empty() {
        lines.push(Line::from(""));
        let style = Style::default().fg(theme::active().error);
        lines.extend(
            error
                .into_iter()
                .map(|row| Line::from(Span::styled(row, style))),
        );
    }
    frame.render_widget(Paragraph::new(lines), stack.content);
    if let Some(footer) = stack.footer {
        let dot = glyphs::SEPARATOR.get();
        let keys = if overlay.cancel {
            format!("  Enter cancel the meeting {dot} Esc keep it")
        } else {
            format!("  y/Enter delete {dot} n/Esc keep it")
        };
        frame.render_widget(Paragraph::new(Span::styled(keys, muted)), footer);
    }
}

/// `text` wrapped at word boundaries to `width` columns, at most `rows` of
/// them, the last one truncated when the text runs on.
fn wrap_words(text: &str, width: usize, rows: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut row = String::new();
    for word in text.split_whitespace() {
        let fits = row.is_empty()
            || super::util::display_width(&row) + 1 + super::util::display_width(word) <= width;
        if !fits {
            out.push(std::mem::take(&mut row));
        }
        if !row.is_empty() {
            row.push(' ');
        }
        row.push_str(word);
    }
    if !row.is_empty() {
        out.push(row);
    }
    if out.len() > rows {
        let rest = out.split_off(rows - 1).join(" ");
        out.push(truncate(&rest, width));
    }
    out.into_iter().map(|row| truncate(&row, width)).collect()
}

pub(super) fn render_confirm_dialog(dialog: &ConfirmDialog, frame: &mut Frame, area: Rect) {
    let Some((_, inner)) = render_modal_shell(frame, area, 40, 7) else {
        return;
    };

    let stack = modal_stack_areas(inner, 0, 1);

    let t = theme::active();
    let state = match dialog.action {
        ConfirmAction::Delete | ConfirmAction::DeleteSignature(_) => t.error,
        _ => t.warning,
    };
    let lines = vec![
        state_title(&dialog.title, state),
        Line::from(""),
        Line::from(Span::styled(
            truncate(&dialog.detail, inner.width as usize),
            Style::default().fg(theme::active().text),
        )),
    ];
    frame.render_widget(Paragraph::new(lines), stack.content);

    if let Some(footer) = stack.footer {
        frame.render_widget(
            Paragraph::new(key_pills(&[("y", "yes"), ("n", "no")])),
            footer,
        );
    }
}

/// The title of a panel that announces a state (PERSO-429): its first word,
/// the verb or the state's name, bold in `state`, the rest plain text. The
/// panel has no coloured frame, so the word carries the state, and with no
/// colour its bold still does.
fn state_title(title: &str, state: Color) -> Line<'static> {
    let t = theme::active();
    let (word, rest) = title
        .split_once(' ')
        .map_or((title, ""), |(w, _)| (w, &title[w.len()..]));
    Line::from(vec![
        Span::styled(
            word.to_string(),
            Style::default().fg(state).add_modifier(Modifier::BOLD),
        ),
        Span::styled(rest.to_string(), Style::default().fg(t.text)),
    ])
}

/// A panel's keys as neutral pills in the soft tone, each followed by its
/// action: `[ y ] yes   [ n ] no`.
fn key_pills(keys: &[(&str, &str)]) -> Line<'static> {
    let t = theme::active();
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (i, (key, label)) in keys.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("   "));
        }
        spans.extend(pill(format!(" {key} "), t.soft, t.text, false));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(t.text),
        ));
    }
    Line::from(spans)
}

pub(super) fn render_attachment_picker(picker: &AttachmentPicker, frame: &mut Frame, area: Rect) {
    let file_count = picker.files.len() as u16;
    let Some((_, inner)) = render_modal_shell(frame, area, 50, file_count + 4) else {
        return;
    };

    let is_save = picker.mode == AttachmentPickerMode::Save;

    // Header row: title + an ` esc close ` chip pushed to the right edge.
    let stack = modal_stack_areas(inner, 1, 1);
    let title = if is_save {
        "Save Attachments"
    } else {
        "Select Attachment"
    };
    frame.render_widget(
        Paragraph::new(Span::styled(
            title,
            Style::default()
                .fg(theme::active().border_focused)
                .add_modifier(Modifier::BOLD),
        )),
        stack.header,
    );
    let chip_w = 10u16.min(stack.header.width);
    let chip = Rect {
        x: stack.header.x + stack.header.width.saturating_sub(chip_w),
        y: stack.header.y,
        width: chip_w,
        height: 1,
    };
    render_action_button(
        frame,
        chip,
        Some("esc"),
        "close",
        theme::active().border_focused,
    );

    let inner_width = inner.width as usize;
    let mut lines: Vec<Line> = Vec::new();

    // Reserve space for checkbox prefix in save mode
    let name_width = if is_save {
        inner_width.saturating_sub(4)
    } else {
        inner_width
    };

    // The body's inline images follow the real attachments, tagged as such
    // (PERSO-165): a signature logo is reachable without reading as a file
    // the sender attached.
    const INLINE_TAG: &str = "  inline";
    let tag_style = Style::default().fg(theme::active().text_faint);

    for (i, path) in picker.files.iter().enumerate() {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let inline = i >= picker.inline_from;
        let width = if inline {
            name_width.saturating_sub(INLINE_TAG.len())
        } else {
            name_width
        };
        // Cut on display cells, never on bytes: a byte cut lands mid-char on
        // any non-ASCII filename and panics the draw.
        let display = truncate(&name, width);
        let tag = inline.then(|| Span::styled(INLINE_TAG, tag_style));
        let cursor_style = if i == picker.selected {
            Style::default()
                .fg(theme::active().heading)
                .bg(theme::active().surface)
        } else {
            Style::default().fg(theme::active().text)
        };

        if is_save {
            let check = if picker.selected_set.contains(&i) {
                format!("{} ", glyphs::CHECKBOX_CHECKED.get())
            } else {
                format!("{} ", glyphs::CHECKBOX_BLANK.get())
            };
            let check_style = if picker.selected_set.contains(&i) {
                Style::default().fg(theme::active().selection)
            } else {
                Style::default().fg(theme::active().text_faint)
            };
            let mut spans = vec![
                Span::styled(check, check_style),
                Span::styled(display, cursor_style),
            ];
            spans.extend(tag);
            lines.push(Line::from(spans));
        } else {
            let mut spans = vec![Span::styled(display, cursor_style)];
            spans.extend(tag);
            lines.push(Line::from(spans));
        }
    }

    frame.render_widget(Paragraph::new(lines), stack.content);

    if let Some(footer_area) = stack.footer {
        let footer = if is_save {
            "j/k nav  Space sel  ^a all  Enter confirm  Esc cancel"
        } else {
            "j/k nav  Enter open  Esc cancel"
        };
        frame.render_widget(
            Paragraph::new(Span::styled(
                footer,
                Style::default().fg(theme::active().text_muted),
            )),
            footer_area,
        );
    }
}

/// The account picker (`ga`, #0147), in the attachment picker's shape: one
/// line per account in config order with its digit, the name, `login
/// rejected` or `sync failed` when it has that problem, `current` on the
/// active account and a dot when a background account has new mail.
pub(super) fn render_account_picker(
    picker: &AccountPicker,
    accounts: &[AccountState],
    active: usize,
    frame: &mut Frame,
    area: Rect,
) {
    let Some((_, inner)) = render_modal_shell(frame, area, 50, accounts.len() as u16 + 4) else {
        return;
    };

    let stack = modal_stack_areas(inner, 1, 1);
    frame.render_widget(
        Paragraph::new(Span::styled(
            "Switch account",
            Style::default()
                .fg(theme::active().border_focused)
                .add_modifier(Modifier::BOLD),
        )),
        stack.header,
    );
    let chip_w = 10u16.min(stack.header.width);
    let chip = Rect {
        x: stack.header.x + stack.header.width.saturating_sub(chip_w),
        y: stack.header.y,
        width: chip_w,
        height: 1,
    };
    render_action_button(
        frame,
        chip,
        Some("esc"),
        "close",
        theme::active().border_focused,
    );

    const CURRENT_TAG: &str = "  current";
    let unseen_tag = format!("  {}", glyphs::UNSEEN.get());
    // The account's last sync failed (`SyncHealth::Failed`, #0071), the
    // desktop picker's warning mark, or, the cause known, the server rejected
    // its login (PERSO-296), whose sentence the sidebar carries.
    const SYNC_FAILED_TAG: &str = "  sync failed";
    const LOGIN_REJECTED_TAG: &str = "  login rejected";
    // The digit column: `1` to `9`, blank past the ninth account.
    const DIGIT_W: usize = 3;
    let inner_width = inner.width as usize;
    let selected = picker.selected.min(accounts.len().saturating_sub(1));
    let lines: Vec<Line> = accounts
        .iter()
        .enumerate()
        .map(|(i, acct)| {
            let digit = if i < 9 {
                format!("{:<DIGIT_W$}", i + 1)
            } else {
                " ".repeat(DIGIT_W)
            };
            let current = i == active;
            let runtime = runtime_tag(acct);
            let warning = if acct.credentials.is_some_and(|c| c.rejected_login.is_some()) {
                Some(LOGIN_REJECTED_TAG)
            } else if acct.sync_health.is_failed() {
                Some(SYNC_FAILED_TAG)
            } else {
                None
            };
            let tags = runtime.map_or(0, str::len)
                + warning.map_or(0, str::len)
                + if current { CURRENT_TAG.len() } else { 0 }
                + if acct.has_unseen {
                    unseen_tag.chars().count()
                } else {
                    0
                };
            let name = truncate(
                &acct.account_config.name,
                inner_width.saturating_sub(DIGIT_W + tags),
            );
            let name_style = if i == selected {
                Style::default()
                    .fg(theme::active().heading)
                    .bg(theme::active().surface)
            } else {
                Style::default().fg(theme::active().text)
            };
            let mut spans = vec![
                Span::styled(digit, Style::default().fg(theme::active().text_faint)),
                Span::styled(name, name_style),
            ];
            if let Some(tag) = runtime {
                spans.push(Span::styled(
                    tag,
                    Style::default().fg(theme::active().text_muted),
                ));
            }
            if let Some(tag) = warning {
                spans.push(Span::styled(
                    tag,
                    Style::default().fg(theme::active().warning),
                ));
            }
            if current {
                spans.push(Span::styled(
                    CURRENT_TAG,
                    Style::default().fg(theme::active().text_muted),
                ));
            }
            if acct.has_unseen {
                spans.push(Span::styled(
                    unseen_tag.clone(),
                    Style::default().fg(theme::active().unread),
                ));
            }
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), stack.content);

    if let Some(footer_area) = stack.footer {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "j/k nav  1-9 jump  Enter switch  Esc cancel",
                Style::default().fg(theme::active().text_muted),
            )),
            footer_area,
        );
    }
}

/// The header row of a picker-shaped modal: `title` on the left and an
/// ` esc close ` chip on the right edge.
fn render_modal_title(frame: &mut Frame, header: Rect, title: &str) {
    frame.render_widget(
        Paragraph::new(Span::styled(
            title.to_string(),
            Style::default()
                .fg(theme::active().border_focused)
                .add_modifier(Modifier::BOLD),
        )),
        header,
    );
    let chip_w = 10u16.min(header.width);
    let chip = Rect {
        x: header.x + header.width.saturating_sub(chip_w),
        y: header.y,
        width: chip_w,
        height: 1,
    };
    render_action_button(
        frame,
        chip,
        Some("esc"),
        "close",
        theme::active().border_focused,
    );
}

/// The block chooser (`B`, PERSO-261): the sender's address and its
/// `@domain`, the cursor row highlighted and a refused row dimmed and tagged
/// "not offered" with its reason on the line under the rows, then what a
/// block does, and the footer naming what Enter blocks.
pub(super) fn render_block_chooser(chooser: &BlockChooser, frame: &mut Frame, area: Rect) {
    let refusal = chooser.refused.iter().flatten().next();
    let Some((_, inner)) = render_modal_shell(frame, area, 60, 10 + u16::from(refusal.is_some()))
    else {
        return;
    };
    let stack = modal_stack_areas(inner, 1, 1);
    render_modal_title(frame, stack.header, "Block sender");

    const TAGS: [&str; 2] = ["  this address", "  everyone at this domain"];
    let width = inner.width as usize;
    let tags = TAGS.iter().zip(chooser.refused).map(|(tag, refused)| {
        if refused.is_some() {
            "  not offered"
        } else {
            tag
        }
    });
    // The tags line up after the longer entry.
    let column = chooser
        .entries()
        .iter()
        .map(|e| e.chars().count())
        .max()
        .unwrap_or(0)
        .min(width.saturating_sub(TAGS[1].len()));
    let mut lines: Vec<Line> = chooser
        .entries()
        .iter()
        .zip(tags)
        .enumerate()
        .map(|(i, (entry, tag))| {
            let style = if chooser.refused[i].is_some() {
                Style::default().fg(theme::active().text_faint)
            } else if i == chooser.selected {
                Style::default()
                    .fg(theme::active().heading)
                    .bg(theme::active().surface)
            } else {
                Style::default().fg(theme::active().text)
            };
            Line::from(vec![
                Span::styled(format!("{:<column$}", truncate(entry, column)), style),
                Span::styled(tag, Style::default().fg(theme::active().text_faint)),
            ])
        })
        .collect();
    if let Some(why) = refusal {
        lines.push(Line::from(Span::styled(
            truncate(&format!("Not offered: {why}."), width),
            Style::default().fg(theme::active().text_muted),
        )));
    }
    lines.push(Line::from(""));
    for sentence in [
        "Its mail in every account's Inbox moves to Junk,",
        "now and as it arrives. Unblock it with s b.",
    ] {
        lines.push(Line::from(Span::styled(
            truncate(sentence, width),
            Style::default().fg(theme::active().text_muted),
        )));
    }
    frame.render_widget(Paragraph::new(lines), stack.content);

    if let Some(footer) = stack.footer {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    "j/k choose  ",
                    Style::default().fg(theme::active().text_muted),
                ),
                Span::styled("Enter", Style::default().fg(theme::active().warning)),
                Span::styled(
                    truncate(
                        &format!(" block {}  Esc cancel", chooser.entry()),
                        width.saturating_sub(17),
                    ),
                    Style::default().fg(theme::active().text_muted),
                ),
            ])),
            footer,
        );
    }
}

/// The blocked senders (`sb`, PERSO-261): one row per entry, the cursor row
/// highlighted and kept in view, or the sentence that says how to add one.
pub(super) fn render_blocked_senders(
    overlay: &BlockedSendersOverlay,
    frame: &mut Frame,
    area: Rect,
) {
    const MAX_ROWS: usize = 15;
    let rows = overlay.entries.len().clamp(1, MAX_ROWS);
    let Some((_, inner)) = render_modal_shell(frame, area, 56, rows as u16 + 4) else {
        return;
    };
    let stack = modal_stack_areas(inner, 1, 1);
    render_modal_title(frame, stack.header, "Blocked senders");

    let width = inner.width as usize;
    let shown = (stack.content.height as usize).max(1);
    let first = overlay.selected.saturating_sub(shown - 1);
    let lines: Vec<Line> = if overlay.entries.is_empty() {
        vec![Line::from(Span::styled(
            "No blocked senders; B on a message blocks its sender",
            Style::default().fg(theme::active().text_faint),
        ))]
    } else {
        overlay
            .entries
            .iter()
            .enumerate()
            .skip(first)
            .take(shown)
            .map(|(i, entry)| {
                let style = if i == overlay.selected {
                    Style::default()
                        .fg(theme::active().heading)
                        .bg(theme::active().surface)
                } else {
                    Style::default().fg(theme::active().text)
                };
                Line::from(Span::styled(truncate(entry, width), style))
            })
            .collect()
    };
    frame.render_widget(Paragraph::new(lines), stack.content);

    if let Some(footer) = stack.footer {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "j/k nav  u unblock  Esc close",
                Style::default().fg(theme::active().text_muted),
            )),
            footer,
        );
    }
}

/// The notes of every account (`N`, PERSO-315): one row per note, its state's
/// glyph, its account, what it is on and its instruction, the cursor row kept
/// in view; under the rows the cursor note in full, its result when done; the
/// footer is the keys, or the note prompt `a` and `e` open.
pub(super) fn render_notes(overlay: &NotesOverlay, frame: &mut Frame, area: Rect) {
    const MAX_ROWS: usize = 12;
    const DETAIL_ROWS: usize = 4;
    let rows = overlay.notes.len().clamp(1, MAX_ROWS);
    let Some((_, inner)) = render_modal_shell(frame, area, 96, (rows + DETAIL_ROWS) as u16 + 5)
    else {
        return;
    };
    let stack = modal_stack_areas(inner, 1, 1);
    render_modal_title(frame, stack.header, "Notes for the agent");
    let width = inner.width as usize;
    let content = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(1),
            Constraint::Length(DETAIL_ROWS as u16 + 1),
        ])
        .split(stack.content);

    let shown = (content[0].height as usize).max(1);
    let first = overlay.selected.saturating_sub(shown - 1);
    let lines: Vec<Line> = if overlay.notes.is_empty() {
        vec![Line::from(Span::styled(
            "No notes; n on a message sets one, a here asks for a new email",
            Style::default().fg(theme::active().text_faint),
        ))]
    } else {
        overlay
            .notes
            .iter()
            .enumerate()
            .skip(first)
            .take(shown)
            .map(|(i, note)| {
                let style = if i == overlay.selected {
                    Style::default()
                        .fg(theme::active().heading)
                        .bg(theme::active().surface)
                } else if note.orphaned {
                    Style::default().fg(theme::active().text_faint)
                } else {
                    Style::default().fg(theme::active().text)
                };
                let (glyph, colour) = super::list::note_glyph(note.state);
                let on = if note.selector.is_none() {
                    "New email".to_string()
                } else if note.subject.trim().is_empty() {
                    "(no subject)".to_string()
                } else {
                    note.subject.clone()
                };
                let row = format!(
                    "{}  {on}  {}  {}",
                    note.account,
                    glyphs::SEPARATOR.get(),
                    crate::app::note_instruction(note)
                );
                Line::from(vec![
                    Span::styled(glyph, Style::default().fg(colour)),
                    Span::raw(" "),
                    Span::styled(truncate(&row, width.saturating_sub(2)), style),
                ])
            })
            .collect()
    };
    frame.render_widget(Paragraph::new(lines), content[0]);

    if let Some(note) = overlay.selected_note() {
        let muted = Style::default().fg(theme::active().text_muted);
        let text = Style::default().fg(theme::active().text);
        let mut detail: Vec<Line> = vec![Line::from("")];
        let who = if note.selector.is_none() {
            format!("A new email from {}", note.account)
        } else if note.from.trim().is_empty() {
            format!("To {}", note.to)
        } else {
            format!("From {}", note.from)
        };
        detail.push(Line::from(Span::styled(truncate(&who, width), muted)));
        detail.push(Line::from(Span::styled(
            truncate(&crate::app::note_instruction(note), width),
            text,
        )));
        let last = match (&note.result, note.orphaned) {
            (_, true) => Some("Its mail is gone; d drops the note".to_string()),
            (Some(result), _) => Some(format!("Result: {result}")),
            (None, _) if note.state == mp_protocol::note::NoteState::HandedOff => {
                Some("Handed to the agent".to_string())
            }
            _ => None,
        };
        if let Some(last) = last {
            detail.push(Line::from(Span::styled(
                truncate(&last, width),
                Style::default().fg(theme::active().success),
            )));
        }
        frame.render_widget(Paragraph::new(detail), content[1]);
    }

    if let Some(footer) = stack.footer {
        let line = match &overlay.prompt {
            Some(prompt) => super::list::note_prompt_line(prompt, width, true),
            None => Line::from(Span::styled(
                truncate(
                    &format!(
                        "j/k nav  Enter open  a new  e edit  d drop  D clear done  y copy  \
                         x send {} to agent  Esc close",
                        overlay.open_count()
                    ),
                    width,
                ),
                Style::default().fg(theme::active().text_muted),
            )),
        };
        frame.render_widget(Paragraph::new(line), footer);
    }
}

/// The account picker's runtime tag, the desktop's runtime word: `blocked`
/// when the daemon says the account's runtime cannot serve, `opening` while
/// its counts have not landed, nothing once it serves.
fn runtime_tag(acct: &crate::app::AccountState) -> Option<&'static str> {
    if acct.blocked {
        Some("  blocked")
    } else if acct.opening {
        Some("  opening")
    } else {
        None
    }
}

pub(super) fn render_dir_picker(picker: &DirPicker, frame: &mut Frame, area: Rect) {
    let dialog_width = 62u16.min(area.width.saturating_sub(2));
    let dialog_height = 20u16.min(area.height.saturating_sub(2));

    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(dialog_width)])
        .flex(Flex::Center)
        .split(area);

    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(dialog_height)])
        .flex(Flex::Center)
        .split(horizontal[0]);

    let dialog_area = vertical[0];

    let mode_label = match picker.mode {
        DirPickerMode::Zoxide => "zoxide",
        DirPickerMode::Browser => "browse",
    };
    let title = format!(" Save to ({mode_label}) ");

    let Some(block_inner) = render_panel_shell(frame, dialog_area, None) else {
        return;
    };
    // Its pill is green: the picker is where a save succeeds.
    render_panel_title(frame, dialog_area, &title, theme::active().success);

    let inner_width = block_inner.width.saturating_sub(2) as usize;

    match picker.mode {
        DirPickerMode::Zoxide => {
            // Input line + results + footer
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(1), // query input
                    Constraint::Min(0),    // results
                    Constraint::Length(1), // footer
                ])
                .split(block_inner);

            // Query input
            let avail = (chunks[0].width as usize).saturating_sub(3); // "> " + cursor
            let value = super::util::scrolled_input_value(&picker.query, avail);
            let input_spans = vec![
                Span::styled("> ", Style::default().fg(theme::active().success)),
                Span::styled(value, Style::default().fg(theme::active().text)),
                Span::styled(
                    glyphs::INPUT_CARET.get(),
                    Style::default().fg(theme::active().success),
                ),
            ];
            frame.render_widget(Paragraph::new(Line::from(input_spans)), chunks[0]);

            // Results
            let mut result_lines: Vec<Line> = Vec::new();
            if picker.zoxide_results.is_empty() {
                if !picker.zoxide_available {
                    result_lines.push(Line::from(Span::styled(
                        "zoxide not found -- press Tab to browse",
                        Style::default().fg(theme::active().text_faint),
                    )));
                } else if picker.query.is_empty() {
                    result_lines.push(Line::from(Span::styled(
                        "Type to search directories...",
                        Style::default().fg(theme::active().text_faint),
                    )));
                } else {
                    result_lines.push(Line::from(Span::styled(
                        "No matches",
                        Style::default().fg(theme::active().text_faint),
                    )));
                }
            } else {
                for (i, path) in picker.zoxide_results.iter().enumerate() {
                    let display = path.display().to_string();
                    let display = truncate(&display, inner_width);
                    let style = if i == picker.selected {
                        Style::default()
                            .fg(theme::active().heading)
                            .bg(theme::active().surface)
                    } else {
                        Style::default().fg(theme::active().text)
                    };
                    result_lines.push(Line::from(Span::styled(display, style)));
                }
            }
            frame.render_widget(Paragraph::new(result_lines), chunks[1]);

            // Footer
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    "Tab browse  Enter save  Esc cancel",
                    Style::default().fg(theme::active().text_muted),
                ))),
                chunks[2],
            );
        }
        DirPickerMode::Browser => {
            // Header (current path) + entries + footer
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(1), // current path
                    Constraint::Min(0),    // entries
                    Constraint::Length(1), // footer
                ])
                .split(block_inner);

            // Current path
            let path_str = picker.current_dir.display().to_string();
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    truncate(&path_str, inner_width),
                    Style::default()
                        .fg(theme::active().accent)
                        .add_modifier(Modifier::BOLD),
                ))),
                chunks[0],
            );

            // Entries: index 0 = "[ Save here ]", then directories
            let mut entry_lines: Vec<Line> = Vec::new();
            let save_here_style = if picker.selected == 0 {
                Style::default()
                    .fg(theme::active().success)
                    .bg(theme::active().surface)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::active().success)
            };
            entry_lines.push(Line::from(Span::styled("[ Save here ]", save_here_style)));

            for (i, dir) in picker.dir_entries.iter().enumerate() {
                let name = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| dir.display().to_string());
                let icon = glyphs::DIRECTORY.lead();
                let display = format!(
                    "{icon}{}",
                    truncate(
                        &name,
                        inner_width.saturating_sub(super::util::display_width(&icon))
                    )
                );
                let style = if i + 1 == picker.selected {
                    Style::default()
                        .fg(theme::active().heading)
                        .bg(theme::active().surface)
                } else {
                    Style::default().fg(theme::active().text)
                };
                entry_lines.push(Line::from(Span::styled(display, style)));
            }

            // Scroll the list if it's too tall
            let visible_height = chunks[1].height as usize;
            let scroll_offset = if picker.selected >= visible_height {
                picker.selected.saturating_sub(visible_height / 2)
            } else {
                0
            };

            frame.render_widget(
                Paragraph::new(entry_lines).scroll((scroll_offset as u16, 0)),
                chunks[1],
            );

            // Footer
            let footer_text = if picker.zoxide_available {
                "Tab zoxide  Enter open/save  h up  ~ home  Esc cancel"
            } else {
                "Enter open/save  h up  ~ home  Esc cancel"
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    footer_text,
                    Style::default().fg(theme::active().text_muted),
                ))),
                chunks[2],
            );
        }
    }
}

pub(super) fn render_mailbox_picker(picker: &MailboxPicker, frame: &mut Frame, area: Rect) {
    let dialog_width = 42u16.min(area.width.saturating_sub(2));
    let list_len = picker.filtered.len().max(1) as u16;
    let dialog_height = (list_len + 5).min(area.height.saturating_sub(2));

    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(dialog_width)])
        .flex(Flex::Center)
        .split(area);

    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(dialog_height)])
        .flex(Flex::Center)
        .split(horizontal[0]);

    let dialog_area = vertical[0];

    let jump = matches!(picker.purpose, PickerPurpose::Jump);
    let count = picker.msgs().len();
    let title = if jump {
        " Go to mailbox ".to_string()
    } else if count == 1 {
        " Move to ".to_string()
    } else {
        format!(" Move {count} emails to ")
    };

    let Some(block_inner) = render_panel_shell(frame, dialog_area, Some(&title)) else {
        return;
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // query input
            Constraint::Min(0),    // mailbox list
            Constraint::Length(1), // footer
        ])
        .split(block_inner);

    // Query input
    let avail = (chunks[0].width as usize).saturating_sub(3); // "> " + cursor
    let value = super::util::scrolled_input_value(&picker.query, avail);
    let input_spans = vec![
        Span::styled("> ", Style::default().fg(theme::active().border_focused)),
        Span::styled(value, Style::default().fg(theme::active().text)),
        Span::styled(
            glyphs::INPUT_CARET.get(),
            Style::default().fg(theme::active().border_focused),
        ),
    ];
    frame.render_widget(Paragraph::new(Line::from(input_spans)), chunks[0]);

    // Mailbox list
    let inner_width = block_inner.width.saturating_sub(2) as usize;
    let mut lines: Vec<Line> = Vec::new();
    if picker.filtered.is_empty() {
        lines.push(Line::from(Span::styled(
            "No matching mailbox",
            Style::default().fg(theme::active().text_faint),
        )));
    } else {
        for (pos, &cand_idx) in picker.filtered.iter().enumerate() {
            let label = &picker.candidates[cand_idx].1;
            let style = if pos == picker.selected {
                Style::default()
                    .fg(theme::active().heading)
                    .bg(theme::active().surface)
            } else {
                Style::default().fg(theme::active().text)
            };
            lines.push(Line::from(Span::styled(
                truncate(label, inner_width),
                style,
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), chunks[1]);

    // Footer
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            format!(
                "type filter  {}/{} nav  Enter {}  Esc cancel",
                glyphs::ARROW_UP.get(),
                glyphs::ARROW_DOWN.get(),
                if jump { "open" } else { "move" }
            ),
            Style::default().fg(theme::active().text_muted),
        ))),
        chunks[2],
    );
}

/// Render the signature management overlay (`cs`, #0107).
///
/// The account's signature files, the default marked with a star, over a
/// header line that is either the current default or the name prompt when one
/// is open. Modelled on [`render_mailbox_picker`]: same centred dialog, same
/// header / list / footer stack, wider because a signature name plus its
/// marker needs the room.
pub(super) fn render_signatures_overlay(
    overlay: &SignaturesOverlay,
    frame: &mut Frame,
    area: Rect,
) {
    let dialog_width = 72u16.min(area.width.saturating_sub(2));
    let list_len = overlay.names.len().max(1) as u16;
    let dialog_height = (list_len + 5).min(area.height.saturating_sub(2));

    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(dialog_width)])
        .flex(Flex::Center)
        .split(area);

    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(dialog_height)])
        .flex(Flex::Center)
        .split(horizontal[0]);

    let dialog_area = vertical[0];

    let Some(block_inner) = render_panel_shell(frame, dialog_area, Some("Signatures")) else {
        return;
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // default line, or the open name prompt
            Constraint::Min(0),    // signature list
            Constraint::Length(1), // footer
        ])
        .split(block_inner);

    // Header: the prompt owns the line while it is open, so the user always
    // sees what they are typing where the state would otherwise be shown.
    let prompt_label = match overlay.mode {
        SignaturesMode::Browse => None,
        SignaturesMode::New => Some("New name: "),
        SignaturesMode::Rename => Some("Rename to: "),
    };
    let header = match prompt_label {
        Some(label) => {
            let avail = (chunks[0].width as usize).saturating_sub(label.len() + 1);
            let value = super::util::scrolled_input_value(&overlay.input, avail);
            Line::from(vec![
                Span::styled(label, Style::default().fg(theme::active().border_focused)),
                Span::styled(value, Style::default().fg(theme::active().text)),
                Span::styled(
                    glyphs::INPUT_CARET.get(),
                    Style::default().fg(theme::active().border_focused),
                ),
            ])
        }
        None => {
            let default = overlay.default.as_deref().unwrap_or("(none)");
            Line::from(Span::styled(
                truncate(&format!("Default: {default}"), chunks[0].width as usize),
                Style::default().fg(theme::active().text_muted),
            ))
        }
    };
    frame.render_widget(Paragraph::new(header), chunks[0]);

    // The list. The star marks the account default, so "which one do I get by
    // default" is answerable without reading the header.
    let inner_width = block_inner.width.saturating_sub(2) as usize;
    let mut lines: Vec<Line> = Vec::new();
    if overlay.names.is_empty() {
        lines.push(Line::from(Span::styled(
            "No signatures yet -- press n to create one",
            Style::default().fg(theme::active().text_faint),
        )));
    } else {
        for (i, name) in overlay.names.iter().enumerate() {
            let marker = if overlay.default.as_deref() == Some(name.as_str()) {
                format!("{} ", glyphs::DEFAULT_MARK.get())
            } else {
                "  ".to_string()
            };
            let label = format!("{marker}{name}");
            let style = if i == overlay.selected && overlay.mode == SignaturesMode::Browse {
                Style::default()
                    .fg(theme::active().heading)
                    .bg(theme::active().surface)
            } else if i == overlay.selected {
                // A prompt is open: keep the row identifiable but unhighlighted,
                // since the keyboard belongs to the prompt.
                Style::default().fg(theme::active().heading)
            } else {
                Style::default().fg(theme::active().text)
            };
            lines.push(Line::from(Span::styled(
                truncate(&label, inner_width),
                style,
            )));
        }
    }
    frame.render_widget(Paragraph::new(lines), chunks[1]);

    let footer = match overlay.mode {
        SignaturesMode::Browse => {
            "j/k nav  Enter default  e edit  n new  r rename  d delete  Esc close"
        }
        SignaturesMode::New | SignaturesMode::Rename => "Enter confirm  Esc cancel",
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            footer,
            Style::default().fg(theme::active().text_muted),
        ))),
        chunks[2],
    );
}

/// Render the command palette (`:` / `Ctrl+p`, #0100) as in figure cards-04
/// (PERSO-429): a 72-wide panel with the `: commands` pill, the query after
/// an orange chevron and the match count on the query row, a rule under it,
/// and the matching actions under the heading of their key context, each
/// 2 cells in, with its first matched character orange, bold and underlined
/// and its keys on the right. The cursor row is the list card's: the
/// `surface` fill across the panel and the orange bar at its left edge. The
/// list scrolls so the cursor row stays visible, with its heading above it.
/// The palette's keys are on the status line, its last row is padding.
pub(super) fn render_command_palette(palette: &CommandPalette, frame: &mut Frame, area: Rect) {
    /// The panel's rows above the list (padding, query, padding, rule,
    /// padding) and below it (the closing padding row).
    const CHROME_ROWS: u16 = 6;
    /// The most list rows the panel grows to, as in the figure.
    const MAX_LIST_ROWS: u16 = 15;
    /// The cells a result stands in from its group heading.
    const RESULT_INDENT: u16 = 2;
    let theme = theme::active();
    let rows = palette.rows();
    let list_h = (rows.len().max(1) as u16).min(MAX_LIST_ROWS);
    let panel = centered_modal_rect(area, 72, list_h + CHROME_ROWS);
    let Some(inner) = render_panel_shell(frame, panel, None) else {
        return;
    };
    let muted = Style::default().fg(theme.text_muted);

    // The query row.
    let count = format!("{} of {}", palette.filtered.len(), palette.entries.len());
    let mut spans: Vec<Span> = pill(
        " : commands ".to_string(),
        theme.border_focused,
        theme.ink,
        true,
    )
    .to_vec();
    spans.push(Span::raw(" "));
    spans.push(Span::styled(
        format!("{} ", glyphs::PROMPT.get()),
        Style::default().fg(theme.signal),
    ));
    let used: usize = spans.iter().map(|span| span.width()).sum();
    let avail = (inner.width as usize).saturating_sub(used + count.chars().count() + 2);
    spans.push(Span::styled(
        super::util::scrolled_input_value(&palette.query, avail),
        Style::default().fg(theme.text),
    ));
    spans.push(Span::styled(
        glyphs::INPUT_CARET.get(),
        Style::default().fg(theme.text),
    ));
    let query_row = Rect::new(inner.x, inner.y, inner.width, 1);
    frame.render_widget(Paragraph::new(Line::from(spans)), query_row);
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(count, muted)).alignment(Alignment::Right)),
        query_row,
    );
    if inner.height < 3 {
        return;
    }
    render_panel_rule(frame, Rect::new(panel.x, inner.y + 2, panel.width, 1));

    // The list, from the row below the rule's padding row.
    let list = Rect::new(
        inner.x,
        inner.y + 4,
        inner.width,
        inner.height.saturating_sub(4),
    );
    if list.height == 0 {
        return;
    }
    if rows.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled("No matching action", muted)),
            list,
        );
        return;
    }
    let visible = list.height as usize;
    let cursor_row = rows
        .iter()
        .position(|row| *row == PaletteRow::Entry(palette.selected))
        .unwrap_or(0);
    let start = (cursor_row + 1).saturating_sub(visible);
    let width = list.width as usize;
    for (offset, row) in rows.iter().skip(start).take(visible).enumerate() {
        let line_area = Rect::new(list.x, list.y + offset as u16, list.width, 1);
        match *row {
            PaletteRow::Heading(group) => {
                let name = group.heading();
                let rule = width.saturating_sub(name.chars().count() + 1);
                let line = Line::from(vec![
                    Span::styled(format!("{name} "), muted),
                    Span::styled(
                        glyphs::RULE.get().repeat(rule),
                        Style::default().fg(theme.overlay_rule),
                    ),
                ]);
                frame.render_widget(Paragraph::new(line), line_area);
            }
            PaletteRow::Entry(pos) => {
                let entry = &palette.entries[palette.filtered[pos]];
                let on_cursor = pos == palette.selected;
                // The row in force (the active theme, PERSO-440) says so in
                // the keys column, which such a row has empty.
                let (keys, keys_style) = if entry.current {
                    ("current", muted)
                } else {
                    (
                        entry.keys,
                        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
                    )
                };
                let keys_w = keys.chars().count();
                let label_w = width.saturating_sub(keys_w + 2 + RESULT_INDENT as usize);
                let label = truncate(&entry.label, label_w);
                let mut text = Style::default().fg(theme.text);
                if on_cursor {
                    text = text.add_modifier(Modifier::BOLD);
                }
                let line = Line::from(palette_label_spans(&label, &palette.query, text));
                let label_area = Rect {
                    x: line_area.x + RESULT_INDENT.min(line_area.width),
                    width: line_area.width.saturating_sub(RESULT_INDENT),
                    ..line_area
                };
                frame.render_widget(Paragraph::new(line), label_area);
                frame.render_widget(
                    Paragraph::new(Line::from(Span::styled(keys, keys_style)))
                        .alignment(Alignment::Right),
                    line_area,
                );
                if on_cursor {
                    let fill = Rect::new(panel.x, line_area.y, panel.width, 1);
                    super::list::paint_row_cursor(
                        frame.buffer_mut(),
                        fill,
                        super::list::RowCursor::Focused,
                    );
                }
            }
        }
    }
}

/// `label` in `style` with its first character matching the query in the
/// palette's match style: orange, bold and underlined. The matched character
/// is where the whole query starts in the label, else the first occurrence
/// of the query's first character; a label holding neither (it matched on
/// its keys or search text) has none.
fn palette_label_spans<'a>(label: &str, query: &str, style: Style) -> Vec<Span<'a>> {
    let chars: Vec<char> = label.chars().collect();
    let lower: Vec<char> = chars.iter().map(|c| c.to_ascii_lowercase()).collect();
    let needle: Vec<char> = query
        .trim()
        .chars()
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let hit = needle.first().and_then(|first| {
        lower
            .windows(needle.len())
            .position(|window| window == needle.as_slice())
            .or_else(|| lower.iter().position(|c| c == first))
    });
    let Some(hit) = hit else {
        return vec![Span::styled(label.to_string(), style)];
    };
    let match_style = style
        .fg(theme::active().signal)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    vec![
        Span::styled(chars[..hit].iter().collect::<String>(), style),
        Span::styled(chars[hit].to_string(), match_style),
        Span::styled(chars[hit + 1..].iter().collect::<String>(), style),
    ]
}

/// Render the conversation (threading) overlay opened with `T` (#0008).
///
/// A read-only list of every message ingest grouped under the cursor
/// message's `thread_id`, oldest first, one line per logical message. The
/// message the overlay was opened from carries a caret so the reader keeps
/// their place; the cursor row is highlighted. Enter opens the highlighted
/// message, Esc closes. The status glyph mirrors the mail list's precedence
/// (unread, answered, forwarded, read).
pub(super) fn render_thread_overlay(overlay: &ThreadOverlay, frame: &mut Frame, area: Rect) {
    let dialog_width = 78u16.min(area.width.saturating_sub(2));
    let list_len = overlay.messages.len().max(1) as u16;
    let dialog_height = (list_len + 5).min(area.height.saturating_sub(2));

    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(dialog_width)])
        .flex(Flex::Center)
        .split(area);
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(dialog_height)])
        .flex(Flex::Center)
        .split(horizontal[0]);
    let dialog_area = vertical[0];

    let title = format!(
        " Conversation ({}): {} ",
        overlay.messages.len(),
        overlay.subject
    );
    let Some(block_inner) = render_panel_shell(
        frame,
        dialog_area,
        Some(&truncate(&title, dialog_width.saturating_sub(6) as usize)),
    ) else {
        return;
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(0), Constraint::Length(1)])
        .split(block_inner);

    let inner_width = chunks[0].width as usize;
    let lines: Vec<Line> = overlay
        .messages
        .iter()
        .enumerate()
        .map(|(i, entry)| thread_line(entry, i == overlay.selected, inner_width))
        .collect();
    frame.render_widget(Paragraph::new(lines), chunks[0]);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "j/k nav  Enter open  Esc close",
            Style::default().fg(theme::active().text_muted),
        ))),
        chunks[1],
    );
}

/// One conversation row: `<caret> <marker> <date>  <from>  [mailbox]`.
fn thread_line(entry: &ThreadEntry, cursor: bool, width: usize) -> Line<'static> {
    // Status glyph, same precedence as the mail list (#TKT-0051 / #0007).
    let (glyph, glyph_style) = if entry.flagged {
        (
            glyphs::FLAG.get(),
            Style::default().fg(theme::active().warning),
        )
    } else if !entry.read {
        (
            glyphs::UNREAD.get(),
            Style::default().fg(theme::active().unread),
        )
    } else if entry.answered {
        (
            glyphs::ANSWERED.get(),
            Style::default().fg(theme::active().success),
        )
    } else if entry.forwarded {
        (
            glyphs::FORWARDED.get(),
            Style::default().fg(theme::active().accent_alt),
        )
    } else {
        (" ", Style::default())
    };

    let caret = if entry.current {
        format!("{} ", glyphs::CURRENT.get())
    } else {
        "  ".to_string()
    };

    let text_style = if cursor {
        Style::default()
            .fg(theme::active().heading)
            .bg(theme::active().surface)
    } else if !entry.read {
        Style::default()
            .fg(theme::active().text)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::active().text)
    };

    // The caret and the one-cell glyph cost three columns before the tail.
    let tail = format!(
        "{}  {}  [{}]",
        entry.date_display, entry.from, entry.mailbox
    );
    let tail = truncate(&tail, width.saturating_sub(caret.chars().count() + 2));
    Line::from(vec![
        Span::styled(caret, Style::default().fg(theme::active().accent)),
        Span::styled(glyph, glyph_style),
        Span::styled(" ", text_style),
        Span::styled(tail, text_style),
    ])
}

pub(super) fn render_persistent_error(error: &PersistentError, frame: &mut Frame, area: Rect) {
    let msg_lines = error.message.lines().count() as u16;
    let Some((_, inner)) = render_modal_shell(frame, area, 50, msg_lines + 6) else {
        return;
    };
    let inner_width = inner.width as usize;

    let stack = modal_stack_areas(inner, 0, 1);

    let mut lines = vec![state_title("Error", theme::active().error), Line::from("")];
    for msg_line in error.message.lines() {
        lines.push(Line::from(Span::styled(
            truncate(msg_line, inner_width),
            Style::default().fg(theme::active().text),
        )));
    }
    frame.render_widget(Paragraph::new(lines), stack.content);

    if let Some(footer) = stack.footer {
        frame.render_widget(
            Paragraph::new(key_pills(&[("s", "sync now"), ("d", "dismiss")])),
            footer,
        );
    }
}

/// One help row: the keys, merged when two bindings share it, and what they do.
pub(super) type HelpRow = (Cow<'static, str>, &'static str);

/// Help-overlay sections, derived from the single `KEYMAP` source of truth
/// (#0032). The former hand-kept copy lived here; it now delegates so the help
/// overlay, the hint bar, and the website table cannot drift apart. Two
/// single keys for the same binding in one section share a row, `: / Ctrl+p`
/// as `Enter / n` reads in the keymap; a row that already names a pair of
/// keys keeps its own.
pub(super) fn help_sections() -> Vec<(&'static str, Vec<HelpRow>)> {
    let single = |keys: &str| !keys.contains(" / ");
    crate::app::help_sections()
        .into_iter()
        .map(|(title, entries)| {
            let mut rows: Vec<HelpRow> = Vec::new();
            for (keys, desc) in entries {
                let twin = rows
                    .iter_mut()
                    .find(|(k, d)| *d == desc && single(k) && single(keys));
                match twin {
                    Some((k, _)) => *k = Cow::Owned(format!("{k} / {keys}")),
                    None => rows.push((Cow::Borrowed(keys), desc)),
                }
            }
            (title, rows)
        })
        .collect()
}

/// The cells between a binding's description and its keys on a help row.
const HELP_GAP: usize = 2;

/// One binding of the help overlay, `width` cells wide (PERSO-429): the
/// description at the left in plain text, cut with an ellipsis when the row
/// is too narrow for it, and the keys bold at the right edge.
pub(super) fn help_entry_line(desc: &str, keys: &str, width: usize) -> Line<'static> {
    let t = theme::active();
    let keys_w = super::util::display_width(keys);
    let desc = truncate(desc, width.saturating_sub(keys_w + HELP_GAP));
    let pad = width.saturating_sub(super::util::display_width(&desc) + keys_w);
    Line::from(vec![
        Span::styled(desc, Style::default().fg(t.text)),
        Span::raw(" ".repeat(pad)),
        Span::styled(
            keys.to_string(),
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        ),
    ])
}

/// The widest the help panel's text runs (PERSO-429): the width its longest
/// binding took before the note prompt's long one, which wraps instead.
const HELP_MAX_WIDTH: usize = 65;

/// One binding of the help overlay as rows `width` cells wide (PERSO-429):
/// [`help_entry_line`] with the description wrapped on its words, its first
/// row beside the keys and the rest on the following rows, in the same
/// column, so a long description shows whole.
fn help_entry_lines(desc: &str, keys: &str, width: usize) -> Vec<Line<'static>> {
    let column = width.saturating_sub(super::util::display_width(keys) + HELP_GAP);
    let mut rows = super::sidebar::wrap_words(desc, column).into_iter();
    let Some(first) = rows.next() else {
        return vec![help_entry_line(desc, keys, width)];
    };
    let text = Style::default().fg(theme::active().text);
    std::iter::once(help_entry_line(&first, keys, width))
        .chain(rows.map(|row| Line::from(Span::styled(row, text))))
        .collect()
}

/// A section heading of the help overlay, drawn as the palette draws its
/// group headings: the name lowercase and muted, then a rule to the edge.
fn help_heading_line(title: &str, width: usize) -> Line<'static> {
    let t = theme::active();
    let name = title.to_lowercase();
    let rule = width.saturating_sub(super::util::display_width(&name) + 1);
    Line::from(vec![
        Span::styled(format!("{name} "), Style::default().fg(t.text_muted)),
        Span::styled(
            glyphs::RULE.get().repeat(rule),
            Style::default().fg(t.overlay_rule),
        ),
    ])
}

/// The help overlay (PERSO-429): a panel in the palette's grammar between the
/// top line and the status line (`area` is the body the caller leaves it),
/// the `Help` pill and, while filtering, the filter beside it; a padding row;
/// the sections, each a heading with a rule over its bindings; and the
/// position counter right-aligned in the closing padding row. The panel is
/// as wide as its longest binding up to [`HELP_MAX_WIDTH`], and a longer
/// description wraps onto the following rows, so no screen cuts one.
pub(super) fn render_help_overlay(app: &mut App, frame: &mut Frame, area: Rect) {
    let t = theme::active();
    let sections = help_sections();
    let widest = sections
        .iter()
        .flat_map(|(title, entries)| {
            std::iter::once(super::util::display_width(title) + 2).chain(entries.iter().map(
                |(keys, desc)| {
                    super::util::display_width(desc) + HELP_GAP + super::util::display_width(keys)
                },
            ))
        })
        .max()
        .unwrap_or(0)
        .min(HELP_MAX_WIDTH);
    // As wide as the longest binding up to the cap, but never into the
    // panel's 2-column margin: a narrower screen wraps more descriptions.
    let panel_w = u16::try_from(widest)
        .unwrap_or(u16::MAX)
        .saturating_add(2 * PANEL_PAD_X)
        .min(area.width.saturating_sub(4));
    let help_area = centered_modal_rect(area, panel_w, area.height);

    let filter = app.help_filter.to_lowercase();
    let width = help_area.width.saturating_sub(2 * PANEL_PAD_X) as usize;
    let mut lines: Vec<Line> = Vec::new();

    for (title, entries) in &sections {
        let matched: Vec<_> = if filter.is_empty() {
            entries.iter().collect()
        } else {
            entries
                .iter()
                .filter(|(key, desc)| {
                    key.to_lowercase().contains(&filter) || desc.to_lowercase().contains(&filter)
                })
                .collect()
        };

        if matched.is_empty() {
            continue;
        }

        lines.push(help_heading_line(title, width));
        for (keys, desc) in matched {
            lines.extend(help_entry_lines(desc, keys, width));
        }
    }

    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "No matching bindings",
            Style::default().fg(t.text_faint),
        )));
    }

    let Some(inner) = render_panel_shell(frame, help_area, None) else {
        return;
    };

    // The top padding row: the `Help` pill and, while filtering, the filter.
    let mut top: Vec<Span> = pill(" Help ".to_string(), t.border_focused, t.ink, true).to_vec();
    if app.help_filter_active || !app.help_filter.is_empty() {
        top.push(Span::raw(" "));
        top.push(Span::styled("/", Style::default().fg(t.accent)));
        top.push(Span::styled(
            app.help_filter.clone(),
            Style::default().fg(t.text),
        ));
        if app.help_filter_active {
            top.push(Span::styled(
                glyphs::INPUT_CARET.get(),
                Style::default().fg(t.accent),
            ));
        }
    }
    render_panel_edge(frame, help_area, true, Line::from(top));

    // The list, from the row under the pill's padding row to the closing
    // padding row, which holds the counter.
    let list = Rect {
        y: inner.y + 1,
        height: inner.height.saturating_sub(1),
        ..inner
    };
    let content_height = lines.len() as u16;
    let visible_height = list.height;
    let max_scroll = content_height.saturating_sub(visible_height);
    app.help_scroll = app.help_scroll.min(max_scroll);

    let counter = if content_height > visible_height {
        let top = app.help_scroll + 1;
        let bottom = (app.help_scroll + visible_height).min(content_height);
        format!("{top}-{bottom}/{content_height}")
    } else {
        "/filter  j/k scroll".to_string()
    };
    render_panel_edge(
        frame,
        help_area,
        false,
        Line::from(Span::styled(counter, Style::default().fg(t.text_muted)))
            .alignment(Alignment::Right),
    );

    let help = Paragraph::new(lines).scroll((app.help_scroll, 0));
    frame.render_widget(help, list);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use std::collections::HashSet;
    use std::path::PathBuf;

    #[test]
    fn attachment_picker_truncates_multibyte_names_without_panicking() {
        let name = "Relev\u{e9} de compte \u{2013} d\u{e9}cembre 2024 soci\u{e9}t\u{e9} g\u{e9}n\u{e9}rale \u{e9}\u{e9}\u{e9}\u{e9}\u{e9}.pdf";
        for mode in [AttachmentPickerMode::Open, AttachmentPickerMode::Save] {
            let picker = AttachmentPicker {
                files: vec![
                    PathBuf::from(format!("/tmp/{name}")),
                    PathBuf::from("/tmp/\u{65e5}\u{672c}\u{8a9e}.txt"),
                ],
                inline_from: 1,
                selected: 0,
                mode,
                selected_set: HashSet::from([0]),
            };
            for width in 20..=60u16 {
                let mut terminal = Terminal::new(TestBackend::new(width, 12)).unwrap();
                terminal
                    .draw(|f| render_attachment_picker(&picker, f, f.area()))
                    .unwrap();
            }
        }
    }

    /// The body's inline images follow the real attachments with an
    /// `inline` tag, and a real attachment carries none (PERSO-165).
    #[test]
    fn attachment_picker_tags_the_inline_images() {
        let picker = AttachmentPicker {
            files: vec![
                PathBuf::from("/tmp/report.pdf"),
                PathBuf::from("/tmp/image001.png"),
            ],
            inline_from: 1,
            selected: 0,
            mode: AttachmentPickerMode::Open,
            selected_set: HashSet::new(),
        };
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|f| render_attachment_picker(&picker, f, f.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        let pdf = rows.iter().find(|r| r.contains("report.pdf")).unwrap();
        let png = rows.iter().find(|r| r.contains("image001.png")).unwrap();
        assert!(!pdf.contains("inline"), "{pdf}");
        assert!(png.contains("image001.png  inline"), "{png}");
    }

    /// The account picker (`ga`, #0147): one row per account in config order
    /// with its digit, `current` on the active account, the dot on a
    /// background account with new mail, the runtime's `blocked` or `opening`
    /// as the desktop names it, `sync failed` in the warning colour on an
    /// account whose last sync failed, and the cursor row in the selection
    /// style; past the ninth account the digit column is blank.
    #[test]
    fn account_picker_lists_the_accounts_with_digit_current_and_new_mail_dot() {
        let mut accounts: Vec<AccountState> = ["work", "home", "club", "lab"]
            .into_iter()
            .map(AccountState::for_tests)
            .collect();
        accounts[1].has_unseen = true;
        accounts[1].sync_health = mp_core::sync_health::SyncHealth::default()
            .updated(Err("IMAP login failed"), chrono::Local::now());
        // Blocked wins over the loading marker a blocked account also keeps.
        accounts[2].blocked = true;
        accounts[2].opening = true;
        accounts[3].opening = true;
        let picker = AccountPicker { selected: 1 };
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal
            .draw(|f| render_account_picker(&picker, &accounts, 0, f, f.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        let row = |needle: &str| {
            rows.iter()
                .position(|r| r.contains(needle))
                .unwrap_or_else(|| panic!("no row with {needle:?}:\n{}", rows.join("\n")))
        };
        assert!(rows[row("Switch account")].contains("esc close"));
        assert!(rows[row("1  work")].contains("1  work  current"));
        assert!(rows[row("2  home")].contains("2  home  sync failed  \u{25cf}"));
        let club = &rows[row("3  club")];
        assert!(club.contains("3  club  blocked"), "{club}");
        assert!(
            !club.contains("current") && !club.contains('\u{25cf}') && !club.contains("opening"),
            "{club}"
        );
        let lab = &rows[row("4  lab")];
        assert!(lab.contains("4  lab  opening"), "{lab}");
        assert!(!lab.contains("sync failed"), "{lab}");
        let failed_y = row("2  home") as u16;
        let failed_x = rows[failed_y as usize].find("sync failed").unwrap();
        let failed_x = rows[failed_y as usize][..failed_x].chars().count() as u16;
        assert_eq!(buffer[(failed_x, failed_y)].fg, theme::active().warning);
        assert!(rows[row("j/k nav")].contains("1-9 jump  Enter switch  Esc cancel"));

        // The cursor row's name carries the selection style, the others not.
        let home_y = row("2  home") as u16;
        let home_x = rows[home_y as usize].find("home").unwrap();
        let home_x = rows[home_y as usize][..home_x].chars().count() as u16;
        assert_eq!(buffer[(home_x, home_y)].bg, theme::active().surface);
        let work_y = row("1  work") as u16;
        assert_ne!(buffer[(home_x, work_y)].bg, theme::active().surface);

        let many: Vec<AccountState> = (1..=10)
            .map(|i| AccountState::for_tests(&format!("acct{i}")))
            .collect();
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|f| render_account_picker(&picker, &many, 0, f, f.area()))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let tenth = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .find(|r| r.contains("acct10"))
            .unwrap();
        assert!(tenth.contains("   acct10"), "{tenth}");
        assert!(!tenth.contains("10  acct10"), "{tenth}");
    }
}
