use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Cell, Paragraph, Row, Table, TableState};
use ratatui::Frame;

use super::super::app::{App, EmailEntry, Focus, NotePrompt, NoteStage, TextInput};
use super::super::theme;
use super::util::{display_width, pane_border_style, truncate};

/// Nerd Font calendar glyph shown before a subject when the email carries an
/// iMIP invite (`event:` frontmatter). Distinct from the attachment paperclip
/// (`\u{f0c6}`); an invite may show both.
const INVITE_GLYPH: &str = "\u{f00ed}";

/// Nerd Font dot shown for a message the server has not marked `\Seen`.
const UNREAD_GLYPH: &str = "\u{f444}";

/// Nerd Font reply arrow: a reply to this message has gone out (#TKT-0051).
const ANSWERED_GLYPH: &str = "\u{f045a}";

/// Nerd Font forward arrow, the mirror of [`ANSWERED_GLYPH`]: this message has
/// been forwarded (#TKT-0051).
const FORWARDED_GLYPH: &str = "\u{f028d}";

/// Nerd Font filled flag shown before the subject of a starred message
/// (`\Flagged`, #0007). Rendered in the theme's `warning` colour so it reads
/// as the standout marker it is, orthogonally to the status glyph (a message
/// can be flagged and unread at once).
const FLAG_GLYPH: &str = "\u{f024}";

/// The Nerd Font glyphs of a row's note (PERSO-315), drawn after the flag:
/// a sticky note while it is open, a paper plane once it was handed to the
/// agent, a checked box once the agent closed it with its result.
const NOTE_OPEN_GLYPH: &str = "\u{f249}";
const NOTE_HANDED_OFF_GLYPH: &str = "\u{f1d8}";
const NOTE_DONE_GLYPH: &str = "\u{f14a}";

/// Nerd Font warning triangle shown before the filename of a draft the index
/// could not parse (#0080). The whole row is drawn in the theme's `error`
/// colour; the glyph names it as the broken file it is at a glance.
const SKIP_GLYPH: &str = "\u{f071}";

/// The Drafts sidebar glyph, shown before the subject of a conversation a
/// draft answers or forwards (#0142).
const DRAFT_GLYPH: &str = "\u{f03eb}";

/// The glyphs a mirrored draft's row leads with (#0143): its copy in the
/// server's Drafts folder is up to date, a push is owed, the draft and the
/// server both changed, or the push was refused. A draft that is not mirrored
/// shows none.
const DRAFT_SYNCED_GLYPH: &str = "\u{f0c2}";
const DRAFT_PENDING_GLYPH: &str = "\u{f0ee}";
const DRAFT_CONFLICT_GLYPH: &str = "\u{f126}";
const DRAFT_FAILED_GLYPH: &str = "\u{f0e7}";

/// The glyph of a draft's server state, `None` for one that is not mirrored.
fn draft_sync_glyph(state: mp_protocol::state::DraftSyncState) -> Option<&'static str> {
    use mp_protocol::state::DraftSyncState;
    match state {
        DraftSyncState::Local => None,
        DraftSyncState::Synced => Some(DRAFT_SYNCED_GLYPH),
        DraftSyncState::Pending => Some(DRAFT_PENDING_GLYPH),
        DraftSyncState::Conflict => Some(DRAFT_CONFLICT_GLYPH),
        DraftSyncState::Failed => Some(DRAFT_FAILED_GLYPH),
    }
}

/// What an expanded member's contact cell starts with: the indent and the
/// branch that hang it under its header (#0142), a tee for every member but
/// the last, which closes the tree with a corner so the group visibly ends
/// (PERSO-179).
const MEMBER_BRANCH: &str = "  \u{251c} ";

/// [`MEMBER_BRANCH`] of the last member of an expanded conversation.
const MEMBER_LAST: &str = "  \u{2514} ";

/// Where a row sits against an expanded conversation (#0142, PERSO-179),
/// which is what draws the conversation as one block with a visible end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// A flat row, or a collapsed conversation.
    Alone,
    /// The header of an expanded conversation.
    OpenHeader,
    /// A member of an expanded conversation with another member below it.
    Member,
    /// The last member of an expanded conversation.
    LastMember,
}

impl Place {
    /// Whether the row belongs to an expanded conversation, header or member.
    fn grouped(self) -> bool {
        self != Place::Alone
    }

    /// The branch an expanded member hangs from.
    fn branch(self) -> &'static str {
        if self == Place::LastMember {
            MEMBER_LAST
        } else {
            MEMBER_BRANCH
        }
    }
}

/// The [`Place`] of every row of `rows`, in order: a member is the last one
/// when the row below it is not a member of the same conversation.
fn places(rows: &[&EmailEntry]) -> Vec<Place> {
    rows.iter()
        .enumerate()
        .map(|(i, email)| {
            if email.member_mailbox().is_some() {
                let next = rows.get(i + 1);
                let continues = next.is_some_and(|next| {
                    next.member_mailbox().is_some() && next.thread_id() == email.thread_id()
                });
                if continues {
                    Place::Member
                } else {
                    Place::LastMember
                }
            } else if email.header().is_some_and(|h| h.expanded && h.expandable()) {
                Place::OpenHeader
            } else {
                Place::Alone
            }
        })
        .collect()
}

/// What an expanded member that is the user's own message names its sender as
/// (PERSO-179), where another member names the sender's display name.
const OWN_SENDER: &str = "Me";

/// What a draft member names its sender as (PERSO-179): the desktop's word,
/// which says more than [`OWN_SENDER`] about a message not sent yet.
const DRAFT_SENDER: &str = "Draft";

/// The contact cell of one row.
///
/// A flat row, and a conversation of one message, shows the mailbox's contact
/// as it always did. A conversation of several shows its participants and the
/// `(n)` count, the count kept whole and the names truncated before it. An
/// expanded member shows its sender (PERSO-179), hung under its header
/// (#0142), so the column holds a contact on every row and the member's
/// mailbox goes to the subject cell, where the desktop puts its chip.
fn contact_cell(app: &App, email: &EmailEntry, place: Place, width: usize) -> Cell<'static> {
    if email.member_mailbox().is_some() {
        let room = width.saturating_sub(display_width(place.branch()));
        return Cell::from(Line::from(vec![
            Span::raw(place.branch()),
            Span::raw(truncate(member_sender(email), room)),
        ]));
    }
    Cell::from(contact_text(app, email, width))
}

/// The contact text of a row that is not an expanded member.
fn contact_text(app: &App, email: &EmailEntry, width: usize) -> String {
    match email.header() {
        Some(header) if header.count > 1 => {
            let count = format!(" ({})", header.count);
            let names = header.participants.join(", ");
            let room = width.saturating_sub(display_width(&count));
            format!("{}{count}", truncate(&names, room))
        }
        _ => truncate(email.display_contact(app.active_kind()), width),
    }
}

/// The mailbox label of an expanded member: in the theme's `accent` colour
/// when the member is the user's own message (PERSO-179), so the
/// user's own messages stand apart from the others in a conversation, and in
/// the row's own style otherwise. `accent` is the desktop's link ocean in the
/// mailypoppins themes, the tint the desktop gives the same chip. On the
/// cursor row the highlight style paints over it, as the desktop's chip takes
/// the selection foreground there.
fn member_label_span(label: String, own: bool) -> Span<'static> {
    if own {
        Span::styled(label, Style::default().fg(theme::active().accent))
    } else {
        Span::raw(label)
    }
}

/// What an expanded member names as its sender (PERSO-179): [`DRAFT_SENDER`]
/// for a draft, [`OWN_SENDER`] for the user's own, the sender's display name
/// otherwise.
fn member_sender(email: &EmailEntry) -> &str {
    if email.draft_id.is_some() {
        DRAFT_SENDER
    } else if email.member_own() {
        OWN_SENDER
    } else {
        &email.from
    }
}

/// What the subject column of a row prints after its badges in the narrow
/// layout, which has no contact column.
///
/// An expanded member prints its sender there (PERSO-179), after the mailbox
/// label [`narrow_subject_prefix`] leads with: the header above it already
/// prints the conversation's subject, and a member carries no subject of its
/// own, so repeating it on every member told the rows apart by nothing but
/// their mailbox.
fn row_text(email: &EmailEntry) -> &str {
    if email.member_mailbox().is_none() {
        &email.subject
    } else {
        member_sender(email)
    }
}

/// The lead of a row's subject in the narrow layout, which has no contact
/// column: a member names its mailbox before its sender, and a conversation
/// its count before the subject (#0142). `width` is the subject column's.
fn narrow_subject_prefix(
    app: &App,
    email: &EmailEntry,
    place: Place,
    width: usize,
) -> Vec<Span<'static>> {
    if let Some(mailbox) = email.member_mailbox() {
        return member_lead(place, &app.mailbox_label(mailbox), email, width);
    }
    match email.header() {
        Some(header) if header.count > 1 => vec![Span::raw(format!("({}) ", header.count))],
        _ => Vec::new(),
    }
}

/// A member's lead in the narrow layout: its branch, its mailbox label and
/// `": "`, the label truncated with an ellipsis (PERSO-179) so the sender
/// after it stays visible: the label takes what the sender leaves of the
/// subject column, and never more than half of it while the sender needs it.
fn member_lead(place: Place, label: &str, email: &EmailEntry, width: usize) -> Vec<Span<'static>> {
    let marks = 2 * (usize::from(email.flagged) + usize::from(email.note.is_some()));
    let sender = display_width(&format!(
        "{}{}",
        invite_and_attachment_prefix(email),
        member_sender(email)
    ));
    let avail = width.saturating_sub(marks + display_width(place.branch()) + 2);
    let room = avail.saturating_sub(sender).max(avail / 2);
    vec![
        Span::raw(place.branch()),
        member_label_span(truncate(label, room), email.member_own()),
        Span::raw(": "),
    ]
}

/// The one marker the status column shows for a message.
///
/// The column is two cells wide and the axis is a set (#TKT-0051), so three
/// booleans have to collapse into one glyph. The precedence is unread,
/// answered, forwarded, read:
///
/// - unread wins over everything, because new mail is the one thing the list
///   exists to surface; hiding it behind a history glyph would be a regression
///   of the read/unread axis the second one is supposed to sit beside;
/// - answered outranks forwarded, because a message you replied to is settled
///   and one you merely passed on may still be yours to answer;
/// - a read message with no history keeps the blank cell it always had.
fn status_marker(email: &EmailEntry) -> Span<'static> {
    if !email.read {
        Span::styled(UNREAD_GLYPH, Style::default().fg(theme::active().unread))
    } else if email.answered {
        Span::styled(ANSWERED_GLYPH, Style::default().fg(theme::active().success))
    } else if email.forwarded {
        Span::styled(
            FORWARDED_GLYPH,
            Style::default().fg(theme::active().accent_alt),
        )
    } else {
        Span::styled(" ", Style::default())
    }
}

/// The subject cell of the wide layout: the invite/attachment badges plus the
/// truncated subject, with a coloured flag glyph prepended when the message is
/// starred (#0007).
///
/// The flag rides its own [`Span`] in the `warning` colour, the way the status
/// marker has its own; the badges and subject stay in the row's own style, and
/// on the cursor row the table's highlight style paints over every span. When
/// flagged, the glyph plus its space costs two columns, so the subject is
/// truncated to what is left.
///
/// An expanded member has no subject of its own (the header prints the
/// conversation's), so its cell names the mailbox it lives in (#0142), tinted
/// when it is the user's own (PERSO-179), with its sender in the contact
/// column: the desktop's chip in the subject's place.
fn subject_cell(app: &App, email: &EmailEntry, width: usize) -> Cell<'static> {
    match email.member_mailbox() {
        Some(mailbox) => subject_cell_with(
            email,
            Vec::new(),
            &app.mailbox_label(mailbox),
            email.member_own(),
            width,
        ),
        None => subject_cell_after(email, Vec::new(), width),
    }
}

/// The subject cell with `lead` before the badges, which the narrow layout
/// fills for a conversation row; the text after the badges is [`row_text`]'s,
/// truncated to what the flag and the lead leave.
fn subject_cell_after(email: &EmailEntry, lead: Vec<Span<'static>>, width: usize) -> Cell<'static> {
    subject_cell_with(email, lead, row_text(email), false, width)
}

/// The subject cell with `lead` and then `body` after the badges, the badges
/// and `body` in the theme's `accent` when `tinted` (a member label of the
/// user's own, [`member_label_span`]).
fn subject_cell_with(
    email: &EmailEntry,
    lead: Vec<Span<'static>>,
    body: &str,
    tinted: bool,
    width: usize,
) -> Cell<'static> {
    Cell::from(Line::from(subject_spans(email, lead, body, tinted, width)))
}

/// The spans of [`subject_cell_with`]: the flag and the note glyph, each
/// with its space, then `lead`, then the badges and `body` in what is left.
fn subject_spans(
    email: &EmailEntry,
    lead: Vec<Span<'static>>,
    body: &str,
    tinted: bool,
    width: usize,
) -> Vec<Span<'static>> {
    let text = format!("{}{body}", invite_and_attachment_prefix(email));
    let lead_width: usize = lead.iter().map(|span| display_width(&span.content)).sum();
    let mut spans = Vec::new();
    let mut room = width.saturating_sub(lead_width);
    for mark in [flag_span(email), note_span(email)].into_iter().flatten() {
        spans.push(mark);
        spans.push(Span::raw(" "));
        room = room.saturating_sub(2);
    }
    spans.extend(lead);
    spans.push(member_label_span(truncate(&text, room), tinted));
    spans
}

/// The coloured flag glyph for a starred message, or `None` for an unflagged
/// one (#0007), in its own span so it takes the `warning` colour.
fn flag_span(email: &EmailEntry) -> Option<Span<'static>> {
    email
        .flagged
        .then(|| Span::styled(FLAG_GLYPH, Style::default().fg(theme::active().warning)))
}

/// The glyph of a note's state and its colour (PERSO-315): the accent while
/// it waits, the second accent once handed off, success once done.
pub(super) fn note_glyph(state: mp_protocol::note::NoteState) -> (&'static str, Color) {
    use mp_protocol::note::NoteState;
    let theme = theme::active();
    match state {
        NoteState::Open => (NOTE_OPEN_GLYPH, theme.accent),
        NoteState::HandedOff => (NOTE_HANDED_OFF_GLYPH, theme.accent_alt),
        NoteState::Done => (NOTE_DONE_GLYPH, theme.success),
    }
}

/// The glyph of the note on a row, or `None` for a row with no note, in its
/// own span so it takes its state's colour.
fn note_span(email: &EmailEntry) -> Option<Span<'static>> {
    let (glyph, colour) = note_glyph(email.note?);
    Some(Span::styled(glyph, Style::default().fg(colour)))
}

/// The note prompt's one line (PERSO-315), over the list or over the notes
/// list: the presets to choose from (with `choices`; over the list they are
/// in [`render_note_presets`]'s box instead), or the instruction being typed
/// with its cursor.
pub(super) fn note_prompt_line(prompt: &NotePrompt, width: usize, choices: bool) -> Line<'static> {
    let accent = Style::default().fg(theme::active().accent);
    let text = Style::default().fg(theme::active().text);
    match &prompt.stage {
        NoteStage::Choose => {
            let prefix = "note: ";
            Line::from(vec![
                Span::styled(prefix, accent),
                Span::styled(
                    truncate(
                        &if choices {
                            prompt.choices()
                        } else {
                            "pick a preset, or Space for text".to_string()
                        },
                        width.saturating_sub(prefix.len()),
                    ),
                    text,
                ),
            ])
        }
        NoteStage::Text {
            text: typed, send, ..
        } => {
            let prefix = prompt.text_prefix();
            let avail = width
                .saturating_sub(display_width(&prefix))
                .saturating_sub(1);
            // The keys that end the line, while the line leaves room for them.
            let hint = if *send {
                "  Enter save and send"
            } else {
                "  Enter save  Ctrl+S save and send"
            };
            let mut spans = vec![
                Span::styled(prefix, accent),
                Span::styled(super::util::scrolled_input_value(typed, avail), text),
                Span::styled("\u{2588}", accent),
            ];
            if display_width(typed) + display_width(hint) <= avail {
                spans.push(Span::styled(
                    hint,
                    Style::default().fg(theme::active().text_muted),
                ));
            }
            Line::from(spans)
        }
    }
}

/// Build the subject-cell prefix: invite calendar badge (if any) followed by
/// the attachment paperclip (if any). Both, one, or neither may apply.
fn invite_and_attachment_prefix(email: &EmailEntry) -> String {
    let mut prefix = String::new();
    if email.skip.is_some() {
        // A parse-skipped draft carries neither invite nor attachment badge;
        // the warning triangle stands in for both and names the error row.
        prefix.push_str(SKIP_GLYPH);
        prefix.push(' ');
        return prefix;
    }
    if email.is_invite {
        prefix.push_str(INVITE_GLYPH);
        prefix.push(' ');
    }
    if email.has_attachments {
        prefix.push_str("\u{f0c6} ");
    }
    if email.header().is_some_and(|h| h.has_draft) {
        prefix.push_str(DRAFT_GLYPH);
        prefix.push(' ');
    }
    if let Some(glyph) = email.draft_sync.and_then(draft_sync_glyph) {
        prefix.push_str(glyph);
        prefix.push(' ');
    }
    prefix
}

/// The style one list row is drawn in, error rows included.
///
/// A parse-skipped draft (#0080) is drawn in the theme's `error` colour so it
/// reads as the broken file it is; the cursor fill still wins on the selected
/// row, applied by the table's `row_highlight_style`, so the user can see
/// which row the keys act on. Every other row defers to [`row_style`].
///
/// The rows of an expanded conversation, its header and its members, sit on
/// the theme's `panel_bg` (PERSO-179), a quieter tone than the cursor's
/// `surface`, so the conversation reads as one block that ends where the tint
/// does; the cursor's fill still wins on its own row.
fn list_row_style(
    email: &EmailEntry,
    place: Place,
    is_cursor: bool,
    is_in_selection: bool,
) -> Style {
    if email.skip.is_some() {
        return Style::default().fg(theme::active().error);
    }
    let style = row_style(is_cursor, is_in_selection, email.read);
    if place.grouped() && !is_cursor {
        style.bg(theme::active().panel_bg)
    } else {
        style
    }
}

/// Style for one list row.
///
/// The `surface` fill is the cursor's alone: it is the only way to tell
/// which email the next keystroke acts on (an expanded conversation's quieter
/// `panel_bg` tint is [`list_row_style`]'s). Toggle-selected rows carry the
/// checked checkbox in the marker column plus the selection foreground, so a
/// multi-select stays visible without a second full-row highlight competing
/// with the cursor (a selected row the cursor had left used to keep its
/// background, leaving the focused email ambiguous).
fn row_style(is_cursor: bool, is_in_selection: bool, read: bool) -> Style {
    if is_cursor {
        Style::default()
            .bg(theme::active().surface)
            .fg(theme::active().selection)
    } else if is_in_selection {
        let style = Style::default().fg(theme::active().selection);
        if read {
            style
        } else {
            style.add_modifier(Modifier::BOLD)
        }
    } else if !read {
        Style::default()
            .fg(theme::active().text)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::active().text_muted)
    }
}

thread_local! {
    /// The rows the last frame drawn on this thread built, read back by
    /// [`rows_built`].
    static ROWS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// Builds a row for every entry of the list, the builder before the
    /// windowed one, so a test can compare the frames of the two cell by cell.
    pub(super) static FULL_BUILD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// How many list rows the last frame drawn on this thread built: at most the
/// rows the pane shows, whatever the length of the list (the harness's
/// `tui.rows_built_per_frame` and the tests read it).
pub(super) fn rows_built() -> usize {
    ROWS_BUILT.get()
}

/// The rows `start..end` of a list of `len` a pane of `shown` rows draws with
/// the cursor on `cursor`: the first page until the cursor passes it, then
/// the page that ends on the cursor, which is where the table, scrolling from
/// its top to keep the selected row in view, puts them.
fn list_window(cursor: usize, len: usize, shown: u16) -> (usize, usize) {
    let shown = usize::from(shown);
    if len == 0 || shown == 0 {
        return (0, 0);
    }
    let selected = cursor.min(len - 1);
    let start = (selected + 1).saturating_sub(shown);
    (start, (start + shown).min(len))
}

pub(super) fn render_email_list(app: &mut App, frame: &mut Frame, area: Rect) {
    ROWS_BUILT.set(0);
    let border_style = pane_border_style(app.focus, Focus::List);
    // Two independent narrowings, so the title names whichever are on (#0079).
    let mut narrowings: Vec<&str> = Vec::new();
    if !app.search_query.is_empty() && app.focus != Focus::Search {
        narrowings.push("filtered");
    }
    if app.flagged_only {
        narrowings.push("flagged");
    }
    if app.noted_only {
        narrowings.push("noted");
    }
    let title = if narrowings.is_empty() {
        format!(" {} ", app.active_label())
    } else {
        format!(" {} ({}) ", app.active_label(), narrowings.join(", "))
    };
    let mut block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .style(Style::default().bg(theme::active().bg));
    // The jump-to-date and attach prompts name their keys on the pane's
    // bottom border (PERSO-403), as the search overlay does: the bar below
    // names none while a text input holds the keyboard, and the prompt's own
    // row is the typed text's. It reads the input the dispatcher sends the
    // keys to, so an overlay over an armed prompt hides the keys too.
    let prompt_keys = match app.text_input() {
        Some(TextInput::JumpDate) => Some(" Enter: go | Esc: cancel "),
        Some(TextInput::AttachFile) => Some(" Enter: attach | Esc: cancel "),
        _ => None,
    };
    if let Some(keys) = prompt_keys {
        block = block.title_bottom(Line::from(keys).alignment(Alignment::Center));
    }

    let inner = block.inner(area);
    frame.render_widget(block, area);

    // The jump-to-date prompt (#0017) borrows the same one-line slot as the
    // search input: it is a transient input over the same list, only one of
    // the two can be armed (each owns the keyboard while it is), and giving it
    // its own row would move the list under the user for the two seconds a
    // date is typed.
    let search_visible = app.focus == Focus::Search
        || !app.search_query.is_empty()
        || app.jump_date_input.is_some()
        || app.attach_file_input.is_some()
        || app.note_prompt.is_some();
    let (search_area, list_area) = if search_visible {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(0)])
            .split(inner);
        (Some(chunks[0]), chunks[1])
    } else {
        (None, inner)
    };
    // The paging keys read this back; the table's column header takes a row.
    app.list_viewport_rows = list_area.height.saturating_sub(1);

    if let (Some(search_rect), Some(prompt)) = (search_area, app.note_prompt.as_ref()) {
        // The note prompt (PERSO-315) takes the slot over the search line.
        frame.render_widget(
            Paragraph::new(note_prompt_line(prompt, search_rect.width as usize, false)),
            search_rect,
        );
    } else if let Some(search_rect) = search_area {
        // The attach-file prompt (#0098) and the jump-to-date prompt (#0017)
        // both borrow this one-line slot; only one is ever armed at a time.
        let jumping = app.jump_date_input.as_deref();
        let attaching = app.attach_file_input.as_deref();
        let inline = jumping.or(attaching);
        let prefix = if jumping.is_some() {
            "date: "
        } else if attaching.is_some() {
            "attach: "
        } else {
            "/"
        };
        let typed = inline.unwrap_or(app.search_query.as_str());
        let cursor_reserve = if app.focus == Focus::Search || inline.is_some() {
            1
        } else {
            0
        };
        let avail = (search_rect.width as usize)
            .saturating_sub(super::util::display_width(prefix))
            .saturating_sub(cursor_reserve);
        let value = super::util::scrolled_input_value(typed, avail);
        let mut spans = vec![
            Span::styled(prefix, Style::default().fg(theme::active().accent)),
            Span::styled(value, Style::default().fg(theme::active().text)),
        ];
        if app.focus == Focus::Search || inline.is_some() {
            spans.push(Span::styled(
                "\u{2588}",
                Style::default().fg(theme::active().accent),
            ));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), search_rect);
    }

    if app.visible.is_empty() {
        let msg = if !app.search_query.is_empty() {
            "  No matching emails".to_string()
        } else if app.noted_only {
            "  No noted emails (press fN to show all)".to_string()
        } else if app.flagged_only {
            "  No flagged emails (press fF to show all)".to_string()
        } else {
            format!(
                "\n  No emails in {}\n\n  Press f to fetch new emails",
                app.active_label()
            )
        };
        let empty = Paragraph::new(msg).style(Style::default().fg(theme::active().text_muted));
        frame.render_widget(empty, list_area);
        return;
    }

    let available_width = list_area.width as usize;
    let date_width = 10;
    let spacing = 3;

    let has_selection = !app.selection.is_empty();
    let (start, end) = list_window(app.list_index, app.visible.len(), app.list_viewport_rows);
    #[cfg(test)]
    let (start, end) = if FULL_BUILD.get() {
        (0, app.visible.len())
    } else {
        (start, end)
    };
    // The rows the pane shows, plus the one below them: a member's tree
    // glyph depends on whether the next row goes on with its conversation.
    let lookahead = (end + 1).min(app.visible.len());
    let window: Vec<&EmailEntry> = app.visible[start..lookahead]
        .iter()
        .filter_map(|&i| app.emails.get(i))
        .collect();
    let mut places = places(&window);
    places.truncate(end - start);

    // Status marker column is always present (2 chars): unread, answered or
    // forwarded, one glyph at a time (#TKT-0051).
    let unread_col_width: usize = 2;

    let checkbox_extra: usize = if has_selection { 3 } else { 0 };
    let layout = if available_width > 45 {
        let effective_width = available_width.saturating_sub(checkbox_extra + unread_col_width + 1);
        let contact = 15.min(effective_width.saturating_sub(date_width + spacing + 10));
        RowLayout::Wide {
            contact,
            subject: effective_width.saturating_sub(date_width + contact + spacing),
        }
    } else {
        RowLayout::Narrow {
            subject: available_width
                .saturating_sub(date_width + 2 + checkbox_extra + unread_col_width + 1),
        }
    };

    let mut titles = vec!["", "DATE"];
    if has_selection {
        titles.insert(0, "");
    }
    if matches!(layout, RowLayout::Wide { .. }) {
        titles.push("CONTACT");
    }
    titles.push("SUBJECT");
    let header = Row::new(
        titles
            .into_iter()
            .map(|title| Cell::from(title).style(Style::default().fg(theme::active().text_muted))),
    )
    .height(1);

    let rows: Vec<Row> = window
        .iter()
        .zip(&places)
        .enumerate()
        .map(|(i, (&email, &place))| {
            list_row(
                app,
                email,
                place,
                start + i == app.list_index,
                has_selection,
                layout,
            )
        })
        .collect();
    ROWS_BUILT.set(rows.len());

    let mut constraints = Vec::new();
    if has_selection {
        constraints.push(Constraint::Length(2));
    }
    constraints.push(Constraint::Length(unread_col_width as u16));
    constraints.push(Constraint::Length(date_width as u16));
    let subject_width = match layout {
        RowLayout::Wide { contact, subject } => {
            constraints.push(Constraint::Length(contact as u16));
            subject
        }
        RowLayout::Narrow { subject } => subject,
    };
    constraints.push(Constraint::Min(subject_width as u16));

    let table = Table::new(rows, constraints)
        .header(header)
        .column_spacing(1)
        .row_highlight_style(
            Style::default()
                .bg(theme::active().surface)
                .fg(theme::active().selection)
                .add_modifier(Modifier::BOLD),
        );

    // The table scrolls its rows to keep the selected one in view; given the
    // window alone, with the cursor at its own place in it, it draws what it
    // drew from every row.
    let mut state = TableState::default();
    state.select(Some(app.list_index.saturating_sub(start)));
    frame.render_stateful_widget(table, list_area, &mut state);
    if let Some(prompt) = app.note_prompt.as_ref() {
        render_note_presets(prompt, frame, list_area);
    }
}

/// The presets of a note prompt still choosing (PERSO-315), one per line in
/// a box at the bottom of the list, as the which-key popup lists a leader's
/// keys: the prompt line above the list is too narrow to name them all. A
/// done note leads with its result and the clear key.
pub(super) fn render_note_presets(prompt: &NotePrompt, frame: &mut Frame, area: Rect) {
    if prompt.stage != NoteStage::Choose {
        return;
    }
    let key = Style::default().fg(theme::active().accent);
    let text = Style::default().fg(theme::active().text);
    let muted = Style::default().fg(theme::active().text_muted);
    let width = area.width.saturating_sub(2).min(40) as usize;
    let mut lines: Vec<Line> = Vec::new();
    if let Some(result) = prompt
        .existing
        .as_ref()
        .filter(|note| note.state == mp_protocol::note::NoteState::Done)
        .and_then(|note| note.result.as_deref())
    {
        lines.push(Line::from(Span::styled(
            truncate(&format!("done: {result}"), width),
            muted,
        )));
    }
    if prompt.existing.is_some() {
        lines.push(Line::from(vec![
            Span::styled("\u{232b}     ", key),
            Span::styled("clear the note", text),
        ]));
    }
    for preset in &prompt.presets {
        let needs = if preset.needs_text { " \u{2026}" } else { "" };
        lines.push(Line::from(vec![
            Span::styled(format!("{:<6}", preset.key), key),
            Span::styled(
                truncate(&format!("{}{needs}", preset.label), width.saturating_sub(6)),
                text,
            ),
        ]));
    }
    lines.push(Line::from(vec![
        Span::styled("Space ", key),
        Span::styled("free text", text),
    ]));
    if !prompt.presets.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("\u{21e7}key  ", key),
            Span::styled(
                truncate("save, then send to agent", width.saturating_sub(6)),
                muted,
            ),
        ]));
    }
    let height = (lines.len() as u16 + 2).min(area.height);
    let box_width = (width as u16 + 2).min(area.width);
    let rect = Rect {
        x: area.x + area.width.saturating_sub(box_width),
        y: area.y + area.height.saturating_sub(height),
        width: box_width,
        height,
    };
    frame.render_widget(ratatui::widgets::Clear, rect);
    let block = Block::default()
        .title(" Note ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme::active().accent))
        .style(Style::default().bg(theme::active().panel_bg));
    frame.render_widget(Paragraph::new(lines).block(block), rect);
}

/// The columns a list row fills, by the width of the pane: the wide layout
/// has a contact column of its own, the narrow one folds what a row needs of
/// it into the subject column.
#[derive(Debug, Clone, Copy)]
enum RowLayout {
    Wide { contact: usize, subject: usize },
    Narrow { subject: usize },
}

/// One row of the list in either layout: the selection checkbox while a
/// selection is on, the status marker, the date, the contact cell in the wide
/// layout, then the subject cell with its badges and the flag star (#0007),
/// led in the narrow layout by what the missing contact column would have held.
fn list_row(
    app: &App,
    email: &EmailEntry,
    place: Place,
    is_cursor: bool,
    has_selection: bool,
    layout: RowLayout,
) -> Row<'static> {
    let is_in_selection = has_selection && app.is_selected(email);
    let mut cells = Vec::new();
    if has_selection {
        let icon = if is_in_selection {
            Span::styled("\u{f0134}", Style::default().fg(theme::active().selection))
        } else {
            Span::styled("\u{f0131}", Style::default().fg(theme::active().text_faint))
        };
        cells.push(Cell::from(icon));
    }
    // Read/answered/forwarded indicator (#TKT-0051).
    cells.push(Cell::from(status_marker(email)));
    cells.push(Cell::from(email.list_date_display().to_string()));
    match layout {
        RowLayout::Wide { contact, subject } => {
            cells.push(contact_cell(app, email, place, contact));
            cells.push(subject_cell(app, email, subject));
        }
        RowLayout::Narrow { subject } => {
            let lead = narrow_subject_prefix(app, email, place, subject);
            cells.push(subject_cell_after(email, lead, subject));
        }
    }
    Row::new(cells).style(list_row_style(email, place, is_cursor, is_in_selection))
}

#[cfg(test)]
mod badge_tests {
    use super::*;

    fn entry(is_invite: bool, has_att: bool) -> EmailEntry {
        EmailEntry {
            draft_sync: None,
            msg: Some(crate::app::MessageRef::new(1)),
            draft_id: None,
            skip: None,
            selector: None,
            from: "a".into(),
            to: "b".into(),
            cc: None,
            reply_to: None,
            bcc: None,
            subject: "S".into(),
            status: "inbox".into(),
            date_display: "2026-07-01".into(),
            date_sort: "2026-07-01T00:00:00".into(),
            has_attachments: has_att,
            read: false,
            answered: false,
            forwarded: false,
            flagged: false,
            is_invite,
            note: None,
            conv: None,
        }
    }

    /// An expanded member of a conversation, in Sent, from `Ivana` unless it is
    /// the user's own.
    fn member(own: bool) -> EmailEntry {
        let mut e = entry(false, false);
        e.from = "Ivana".into();
        e.conv = Some(crate::app::ConvRole::Member {
            thread_id: "<t@example.com>".into(),
            mailbox: "sent".into(),
            own,
        });
        e
    }

    /// A conversation header of three messages, expanded or not.
    fn header(expanded: bool) -> EmailEntry {
        let mut e = entry(false, false);
        e.conv = Some(crate::app::ConvRole::Header(crate::app::ConvHeader {
            thread_id: "<t@example.com>".into(),
            count: 3,
            expanded,
            ..Default::default()
        }));
        e
    }

    /// PERSO-179: an expanded conversation is one block, its header and
    /// members on the quieter panel tone, its members hung on tees and the
    /// last one on a corner; the row after it, and a collapsed conversation,
    /// stand alone on the pane's own background.
    #[test]
    fn an_expanded_conversation_is_one_block_that_ends_on_its_last_member() {
        crate::theme::init(crate::theme::DEFAULT_THEME_NAME);
        let (open, first, last, after) = (
            header(true),
            member(true),
            member(false),
            entry(false, false),
        );
        let rows = [&open, &first, &last, &after];
        assert_eq!(
            places(&rows),
            [
                Place::OpenHeader,
                Place::Member,
                Place::LastMember,
                Place::Alone
            ]
        );
        let closed = header(false);
        assert_eq!(places(&[&closed, &after]), [Place::Alone, Place::Alone]);
        assert_eq!(
            places(&[&open, &first, &header(true)])[1],
            Place::LastMember
        );

        assert_eq!(Place::Member.branch(), MEMBER_BRANCH);
        assert_eq!(Place::LastMember.branch(), MEMBER_LAST);
        assert!(MEMBER_BRANCH.contains('\u{251c}') && MEMBER_LAST.contains('\u{2514}'));

        let panel = Some(theme::active().panel_bg);
        for place in [Place::OpenHeader, Place::Member, Place::LastMember] {
            assert_eq!(
                list_row_style(&first, place, false, false).bg,
                panel,
                "{place:?}"
            );
        }
        assert_eq!(list_row_style(&after, Place::Alone, false, false).bg, None);
        assert_eq!(
            list_row_style(&first, Place::Member, true, false).bg,
            Some(theme::active().surface),
            "the cursor's fill wins on its own row"
        );
        assert_ne!(
            theme::active().panel_bg,
            theme::active().bg,
            "a visible tint"
        );
        assert_ne!(theme::active().panel_bg, theme::active().surface);
    }

    /// PERSO-179: a member prints its sender where other rows print the
    /// subject, "Me" for the user's own and "Draft" for a draft, as the
    /// desktop does; any other row keeps its subject.
    #[test]
    fn a_member_names_its_sender_and_the_users_own_reads_me() {
        assert_eq!(row_text(&member(true)), OWN_SENDER);
        let mut draft = member(true);
        draft.msg = None;
        draft.draft_id = Some("d1".into());
        assert_eq!(row_text(&draft), "Draft");
        assert_eq!(row_text(&member(false)), "Ivana");
        assert_eq!(row_text(&entry(false, false)), "S");
        assert!(member(true).member_own());
        assert!(!member(false).member_own());
        assert!(!entry(false, false).member_own(), "a flat row is no member");
    }

    /// PERSO-179: the mailbox label of the user's own member takes the theme's
    /// `accent` colour in its own span; another
    /// member's label keeps the row's style.
    #[test]
    fn the_users_own_member_label_is_tinted() {
        crate::theme::init(crate::theme::DEFAULT_THEME_NAME);
        let own = member_label_span("Sent".into(), true);
        assert_eq!(own.style.fg, Some(theme::active().accent));
        let other = member_label_span("Inbox".into(), false);
        assert_eq!(other.style, Style::default());
    }

    /// PERSO-179: in the narrow layout a long mailbox label is cut with an
    /// ellipsis so the sender after it stays visible, the label keeping what a
    /// short sender leaves and half the room against a long one.
    #[test]
    fn a_long_mailbox_label_gives_way_to_the_sender_in_the_narrow_layout() {
        let label = "Archive/2024/Projects";
        let lead_of = |email: &EmailEntry, width: usize| -> (String, usize) {
            let lead = member_lead(Place::Member, label, email, width);
            let width = lead.iter().map(|s| display_width(&s.content)).sum();
            (lead[1].content.to_string(), width)
        };
        let short = member(false);
        let (cut, lead) = lead_of(&short, 24);
        assert!(cut.ends_with('\u{2026}'), "{cut}");
        assert_eq!(lead + display_width("Ivana"), 24, "the sender fits whole");

        let mut long = member(false);
        long.from = "Ivana Petrova-Schmidt".into();
        let (cut, lead) = lead_of(&long, 24);
        assert!(cut.ends_with('\u{2026}'), "{cut}");
        assert_eq!(display_width(&cut), 9, "half the room after the branch");
        assert!(24 - lead >= 9, "the sender keeps the other half");

        let (whole, _) = lead_of(&short, 60);
        assert_eq!(whole, label, "a label that fits is not cut");
    }

    #[test]
    fn invite_badge_precedes_attachment_paperclip() {
        let p = invite_and_attachment_prefix(&entry(true, true));
        assert!(p.starts_with(INVITE_GLYPH), "prefix={p:?}");
        assert!(p.contains('\u{f0c6}'), "paperclip missing: {p:?}");
    }

    /// A mirrored draft leads with the glyph of its server state (#0143); one
    /// that is not mirrored, and received mail, show none.
    #[test]
    fn a_mirrored_draft_shows_its_server_state() {
        use mp_protocol::state::DraftSyncState;
        let mut e = entry(false, false);
        for (state, glyph) in [
            (DraftSyncState::Synced, DRAFT_SYNCED_GLYPH),
            (DraftSyncState::Pending, DRAFT_PENDING_GLYPH),
            (DraftSyncState::Conflict, DRAFT_CONFLICT_GLYPH),
            (DraftSyncState::Failed, DRAFT_FAILED_GLYPH),
        ] {
            e.draft_sync = Some(state);
            assert_eq!(invite_and_attachment_prefix(&e), format!("{glyph} "));
        }
        e.draft_sync = Some(DraftSyncState::Local);
        assert_eq!(invite_and_attachment_prefix(&e), "");
    }

    #[test]
    fn no_badge_for_plain_email() {
        assert_eq!(invite_and_attachment_prefix(&entry(false, false)), "");
    }

    #[test]
    fn invite_only_has_calendar_no_paperclip() {
        let p = invite_and_attachment_prefix(&entry(true, false));
        assert!(p.starts_with(INVITE_GLYPH));
        assert!(!p.contains('\u{f0c6}'));
    }

    /// A parse-skipped draft (#0080) is drawn as an error row: the warning
    /// glyph stands in for the invite/attachment badges, and the row takes the
    /// theme's `error` colour whenever it is not the cursor row (the cursor
    /// fill wins by design). The badges never show beside the warning glyph.
    #[test]
    fn a_parse_skipped_draft_renders_as_an_error_row() {
        crate::theme::init(crate::theme::DEFAULT_THEME_NAME);
        let mut e = entry(true, true);
        e.msg = None;
        e.skip = Some(mp_protocol::draft::DraftSkip {
            path: "/d/broken.md".to_string(),
            error: "boom".into(),
        });

        let prefix = invite_and_attachment_prefix(&e);
        assert!(prefix.starts_with(SKIP_GLYPH), "prefix={prefix:?}");
        assert!(
            !prefix.contains(INVITE_GLYPH),
            "no invite badge on an error row"
        );
        assert!(!prefix.contains('\u{f0c6}'), "no paperclip on an error row");

        let off_cursor = list_row_style(&e, Place::Alone, false, false);
        assert_eq!(off_cursor.fg, Some(theme::active().error));
    }

    /// The status column shows one glyph for a set of three (#TKT-0051), and
    /// the order is unread, answered, forwarded, read. Unread wins over the
    /// history glyphs because new mail is what the list exists to surface.
    #[test]
    fn the_status_marker_follows_the_precedence_unread_answered_forwarded_read() {
        let marker = |read, answered, forwarded| {
            let mut e = entry(false, false);
            e.read = read;
            e.answered = answered;
            e.forwarded = forwarded;
            status_marker(&e).content.to_string()
        };

        assert_eq!(marker(false, true, true), UNREAD_GLYPH);
        assert_eq!(marker(true, true, true), ANSWERED_GLYPH);
        assert_eq!(marker(true, false, true), FORWARDED_GLYPH);
        assert_eq!(marker(true, false, false), " ");
    }

    /// The flag star is orthogonal to the status axis (#0007): it shows for a
    /// starred message whether it is read or unread, in the theme's warning
    /// colour, and is absent otherwise.
    #[test]
    fn the_flag_star_shows_for_a_starred_message_in_its_own_colour() {
        let mut e = entry(false, false);
        assert!(flag_span(&e).is_none(), "an unflagged row has no star");
        e.flagged = true;
        let star = flag_span(&e).expect("a flagged row shows the star");
        assert_eq!(star.content, FLAG_GLYPH);
        assert_eq!(star.style.fg, Some(theme::active().warning));
        // Orthogonal to the read axis: still starred once read.
        e.read = true;
        assert!(flag_span(&e).is_some());
    }

    /// The note glyph (PERSO-315) names its state, each in its own colour,
    /// and follows the star, both costing the subject two columns each.
    #[test]
    fn the_note_glyph_names_its_state_after_the_star() {
        use mp_protocol::note::NoteState;
        let mut e = entry(false, false);
        assert!(note_span(&e).is_none(), "a row with no note has no glyph");
        for (state, glyph, colour) in [
            (NoteState::Open, NOTE_OPEN_GLYPH, theme::active().accent),
            (
                NoteState::HandedOff,
                NOTE_HANDED_OFF_GLYPH,
                theme::active().accent_alt,
            ),
            (NoteState::Done, NOTE_DONE_GLYPH, theme::active().success),
        ] {
            e.note = Some(state);
            let span = note_span(&e).expect("a noted row shows the glyph");
            assert_eq!(span.content, glyph, "{state:?}");
            assert_eq!(span.style.fg, Some(colour), "{state:?}");
        }
        e.flagged = true;
        let spans = subject_spans(&e, Vec::new(), "Hello", false, 40);
        let contents: Vec<&str> = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(contents[..4], [FLAG_GLYPH, " ", NOTE_DONE_GLYPH, " "]);
        assert_eq!(contents[4], "Hello");
    }

    /// Each glyph carries its own colour slot, so a theme can tell the three
    /// states apart without reading the subject line.
    #[test]
    fn each_status_marker_carries_its_own_colour() {
        let mut e = entry(false, false);
        assert_eq!(status_marker(&e).style.fg, Some(theme::active().unread));
        e.read = true;
        e.forwarded = true;
        assert_eq!(status_marker(&e).style.fg, Some(theme::active().accent_alt));
        e.answered = true;
        assert_eq!(status_marker(&e).style.fg, Some(theme::active().success));
    }
}

#[cfg(test)]
mod row_style_tests {
    use super::*;

    /// The background fill marks the focused row and nothing else: a
    /// toggle-selected row the cursor has left used to keep it, so two rows
    /// looked equally focused and the target of the next keystroke was
    /// ambiguous.
    #[test]
    fn only_the_cursor_row_gets_a_background() {
        assert_eq!(
            row_style(true, false, true).bg,
            Some(theme::active().surface)
        );
        assert_eq!(
            row_style(true, true, true).bg,
            Some(theme::active().surface)
        );
        assert_eq!(row_style(false, true, true).bg, None);
        assert_eq!(row_style(false, true, false).bg, None);
        assert_eq!(row_style(false, false, true).bg, None);
        assert_eq!(row_style(false, false, false).bg, None);
    }

    /// Without a background, the selection foreground is what still sets a
    /// selected row apart from its unselected neighbours (on top of the
    /// checkbox glyph in the marker column).
    #[test]
    fn selected_rows_keep_the_selection_foreground_and_unread_bold() {
        assert_eq!(
            row_style(false, true, true).fg,
            Some(theme::active().selection)
        );
        assert!(!row_style(false, true, true)
            .add_modifier
            .contains(Modifier::BOLD));
        assert_eq!(
            row_style(false, true, false).fg,
            Some(theme::active().selection)
        );
        assert!(row_style(false, true, false)
            .add_modifier
            .contains(Modifier::BOLD));
    }

    /// Unselected rows are untouched by the fix: unread bold, read muted.
    #[test]
    fn unselected_rows_keep_their_read_state_styling() {
        let unread = row_style(false, false, false);
        assert_eq!(unread.fg, Some(theme::active().text));
        assert!(unread.add_modifier.contains(Modifier::BOLD));

        let read = row_style(false, false, true);
        assert_eq!(read.fg, Some(theme::active().text_muted));
        assert!(!read.add_modifier.contains(Modifier::BOLD));
    }
}
