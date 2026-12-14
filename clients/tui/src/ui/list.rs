use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use ratatui::Frame;

use super::super::app::{
    extract_display_name, width_tier, App, DateGroup, EmailEntry, Focus, NotePrompt, NoteStage,
    TextInput, Tier, Tz,
};
use super::super::glyphs;
use super::super::theme;
use super::util::{display_width, truncate};
use super::widgets::card_titled;

/// The glyph of a draft's server state, `None` for one that is not mirrored.
fn draft_sync_glyph(state: mp_protocol::state::DraftSyncState) -> Option<&'static str> {
    use mp_protocol::state::DraftSyncState;
    match state {
        DraftSyncState::Local => None,
        DraftSyncState::Synced => Some(glyphs::SYNC_DONE.get()),
        DraftSyncState::Pending => Some(glyphs::SYNC_PENDING.get()),
        DraftSyncState::Conflict => Some(glyphs::SYNC_CONFLICT.get()),
        DraftSyncState::Failed => Some(glyphs::SYNC_FAILED.get()),
    }
}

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

    /// What an expanded member's contact cell starts with: the indent and
    /// the branch that hang it under its header (#0142), a tee for every
    /// member but the last, which closes the tree with a corner so the group
    /// visibly ends (PERSO-179).
    fn branch(self) -> String {
        let branch = if self == Place::LastMember {
            glyphs::TREE_LAST
        } else {
            glyphs::JOIN_LEFT
        };
        format!("  {} ", branch.get())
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

/// What an expanded member names as its sender (PERSO-179): [`DRAFT_SENDER`]
/// for a draft, [`OWN_SENDER`] for the user's own, the sender's display name
/// otherwise.
pub(super) fn member_sender(email: &EmailEntry) -> String {
    if email.draft_id.is_some() {
        DRAFT_SENDER.to_string()
    } else if email.member_own() {
        OWN_SENDER.to_string()
    } else {
        extract_display_name(&email.from)
    }
}

/// The marker column at the head of a row: the unread dot, or the selection
/// checkbox while a selection is on.
const MARKER_W: u16 = 2;

/// The sender column of a wide terminal (the cards design, PERSO-429).
const SENDER_W: u16 = 18;

/// The sender column of the narrow tier (`Tier::Narrow`, figure cards-05).
const SENDER_W_NARROW: u16 = 16;

/// The date column, right-aligned at the end of the row: `09:12`,
/// `Yesterday`, `Tue`, `3 Dec`, `3 Dec 24`.
const DATE_W: u16 = 9;

/// What the subject keeps before the sender column gives way to it.
const SUBJECT_MIN: u16 = 10;

/// Where the columns of a row start, in cells from the left edge of the
/// card's content: the marker at 0, the sender, a gap, the subject, the state
/// glyphs right before the date, the date at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Columns {
    sender_x: u16,
    sender_w: u16,
    subject_x: u16,
    date_x: u16,
}

impl Columns {
    /// The columns of a content `width` cells wide, the sender column
    /// [`SENDER_W_NARROW`] on a narrow terminal and never so wide that the
    /// subject keeps less than [`SUBJECT_MIN`].
    fn new(width: u16, narrow: bool) -> Self {
        let sender_w = sender_width(
            narrow,
            width.saturating_sub(MARKER_W + 1 + SUBJECT_MIN + 1 + DATE_W),
        );
        Self {
            sender_x: MARKER_W,
            sender_w,
            subject_x: MARKER_W + sender_w + 1,
            date_x: width.saturating_sub(DATE_W),
        }
    }
}

/// The sender column's width: [`SENDER_W`], [`SENDER_W_NARROW`] on a narrow
/// terminal, at most `room`.
fn sender_width(narrow: bool, room: u16) -> u16 {
    let base = if narrow { SENDER_W_NARROW } else { SENDER_W };
    base.min(room)
}

/// The two columns of a list with neither marker nor date, the contacts
/// list's: a name as wide as the mail list's sender column, then the rest
/// after a one-cell gap, which keeps at least [`SUBJECT_MIN`] as the
/// subject does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NameColumns {
    /// The name column's width, from the content's left edge.
    pub(super) name_w: u16,
    /// Where the rest starts.
    pub(super) rest_x: u16,
}

impl NameColumns {
    /// The columns of a content `width` cells wide.
    pub(super) fn new(width: u16, narrow: bool) -> Self {
        let name_w = sender_width(narrow, width.saturating_sub(1 + SUBJECT_MIN));
        Self {
            name_w,
            rest_x: name_w + 1,
        }
    }
}

/// The cursor's place in a list of `len` rows, ` 7/13 ` in `text_faint` at
/// the right of a card's bottom border; `None` for an empty list.
pub(super) fn position_counter(cursor: usize, len: usize) -> Option<Line<'static>> {
    let last = len.checked_sub(1)?;
    Some(
        Line::from(vec![
            Span::raw(" "),
            Span::styled(
                format!("{}/{len}", cursor.min(last) + 1),
                Style::default().fg(theme::active().text_faint),
            ),
            Span::raw(" "),
        ])
        .alignment(Alignment::Right),
    )
}

/// A list's one-line input over its rows, the search line: `prefix` in the
/// accent, the typed text, scrolled to keep its end within `width`, then
/// `caret` in the accent while the input has the keyboard.
pub(super) fn input_line(
    prefix: &'static str,
    typed: &str,
    width: u16,
    caret: Option<&'static str>,
) -> Line<'static> {
    let accent = Style::default().fg(theme::active().accent);
    let avail = usize::from(width)
        .saturating_sub(display_width(prefix))
        .saturating_sub(caret.map_or(0, display_width));
    let mut spans = vec![
        Span::styled(prefix, accent),
        Span::styled(
            super::util::scrolled_input_value(typed, avail),
            Style::default().fg(theme::active().text),
        ),
    ];
    spans.extend(caret.map(|caret| Span::styled(caret, accent)));
    Line::from(spans)
}

/// The date column of a row (PERSO-429): the time for today, `Yesterday`,
/// the weekday within the week, the day and month within the year, the year
/// after them before it, each in `zone` against `now`. `date_sort` is the
/// sort key, UTC `%Y-%m-%dT%H:%M:%S`; `None` when it does not parse. A date
/// after today takes the dated form.
pub(super) fn relative_date(date_sort: &str, now: DateTime<Utc>, zone: Tz) -> Option<String> {
    let (at, today) = local_date(date_sort, now, zone)?;
    Some(day_name(
        at,
        today,
        &at.format("%H:%M").to_string(),
        "%b %y",
    ))
}

/// The reader header's date (cards-01): the day as [`relative_date`] names
/// it with the time of day after it, `Today 09:12`, `Yesterday 17:30`,
/// `Tue 08:05`, `30 Nov 17:30`, and another year's with its full year,
/// `3 Dec 2025 17:30`, which the header has the room for.
pub(super) fn relative_date_time(date_sort: &str, now: DateTime<Utc>, zone: Tz) -> Option<String> {
    let (at, today) = local_date(date_sort, now, zone)?;
    let day = day_name(at, today, "Today", "%b %Y");
    Some(format!("{day} {}", at.format("%H:%M")))
}

/// The day alone of [`relative_date_time`]: `Today`, `Yesterday`, `Tue`,
/// `30 Nov`, `3 Dec 2025`.
pub(super) fn relative_day(date_sort: &str, now: DateTime<Utc>, zone: Tz) -> Option<String> {
    let (at, today) = local_date(date_sort, now, zone)?;
    Some(day_name(at, today, "Today", "%b %Y"))
}

/// `date_sort` (UTC `%Y-%m-%dT%H:%M:%S`) in `zone`, with today's date
/// there; `None` when it does not parse.
fn local_date(date_sort: &str, now: DateTime<Utc>, zone: Tz) -> Option<(DateTime<Tz>, NaiveDate)> {
    let at = NaiveDateTime::parse_from_str(date_sort.get(..19)?, "%Y-%m-%dT%H:%M:%S")
        .ok()?
        .and_utc()
        .with_timezone(&zone);
    Some((at, now.with_timezone(&zone).date_naive()))
}

/// The day of `at` as the list names it against `today`: `today_name`,
/// `Yesterday`, the weekday within the week, the day and month within the
/// year, else the day with the month and year in `other_year`'s format.
fn day_name(at: DateTime<Tz>, today: NaiveDate, today_name: &str, other_year: &str) -> String {
    let day = at.date_naive();
    match (today - day).num_days() {
        0 => today_name.to_string(),
        1 => "Yesterday".to_string(),
        2..=6 => at.format("%a").to_string(),
        _ if day.year() == today.year() => format!("{} {}", day.day(), at.format("%b")),
        _ => format!("{} {}", day.day(), at.format(other_year)),
    }
}

/// The state glyphs of a row, in the order they stand before its date:
/// invitation, answered, forwarded, note, flag, attachment, a draft in the
/// conversation, a draft being sent (`sending`), the draft's server state,
/// an approved draft, the order of the desktop row's badges (PERSO-442).
/// The flag takes the `flag` slot, sending `info`, approved `success`, the
/// others `text_muted`; a parse-skipped draft (#0080) shows the warning
/// glyph alone, in `error`.
///
/// An expanded conversation leaves the attachment to the member that holds
/// the file, which draws it on its own row.
fn state_glyphs(email: &EmailEntry, sending: bool) -> Vec<Span<'static>> {
    let theme = theme::active();
    if email.skip.is_some() {
        return vec![Span::styled(
            glyphs::PARSE_SKIP.get(),
            Style::default().fg(theme.error),
        )];
    }
    let muted = Style::default().fg(theme.text_muted);
    let flag = Style::default().fg(theme.flag);
    [
        email.is_invite.then_some((glyphs::INVITE.get(), muted)),
        email.answered.then_some((glyphs::ANSWERED.get(), muted)),
        email.forwarded.then_some((glyphs::FORWARDED.get(), muted)),
        email.note.map(|state| (note_glyph(state).0, muted)),
        email.flagged.then_some((glyphs::FLAG.get(), flag)),
        (email.has_attachments && !email.header().is_some_and(|h| h.expanded && h.expandable()))
            .then_some((glyphs::ATTACHMENT.get(), muted)),
        email
            .header()
            .is_some_and(|h| h.has_draft)
            .then_some((glyphs::DRAFTS.get(), muted)),
        sending.then_some((glyphs::SENDING.get(), Style::default().fg(theme.info))),
        email
            .draft_sync
            .and_then(draft_sync_glyph)
            .map(|glyph| (glyph, muted)),
        email
            .approved_draft()
            .map(|_| (glyphs::APPROVED.get(), Style::default().fg(theme.success))),
    ]
    .into_iter()
    .flatten()
    // A glyph the plain set leaves out (the draft's) takes no column.
    .filter(|(glyph, _)| !glyph.is_empty())
    .map(|(glyph, style)| Span::styled(glyph, style))
    .collect()
}

/// What one row of the list draws, column by column, before the cursor
/// decides its ground.
struct RowSpec {
    /// The unread dot, or the checkbox while a selection is on.
    marker: Option<Span<'static>>,
    /// The branch an expanded member hangs from, empty on other rows.
    branch: String,
    sender: String,
    sender_style: Style,
    /// The ` 3` of a conversation of several, kept whole after the sender.
    count: Option<String>,
    /// The subject, or the mailbox of an expanded member.
    subject: String,
    subject_style: Style,
    glyphs: Vec<Span<'static>>,
    date: String,
    unread: bool,
    /// The `panel_bg` of an expanded conversation (PERSO-179), off the cursor.
    tint: Option<Color>,
}

/// The [`RowSpec`] of `email`.
///
/// A flat row names its contact; a conversation of several its
/// participants and its count, the count faint after them; an expanded
/// member its sender on its branch (PERSO-179) and its mailbox in the
/// subject column, in `accent` for the user's own message. An unread row
/// carries the dot, its sender in bold and its subject and date in `text`; a
/// read row its subject in `text_muted`. A toggle-selected row takes the
/// `selection` foreground and a parse-skipped draft (#0080) `error`.
fn row_spec(
    app: &App,
    email: &EmailEntry,
    place: Place,
    has_selection: bool,
    now: DateTime<Utc>,
    zone: Tz,
) -> RowSpec {
    let theme = theme::active();
    let unread = !email.read;
    let selected = has_selection && app.is_selected(email);
    let marker = if has_selection {
        Some(if selected {
            Span::styled(
                glyphs::CHECKBOX_CHECKED_OUTLINE.get(),
                Style::default().fg(theme.selection),
            )
        } else {
            Span::styled(
                glyphs::CHECKBOX_BLANK.get(),
                Style::default().fg(theme.text_faint),
            )
        })
    } else {
        unread.then(|| Span::styled(glyphs::UNREAD.get(), Style::default().fg(theme.signal)))
    };
    let over = |own: Color| {
        if email.skip.is_some() {
            theme.error
        } else if selected {
            theme.selection
        } else {
            own
        }
    };
    let mut sender_style = Style::default().fg(over(theme.text));
    if unread {
        sender_style = sender_style.add_modifier(Modifier::BOLD);
    }
    let subject_fg = if unread { theme.text } else { theme.text_muted };
    let (branch, sender, count, subject, subject_fg) = match email.member_mailbox() {
        Some(mailbox) => (
            place.branch(),
            member_sender(email),
            None,
            app.mailbox_label(mailbox),
            if email.member_own() {
                theme.accent
            } else {
                subject_fg
            },
        ),
        None => {
            let (sender, count) = match email.header() {
                Some(header) if header.count > 1 && !header.participants.is_empty() => (
                    header.participants.join(", "),
                    Some(format!(" {}", header.count)),
                ),
                // The display name only, whatever the entry's source left
                // in the field: a name read off its header stays as it is.
                _ => (
                    extract_display_name(email.display_contact(app.active_kind())),
                    None,
                ),
            };
            (
                String::new(),
                sender,
                count,
                email.subject.clone(),
                subject_fg,
            )
        }
    };
    RowSpec {
        marker,
        branch,
        sender,
        sender_style,
        count,
        subject,
        subject_style: Style::default().fg(over(subject_fg)),
        glyphs: state_glyphs(email, app.is_sending(email)),
        date: relative_date(email.list_date_sort(), now, zone)
            .unwrap_or_else(|| email.list_date_display().to_string()),
        unread,
        tint: place.grouped().then_some(theme.panel_bg),
    }
}

/// The cursor on a row: none, the focused card's, or the unfocused card's.
/// The sidebar's rows take the same cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowCursor {
    Off,
    /// The `surface` fill and the orange [`glyphs::CURSOR_BAR`].
    Focused,
    /// The `soft` fill, no bar: the card keeps its place without the focus.
    Soft,
}

/// Paint `cursor` on the line of `fill`, the card's inner width with its
/// padding columns: its fill, and the bar in the left padding column for
/// the focused one. `Off` paints nothing.
pub(super) fn paint_row_cursor(buf: &mut Buffer, fill: Rect, cursor: RowCursor) {
    let theme = theme::active();
    let ground = match cursor {
        RowCursor::Off => return,
        RowCursor::Focused => theme.surface,
        RowCursor::Soft => theme.soft,
    };
    buf.set_style(fill, Style::default().bg(ground));
    if cursor == RowCursor::Focused {
        buf.set_string(
            fill.x,
            fill.y,
            glyphs::CURSOR_BAR.get(),
            Style::default().fg(theme.signal),
        );
    }
}

/// Draw `row` on the line of `fill`, the card's inner width with its padding
/// columns, its columns `cols` counted from `content_x`.
///
/// The cursor fills the whole of `fill`; the focused one sets its bar in the
/// left padding column, and turns the faint count and date `text_muted` so
/// they hold on the `surface` fill. The text keeps its own colours on the
/// cursor row. The sender is truncated before its count, the subject before
/// the state glyphs, every cut on a whole cell.
fn draw_row(
    buf: &mut Buffer,
    fill: Rect,
    content_x: u16,
    cols: Columns,
    row: &RowSpec,
    cursor: RowCursor,
) {
    let theme = theme::active();
    if let (RowCursor::Off, Some(tint)) = (cursor, row.tint) {
        buf.set_style(fill, Style::default().bg(tint));
    }
    paint_row_cursor(buf, fill, cursor);
    let faint = Style::default().fg(if cursor == RowCursor::Focused {
        theme.text_muted
    } else {
        theme.text_faint
    });
    let y = fill.y;
    let x = |offset: u16| content_x + offset;

    if let Some(marker) = &row.marker {
        buf.set_span(x(0), y, marker, MARKER_W);
    }

    let count_w = row.count.as_deref().map_or(0, display_width);
    let room = usize::from(cols.sender_w).saturating_sub(count_w);
    let name = truncate(&row.sender, room.saturating_sub(display_width(&row.branch)));
    let (after, _) = buf.set_stringn(x(cols.sender_x), y, &row.branch, room, faint);
    let (after, _) = buf.set_stringn(after, y, &name, room, row.sender_style);
    if let Some(count) = &row.count {
        buf.set_stringn(after, y, count, count_w, faint);
    }

    let date = truncate(&row.date, usize::from(DATE_W));
    let date_style = if row.unread {
        Style::default().fg(theme.text)
    } else {
        faint
    };
    let date_x = cols.date_x + DATE_W - display_width(&date) as u16;
    buf.set_string(x(date_x), y, &date, date_style);

    // Each glyph takes two cells, its own and a space, the last one's space
    // the gap before the date.
    let fit = usize::from(cols.date_x.saturating_sub(cols.subject_x + 1) / 2);
    let shown = &row.glyphs[..row.glyphs.len().min(fit)];
    let subject_end = if shown.is_empty() {
        cols.date_x.saturating_sub(1)
    } else {
        let gx = cols.date_x - 2 * shown.len() as u16;
        for (i, glyph) in shown.iter().enumerate() {
            buf.set_span(x(gx + 2 * i as u16), y, glyph, 2);
        }
        gx.saturating_sub(1)
    };
    let width = usize::from(subject_end.saturating_sub(cols.subject_x));
    buf.set_stringn(
        x(cols.subject_x),
        y,
        truncate(&row.subject, width),
        width,
        row.subject_style,
    );
}

/// The title of the list card after its name: the mailbox's unread count in
/// `signal` and ` unread` in `text_muted`, nothing when none is unread.
fn unread_title(app: &App) -> Vec<Span<'static>> {
    let theme = theme::active();
    match app.mailbox_unread.get(app.active_mailbox) {
        Some(&n) if n > 0 => vec![
            Span::styled(
                n.to_string(),
                Style::default()
                    .fg(theme.signal)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" unread", Style::default().fg(theme.text_muted)),
        ],
        _ => Vec::new(),
    }
}

/// The glyph of a note's state and its colour (PERSO-315): the accent while
/// it waits, the second accent once handed off, success once done.
pub(super) fn note_glyph(state: mp_protocol::note::NoteState) -> (&'static str, Color) {
    use mp_protocol::note::NoteState;
    let theme = theme::active();
    match state {
        NoteState::Open => (glyphs::NOTE_OPEN.get(), theme.accent),
        NoteState::HandedOff => (glyphs::NOTE_HANDED_OFF.get(), theme.accent_alt),
        NoteState::Done => (glyphs::NOTE_DONE.get(), theme.success),
    }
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
                Span::styled(glyphs::INPUT_CARET.get(), accent),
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

thread_local! {
    /// The lines the last frame drawn on this thread built, read back by
    /// [`rows_built`].
    static ROWS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    /// Builds a row for every entry of the list, the builder before the
    /// windowed one, so a test can compare the frames of the two cell by cell.
    pub(super) static FULL_BUILD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// How many list lines the last frame drawn on this thread built, its rows
/// and the date headings between them: at most the lines the pane shows,
/// whatever the length of the list (the harness's `tui.rows_built_per_frame`
/// and the tests read it).
pub(super) fn rows_built() -> usize {
    ROWS_BUILT.get()
}

/// One line of the list pane (PERSO-429): the heading of the date group the
/// row below it opens, or a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListLine {
    Heading(DateGroup),
    Row(usize),
}

/// The lines a pane of `shown` lines draws of a list of `len` rows with the
/// cursor on `cursor`, `heading` naming the group a row opens: the first
/// page until the cursor passes it, then the page that ends on the cursor's
/// row, where a table scrolling to keep the selected row in view puts them.
/// It walks back from the cursor over one page, so its cost is the pane's
/// height whatever the length of the list.
fn list_window(
    cursor: usize,
    len: usize,
    shown: u16,
    heading: impl Fn(usize) -> Option<DateGroup>,
) -> Vec<ListLine> {
    let shown = usize::from(shown);
    if len == 0 || shown == 0 {
        return Vec::new();
    }
    let selected = cursor.min(len - 1);
    // The page ending on the cursor, bottom up.
    let mut lines = Vec::with_capacity(shown);
    let mut row = selected;
    let top = loop {
        lines.push(ListLine::Row(row));
        if lines.len() == shown {
            break false;
        }
        if let Some(group) = heading(row) {
            lines.push(ListLine::Heading(group));
            if lines.len() == shown {
                break row == 0;
            }
        }
        if row == 0 {
            break true;
        }
        row -= 1;
    };
    lines.reverse();
    if top {
        // The cursor is on the first page: fill it down past the cursor.
        for row in selected + 1..len {
            if lines.len() == shown {
                break;
            }
            if let Some(group) = heading(row) {
                lines.push(ListLine::Heading(group));
            }
            if lines.len() < shown {
                lines.push(ListLine::Row(row));
            }
        }
    }
    lines
}

/// A date group's heading line (PERSO-429): its label in `text_faint` at the
/// rows' first column, then a rule in `border` to the content's right edge.
fn draw_heading(buf: &mut Buffer, area: Rect, y: u16, group: DateGroup) {
    let theme = theme::active();
    let width = usize::from(area.width);
    let (after, _) = buf.set_stringn(
        area.x,
        y,
        group.label(),
        width,
        Style::default().fg(theme.text_faint),
    );
    let right = area.x + area.width;
    if after + 1 < right {
        buf.set_string(
            after + 1,
            y,
            glyphs::RULE.get().repeat(usize::from(right - after - 1)),
            Style::default().fg(theme.border),
        );
    }
}

pub(super) fn render_email_list(app: &mut App, frame: &mut Frame, area: Rect) {
    ROWS_BUILT.set(0);
    // The list keeps the focus while the search line has the keyboard.
    let focused = matches!(app.focus, Focus::List | Focus::Search);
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
        app.active_label().to_string()
    } else {
        format!("{} ({})", app.active_label(), narrowings.join(", "))
    };
    // The jump-to-date and attach prompts name their keys on the pane's
    // bottom border (PERSO-403), as the search overlay does: the bar below
    // names none while a text input holds the keyboard, and the prompt's own
    // row is the typed text's. It reads the input the dispatcher sends the
    // keys to, so an overlay over an armed prompt hides the keys too.
    // Otherwise the border names the cursor's place in the list.
    let prompt_keys = match app.text_input() {
        Some(TextInput::JumpDate) => Some(" Enter: go | Esc: cancel "),
        Some(TextInput::AttachFile) => Some(" Enter: attach | Esc: cancel "),
        _ => None,
    };
    let bottom = match prompt_keys {
        Some(keys) => Some(Line::from(keys).alignment(Alignment::Center)),
        None => position_counter(app.list_index, app.visible.len()),
    };
    let block = card_titled(&title, unread_title(app), focused, bottom);
    // The cursor fills the card's padding columns too.
    let framed = Block::bordered().inner(area);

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
    // The paging keys read this back: the lines the pane shows, rows and
    // date headings alike, with no column header above them.
    app.list_viewport_rows = list_area.height;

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
        let caret =
            (app.focus == Focus::Search || inline.is_some()).then_some(glyphs::INPUT_CARET.get());
        frame.render_widget(
            Paragraph::new(input_line(prefix, typed, search_rect.width, caret)),
            search_rect,
        );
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

    let has_selection = !app.selection.is_empty();
    let now = crate::app::calendar_now();
    let zone = app.calendar_view.zone;
    let lines = list_window(
        app.list_index,
        app.visible.len(),
        app.list_viewport_rows,
        |row| app.list_heading(row, now, zone),
    );
    // The rows drawn, `start..end`, and the heading lines between them.
    let drawn: Vec<usize> = lines
        .iter()
        .filter_map(|line| match *line {
            ListLine::Row(row) => Some(row),
            ListLine::Heading(_) => None,
        })
        .collect();
    let (start, end) = match (drawn.first(), drawn.last()) {
        (Some(&start), Some(&last)) => (start, last + 1),
        _ => (0, 0),
    };
    let headings = lines.len() - drawn.len();
    // The rows built: the page drawn, or in a test every row of the list,
    // the build before the windowed one, of which the same page is drawn.
    let (first, last) = (start, end);
    #[cfg(test)]
    let (first, last) = if FULL_BUILD.get() {
        (0, app.visible.len())
    } else {
        (first, last)
    };
    // The rows built, plus the one below them: a member's tree glyph
    // depends on whether the next row goes on with its conversation.
    let lookahead = (last + 1).min(app.visible.len());
    let window: Vec<&EmailEntry> = app.visible[first..lookahead]
        .iter()
        .filter_map(|&i| app.emails.get(i))
        .collect();
    let mut places = places(&window);
    places.truncate(last - first);

    let rows: Vec<RowSpec> = window
        .iter()
        .zip(&places)
        .map(|(&email, &place)| row_spec(app, email, place, has_selection, now, zone))
        .collect();
    ROWS_BUILT.set(rows.len() + headings);

    let narrow = width_tier(app.terminal_width) == Tier::Narrow;
    let cols = Columns::new(list_area.width, narrow);
    let buf = frame.buffer_mut();
    for (y, line) in (list_area.y..).zip(&lines) {
        let index = match *line {
            ListLine::Heading(group) => {
                draw_heading(buf, list_area, y, group);
                continue;
            }
            ListLine::Row(index) => index,
        };
        let Some(row) = rows.get(index - first) else {
            continue;
        };
        let cursor = match (index == app.list_index, focused) {
            (false, _) => RowCursor::Off,
            (true, true) => RowCursor::Focused,
            (true, false) => RowCursor::Soft,
        };
        let fill = Rect {
            y,
            height: 1,
            ..framed
        };
        draw_row(buf, fill, list_area.x, cols, row, cursor);
    }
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
            Span::styled(format!("{:<6}", glyphs::BACKSPACE.get()), key),
            Span::styled("clear the note", text),
        ]));
    }
    for preset in &prompt.presets {
        let needs = if preset.needs_text {
            format!(" {}", glyphs::ELLIPSIS.get())
        } else {
            String::new()
        };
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
            Span::styled(format!("{}key  ", glyphs::SHIFT.get()), key),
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

/// The note prompt over a card other than the list (PERSO-429): `n` opens
/// it from the reader too, and where the list is not drawn (one card below
/// 100 columns, a zoom) the prompt line takes the card's first content row
/// and its presets the box at the bottom, as over the list.
pub(super) fn render_note_prompt_over(app: &App, frame: &mut Frame, card: Rect) {
    let Some(prompt) = app.note_prompt.as_ref() else {
        return;
    };
    let inner = Block::bordered()
        .padding(ratatui::widgets::Padding::uniform(1))
        .inner(card);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let line = Rect { height: 1, ..inner };
    let buf = frame.buffer_mut();
    for x in line.x..line.x + line.width {
        buf[(x, line.y)].set_symbol(" ");
    }
    frame.render_widget(
        Paragraph::new(note_prompt_line(prompt, line.width as usize, false)),
        line,
    );
    let below = Rect {
        y: inner.y + 1,
        height: inner.height - 1,
        ..inner
    };
    render_note_presets(prompt, frame, below);
}

/// The list card of the cards design (PERSO-429, unit 4), drawn whole on the
/// golden mail fixture: its cursor row, its title and its bottom border.
#[cfg(test)]
mod card_frame_tests {
    use std::sync::Arc;

    use crossterm::event::{KeyCode, KeyEvent};
    use ratatui::buffer::Buffer;

    use super::super::golden_frames::{mail_fixture, render_buffer, text_rows, HEIGHT, WIDTH};
    use super::*;

    /// The first cell `(x, y)` of the first run of cells that spells
    /// `needle` in `rows` and the columns before `right`.
    fn find(
        buffer: &Buffer,
        needle: &str,
        rows: std::ops::Range<u16>,
        right: u16,
    ) -> Option<(u16, u16)> {
        let wanted: Vec<String> = needle.chars().map(String::from).collect();
        for y in rows {
            for x in 0..right.saturating_sub(wanted.len() as u16) {
                let spells = wanted
                    .iter()
                    .enumerate()
                    .all(|(i, c)| buffer[(x + i as u16, y)].symbol() == c);
                if spells {
                    return Some((x, y));
                }
            }
        }
        None
    }

    /// Where `needle` first stands anywhere in the frame.
    fn at(buffer: &Buffer, needle: &str) -> (u16, u16) {
        let area = *buffer.area();
        find(buffer, needle, 0..area.height, area.width)
            .unwrap_or_else(|| panic!("no cell spells {needle}:\n{}", text_rows(buffer)))
    }

    /// Where `needle` first stands inside the list card, below its title
    /// and left of its right border: the reader beside it repeats the
    /// sender and the subject.
    fn in_list(buffer: &Buffer, needle: &str) -> (u16, u16) {
        let (tx, ty) = at(buffer, "unread");
        let right = (tx..buffer.area().width)
            .find(|&x| buffer[(x, ty)].symbol() == "\u{256e}")
            .expect("the card's top right corner");
        find(buffer, needle, ty + 1..buffer.area().height, right)
            .unwrap_or_else(|| panic!("no list cell spells {needle}:\n{}", text_rows(buffer)))
    }

    /// The `x` of the cursor bar on row `y`, if any.
    fn bar_on(buffer: &Buffer, y: u16) -> Option<u16> {
        (0..buffer.area().width).find(|&x| buffer[(x, y)].symbol() == glyphs::CURSOR_BAR.rich)
    }

    /// The focused cursor row: the `surface` fill, the orange bar in the
    /// card's padding column, and the text in its own colours, the subject of
    /// an unread letter in `text`, its dot in `signal`.
    #[test]
    fn the_focused_cursor_row_is_filled_and_barred_and_keeps_its_colours() {
        let mut app = mail_fixture();
        let buffer = render_buffer(&mut app, WIDTH, HEIGHT);
        let theme = theme::active();
        let (sx, y) = in_list(&buffer, "Einla");
        assert_eq!(buffer[(sx, y)].fg, theme.text, "the unread subject");
        assert_eq!(buffer[(sx, y)].bg, theme.surface);
        let bar = bar_on(&buffer, y).expect("the cursor bar");
        assert_eq!(buffer[(bar, y)].fg, theme.signal);
        assert_eq!(buffer[(bar, y)].bg, theme.surface);
        // The bar sits in the padding column, the dot two cells after it.
        assert_eq!(buffer[(bar + 1, y)].symbol(), glyphs::UNREAD.rich);
        assert_eq!(buffer[(bar + 1, y)].fg, theme.signal);
        let (px, _) = in_list(&buffer, "Planung");
        assert_eq!(px, bar + 3, "marker of two before the sender");
        assert_eq!(buffer[(px, y)].fg, theme.text);
        assert!(buffer[(px, y)].modifier.contains(Modifier::BOLD));
    }

    /// An unfocused list keeps its cursor as a `soft` fill with no bar.
    #[test]
    fn the_unfocused_cursor_row_is_soft_and_has_no_bar() {
        let mut app = mail_fixture();
        app.focus = Focus::Sidebar;
        let buffer = render_buffer(&mut app, WIDTH, HEIGHT);
        let (sx, y) = in_list(&buffer, "Einla");
        assert_eq!(buffer[(sx, y)].bg, theme::active().soft);
        assert_eq!(bar_on(&buffer, y), None);
    }

    /// No column header row; the title names the unread letters beside its
    /// pill, the bottom border the cursor's position.
    #[test]
    fn the_card_has_no_header_and_names_unread_and_position() {
        let mut app = mail_fixture();
        app.list_index = 1;
        let buffer = render_buffer(&mut app, WIDTH, HEIGHT);
        let text = text_rows(&buffer);
        for header in ["CONTACT", "SUBJECT", "DATE"] {
            assert!(!text.contains(header), "{header}: {text}");
        }
        let (x, y) = at(&buffer, "2 unread");
        assert_eq!(buffer[(x, y)].fg, theme::active().signal);
        assert_eq!(buffer[(x + 2, y)].fg, theme::active().text_muted);
        let (px, py) = at(&buffer, " 2/5 ");
        assert_eq!(buffer[(px + 1, py)].fg, theme::active().text_faint);
        assert!(py > y, "in the bottom border");
        let (_, row) = in_list(&buffer, "Planung");
        assert_eq!(row, y + 3, "the first row under its group's heading");
    }

    /// The fixture's frame is Friday 31 July 2026: the 28th and the 27th are
    /// this week, the 26th, the 24th and the 21st last week. A heading line
    /// stands above the first row of each group, the label in `text_faint`
    /// at the rows' first column and a rule in `border` to the card's
    /// content edge, and none inside a group.
    #[test]
    fn a_heading_line_opens_each_date_group() {
        let mut app = mail_fixture();
        let buffer = render_buffer(&mut app, WIDTH, HEIGHT);
        let theme = theme::active();
        let (_, title) = at(&buffer, "unread");
        let (hx, hy) = in_list(&buffer, "this week");
        assert_eq!(hy, title + 2, "right under the top padding");
        assert_eq!(buffer[(hx, hy)].fg, theme.text_faint);
        let rule = hx + "this week".len() as u16 + 1;
        assert_eq!(buffer[(rule, hy)].symbol(), "\u{2500}");
        assert_eq!(buffer[(rule, hy)].fg, theme.border);
        let bar = bar_on(&buffer, hy + 1).expect("the cursor on the first row");
        assert_eq!(hx, bar + 1, "the label stands where the row's marker does");
        let edge = (rule..buffer.area().width)
            .take_while(|&x| buffer[(x, hy)].symbol() == "\u{2500}")
            .last()
            .unwrap();
        assert_eq!(
            buffer[(edge + 2, hy)].symbol(),
            "\u{2502}",
            "the rule ends at the padding before the right border"
        );
        let (_, first) = in_list(&buffer, "Planung");
        assert_eq!(first, hy + 1);
        let (_, second) = in_list(&buffer, "Re: Sta");
        assert_eq!(second, first + 1, "no heading inside a group");
        let (lx, ly) = in_list(&buffer, "last week");
        assert_eq!((lx, ly), (hx, second + 1));
        let rows: Vec<u16> = (ly + 1..ly + 4).collect();
        for y in &rows {
            assert!(
                !row_text_of(&buffer, *y).contains("week"),
                "no heading inside last week:\n{}",
                text_rows(&buffer)
            );
        }
        assert_eq!(
            text_rows(&buffer).matches("week \u{2500}").count(),
            2,
            "two groups, two headings"
        );
    }

    fn row_text_of(buffer: &Buffer, y: u16) -> String {
        (0..buffer.area().width)
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    }

    /// The cursor moving down from the last row of a group crosses the
    /// heading below it and lands on the group's first message.
    #[test]
    fn the_cursor_steps_over_a_heading_onto_the_next_message() {
        let mut app = mail_fixture();
        app.list_index = 1;
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        assert_eq!(app.list_index, 2, "the third message, not the heading");
        let buffer = render_buffer(&mut app, WIDTH, HEIGHT);
        let (_, heading) = in_list(&buffer, "last week");
        assert!(
            bar_on(&buffer, heading + 1).is_some(),
            "the cursor under the heading"
        );
        assert!(
            bar_on(&buffer, heading).is_none(),
            "the heading takes no cursor"
        );
        assert_eq!(in_list(&buffer, "scanner").1, heading + 1);
        let (px, py) = at(&buffer, " 3/5 ");
        assert_eq!(buffer[(px + 1, py)].fg, theme::active().text_faint);
        assert!(
            !text_rows(&buffer).contains("/7"),
            "the position counts messages, not heading lines"
        );
    }

    /// A page down in a list of several groups, longer than the pane, keeps
    /// the cursor's row on screen: the window counts the heading lines.
    #[test]
    fn a_page_down_across_headings_shows_the_cursor_row() {
        use chrono::TimeZone;
        let _now = crate::app::test_clock::PinnedNow::set(
            Utc.with_ymd_and_hms(2026, 7, 31, 12, 0, 0).unwrap(),
        );
        let days = [
            "2026-07-31",
            "2026-07-30",
            "2026-07-28",
            "2026-07-22",
            "2026-06-02",
        ];
        let entries = (0..60)
            .map(|i| {
                super::super::golden_frames::email(
                    i as i64 + 1,
                    &format!("Sender {i:02} <s{i}@example.org>"),
                    &format!("Message number {i:02}"),
                    days[i / 12],
                    true,
                    false,
                    false,
                )
            })
            .collect();
        let mut app = mail_fixture();
        app.emails = Arc::new(entries);
        app.email_cache = vec![Some(Arc::clone(&app.emails)), None, None, None];
        app.rebuild_visible();
        app.list_index = 0;
        render_buffer(&mut app, WIDTH, HEIGHT);
        let page = KeyEvent::from(KeyCode::PageDown);
        for _ in 0..3 {
            app.handle_key(page);
            let buffer = render_buffer(&mut app, WIDTH, HEIGHT);
            let sender = format!("Sender {:02}", app.list_index);
            let (_, y) = in_list(&buffer, &sender);
            assert!(
                bar_on(&buffer, y).is_some(),
                "cursor on {}, its row shown with the bar:\n{}",
                app.list_index,
                text_rows(&buffer)
            );
            let shown = format!(" {}/60 ", app.list_index + 1);
            at(&buffer, &shown);
            let text = text_rows(&buffer);
            assert!(
                ["today", "yesterday", "this week", "last week", "older"]
                    .iter()
                    .any(|label| text.contains(&format!("{label} \u{2500}"))),
                "a page with a heading line:\n{text}"
            );
        }
        assert!(app.list_index > 30, "three pages moved {}", app.list_index);
    }

    /// A flagged letter shows the flag in the `flag` slot before its date,
    /// a read one its subject in `text_muted`.
    #[test]
    fn the_flag_sits_before_the_date_in_its_own_slot() {
        let mut app = mail_fixture();
        Arc::make_mut(&mut app.emails)[1].flagged = true;
        app.rebuild_visible();
        let buffer = render_buffer(&mut app, WIDTH, HEIGHT);
        let (sx, y) = in_list(&buffer, "Re: Sta");
        assert_eq!(buffer[(sx, y)].fg, theme::active().text_muted);
        let flag = (0..buffer.area().width)
            .find(|&x| buffer[(x, y)].symbol() == glyphs::FLAG.rich)
            .expect("the flag");
        assert!(flag > sx);
        assert_eq!(buffer[(flag, y)].fg, theme::active().flag);
    }
}

#[cfg(test)]
mod row_tests {
    use chrono::TimeZone;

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
            participants: vec!["Ada Lovelace".into(), "Bob Builder".into()],
            expanded,
            ..Default::default()
        }));
        e
    }

    fn zone() -> Tz {
        "Europe/Berlin".parse().unwrap()
    }

    /// Thursday 10 December 2026, 15:00 in Berlin.
    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 14, 0, 0).unwrap()
    }

    fn spec(email: &EmailEntry, place: Place) -> RowSpec {
        crate::theme::init(crate::theme::DEFAULT_THEME_NAME);
        row_spec(
            &App::default_for_tests(),
            email,
            place,
            false,
            now(),
            zone(),
        )
    }

    /// `row` drawn on a line of `width` cells, the content inset one padding
    /// cell each side, the narrow sender column with `narrow`.
    fn drawn(row: &RowSpec, width: u16, narrow: bool, cursor: RowCursor) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, 1));
        let cols = Columns::new(width - 2, narrow);
        draw_row(&mut buf, Rect::new(0, 0, width, 1), 1, cols, row, cursor);
        buf
    }

    /// The text of cells `from..to`, a wide glyph once for its two cells.
    fn cells(buf: &Buffer, from: u16, to: u16) -> String {
        let mut text = String::new();
        let mut x = from;
        while x < to {
            let symbol = buf[(x, 0)].symbol();
            text.push_str(symbol);
            x += display_width(symbol).max(1) as u16;
        }
        text
    }

    /// The columns of the cards grammar: the marker, an 18-cell sender (16
    /// on a narrow terminal), a gap, the subject, the 9-cell date at the end.
    #[test]
    fn the_columns_at_64_and_80_cells() {
        assert_eq!(
            Columns::new(64, false),
            Columns {
                sender_x: 2,
                sender_w: 18,
                subject_x: 21,
                date_x: 55
            }
        );
        assert_eq!(
            Columns::new(80, true),
            Columns {
                sender_x: 2,
                sender_w: 16,
                subject_x: 19,
                date_x: 71
            }
        );
        let tight = Columns::new(30, false);
        assert_eq!(tight.sender_w, 7, "the subject keeps its ten cells");
        assert_eq!(tight.date_x - tight.subject_x - 1, 10);
    }

    /// A sender of wide characters is cut on a whole cell: the CJK name and
    /// the emoji never overflow the column nor leave half a glyph.
    #[test]
    fn a_wide_sender_is_cut_on_a_whole_cell() {
        let mut e = entry(false, false);
        e.read = true;
        e.from = "\u{5c71}\u{7530}\u{592a}\u{90ce} \u{1f389} Yamada Corporation".into();
        let row = spec(&e, Place::Alone);
        let buf = drawn(&row, 66, false, RowCursor::Off);
        let sender = cells(&buf, 3, 3 + 18);
        assert_eq!(sender.trim_end(), truncate(&e.from, 18), "{sender:?}");
        assert!(display_width(sender.trim_end()) <= 18);
        assert!(sender.trim_end().ends_with('\u{2026}'));
        assert_eq!(buf[(3 + 18, 0)].symbol(), " ", "the gap stays blank");
        assert_eq!(buf[(3 + 19, 0)].symbol(), "S", "the subject in its column");
    }

    /// The sender column shows the display name of a `From` that has one,
    /// never its address (PERSO-429, the cards design).
    #[test]
    fn a_named_sender_shows_its_display_name_only() {
        let mut e = entry(false, false);
        e.from = "George Banks <george@banks.example>".into();
        let row = spec(&e, Place::Alone);
        assert_eq!(row.sender, "George Banks");
        let buf = drawn(&row, 66, false, RowCursor::Off);
        assert!(
            !cells(&buf, 0, 66).contains('<'),
            "{:?}",
            cells(&buf, 0, 66)
        );
    }

    /// A `From` that is a bare address shows the address.
    #[test]
    fn a_bare_address_sender_shows_the_address() {
        let mut e = entry(false, false);
        e.from = "bert@cherry.example".into();
        assert_eq!(spec(&e, Place::Alone).sender, "bert@cherry.example");
    }

    /// A quoted display name keeps its comma and drops its quotes, and a
    /// name already read off its header stays as it is.
    #[test]
    fn a_quoted_name_with_a_comma_shows_unquoted_and_whole() {
        let mut e = entry(false, false);
        e.from = r#""Banks, George" <george@banks.example>"#.into();
        assert_eq!(spec(&e, Place::Alone).sender, "Banks, George");
        e.from = "Banks, George".into();
        assert_eq!(spec(&e, Place::Alone).sender, "Banks, George");
    }

    /// A Sent row names its first recipient the same way, and a member row
    /// its sender.
    #[test]
    fn sent_and_member_rows_show_display_names() {
        crate::theme::init(crate::theme::DEFAULT_THEME_NAME);
        let mut app = App::default_for_tests();
        app.mailboxes = crate::app::build_mailboxes(&Default::default());
        let sent = app
            .mailboxes
            .iter()
            .position(|m| m.kind == crate::app::MailboxKind::Sent)
            .expect("a Sent mailbox");
        app.active_mailbox = sent;
        let mut e = entry(false, false);
        e.to = r#""Doe, Jane" <jane@x.example>, bob@y.example"#.into();
        let row = row_spec(&app, &e, Place::Alone, false, now(), zone());
        assert_eq!(row.sender, "Doe, Jane");

        let mut m = member(false);
        m.from = "Ivana Petrova <ivana@example.com>".into();
        assert_eq!(spec(&m, Place::LastMember).sender, "Ivana Petrova");
    }

    /// The clip sits on the message that holds the file: a collapsed
    /// conversation shows it for its members, an expanded one leaves it to
    /// them.
    #[test]
    fn an_expanded_conversation_leaves_the_clip_to_its_members() {
        let has_clip = |e: &EmailEntry| {
            state_glyphs(e, false)
                .iter()
                .any(|s| s.content == glyphs::ATTACHMENT.rich)
        };
        let mut closed = header(false);
        closed.has_attachments = true;
        assert!(has_clip(&closed), "a collapsed conversation");
        let mut open = header(true);
        open.has_attachments = true;
        assert!(!has_clip(&open), "an expanded conversation");
        let mut holder = member(false);
        holder.has_attachments = true;
        assert!(has_clip(&holder), "the member that holds the file");
        assert!(!has_clip(&member(false)), "a member without one");
    }

    /// A conversation of several names its participants with the count
    /// faint after them, kept whole while the names are cut before it.
    #[test]
    fn a_conversation_row_keeps_its_count_after_the_cut_names() {
        let row = spec(&header(false), Place::Alone);
        assert_eq!(row.count.as_deref(), Some(" 3"));
        let buf = drawn(&row, 66, false, RowCursor::Off);
        let sender = cells(&buf, 3, 3 + 18);
        assert_eq!(sender, "Ada Lovelace, B\u{2026} 3");
        assert_eq!(buf[(3 + 17, 0)].fg, theme::active().text_faint);
    }

    /// An expanded member hangs its sender on its branch, its mailbox in the
    /// subject column, in `accent` for the user's own; the conversation sits
    /// on `panel_bg` (PERSO-179).
    #[test]
    fn a_member_hangs_on_its_branch_with_its_mailbox_as_subject() {
        let own = spec(&member(true), Place::Member);
        assert_eq!(
            (own.branch.as_str(), own.sender.as_str()),
            ("  \u{251c} ", "Me")
        );
        assert_eq!(own.subject_style.fg, Some(theme::active().accent));
        assert_eq!(own.tint, Some(theme::active().panel_bg));
        let last = spec(&member(false), Place::LastMember);
        assert_eq!(
            (last.branch.as_str(), last.sender.as_str()),
            ("  \u{2514} ", "Ivana")
        );
        assert_ne!(last.subject_style.fg, Some(theme::active().accent));
        let buf = drawn(&last, 66, false, RowCursor::Off);
        assert_eq!(cells(&buf, 3, 3 + 9), "  \u{2514} Ivana");
        assert_eq!(buf[(10, 0)].bg, theme::active().panel_bg);
        assert_eq!(buf[(0, 0)].bg, theme::active().panel_bg, "padding too");
        assert_eq!(spec(&entry(false, false), Place::Alone).tint, None);
    }

    /// The focused cursor fills the whole line, its bar orange in the
    /// padding column; an unread subject keeps `text` and the dot `signal`.
    #[test]
    fn the_cursor_row_of_an_unread_letter_keeps_text_for_its_subject() {
        let row = spec(&entry(false, false), Place::Alone);
        let buf = drawn(&row, 66, false, RowCursor::Focused);
        let theme = theme::active();
        assert_eq!(buf[(0, 0)].symbol(), glyphs::CURSOR_BAR.rich);
        assert_eq!(buf[(0, 0)].fg, theme.signal);
        assert_eq!(buf[(1, 0)].symbol(), glyphs::UNREAD.rich);
        assert_eq!(buf[(1, 0)].fg, theme.signal);
        assert_eq!(buf[(22, 0)].symbol(), "S");
        assert_eq!(buf[(22, 0)].fg, theme.text);
        assert!((0..66).all(|x| buf[(x, 0)].bg == theme.surface));

        let soft = drawn(&row, 66, false, RowCursor::Soft);
        assert_ne!(soft[(0, 0)].symbol(), glyphs::CURSOR_BAR.rich);
        assert!((0..66).all(|x| soft[(x, 0)].bg == theme.soft));
    }

    /// The date stands right-aligned in the last nine cells of the content,
    /// the state glyphs before it, the flag in its own slot.
    #[test]
    fn the_state_glyphs_stand_before_the_right_aligned_date() {
        let mut e = entry(false, true);
        e.read = true;
        e.flagged = true;
        e.date_sort = "2026-12-03T10:00:00".into();
        let row = spec(&e, Place::Alone);
        let buf = drawn(&row, 66, false, RowCursor::Off);
        assert_eq!(cells(&buf, 56, 65), "    3 Dec");
        assert_eq!(buf[(61, 0)].fg, theme::active().text_faint);
        assert_eq!(
            cells(&buf, 52, 56),
            format!("{} {} ", glyphs::FLAG.rich, glyphs::ATTACHMENT.rich)
        );
        assert_eq!(buf[(52, 0)].fg, theme::active().flag);
        assert_eq!(buf[(54, 0)].fg, theme::active().text_muted);
        assert_eq!(
            buf[(22, 0)].fg,
            theme::active().text_muted,
            "a read subject"
        );
    }

    #[test]
    fn today_reads_its_local_time() {
        let date = relative_date("2026-12-10T08:12:00", now(), zone());
        assert_eq!(date.as_deref(), Some("09:12"));
    }

    #[test]
    fn the_day_before_reads_yesterday() {
        // 23:30 UTC on the 9th is already the 10th in Berlin.
        assert_eq!(
            relative_date("2026-12-09T23:30:00", now(), zone()).as_deref(),
            Some("00:30")
        );
        assert_eq!(
            relative_date("2026-12-09T10:00:00", now(), zone()).as_deref(),
            Some("Yesterday")
        );
    }

    #[test]
    fn a_day_within_the_week_reads_its_weekday() {
        assert_eq!(
            relative_date("2026-12-08T10:00:00", now(), zone()).as_deref(),
            Some("Tue")
        );
        assert_eq!(
            relative_date("2026-12-04T10:00:00", now(), zone()).as_deref(),
            Some("Fri")
        );
    }

    #[test]
    fn an_older_day_of_the_year_reads_day_and_month() {
        assert_eq!(
            relative_date("2026-12-03T10:00:00", now(), zone()).as_deref(),
            Some("3 Dec")
        );
        assert_eq!(
            relative_date("2026-12-24T10:00:00", now(), zone()).as_deref(),
            Some("24 Dec"),
            "a date after today"
        );
    }

    #[test]
    fn a_day_of_another_year_reads_its_year_and_fits_the_column() {
        let date = relative_date("2025-12-03T10:00:00", now(), zone()).unwrap();
        assert_eq!(date, "3 Dec 25");
        assert!(display_width(&date) <= usize::from(DATE_W));
        assert_eq!(relative_date("", now(), zone()), None, "no date");
    }

    /// The reader's header form: the list's day with the time of day after
    /// it, `Today` for today's, the full year for another year's.
    #[test]
    fn the_header_form_adds_the_time_of_day() {
        for (date_sort, want) in [
            ("2026-12-10T08:12:00", "Today 09:12"),
            ("2026-12-09T23:30:00", "Today 00:30"),
            ("2026-12-09T16:30:00", "Yesterday 17:30"),
            ("2026-12-08T07:05:00", "Tue 08:05"),
            ("2026-11-30T16:30:00", "30 Nov 17:30"),
            ("2026-12-24T10:00:00", "24 Dec 11:00"),
            ("2025-12-03T16:30:00", "3 Dec 2025 17:30"),
        ] {
            assert_eq!(
                relative_date_time(date_sort, now(), zone()).as_deref(),
                Some(want),
                "{date_sort}"
            );
        }
        assert_eq!(relative_date_time("", now(), zone()), None, "no date");
    }

    /// The marker shows unread alone; answered and forwarded join the state
    /// glyphs, in their order before the date.
    #[test]
    fn the_state_glyphs_follow_their_order() {
        let mut e = entry(true, true);
        e.answered = true;
        e.forwarded = true;
        e.flagged = true;
        e.note = Some(mp_protocol::note::NoteState::Open);
        e.draft_sync = Some(mp_protocol::state::DraftSyncState::Pending);
        let glyphs: Vec<String> = state_glyphs(&e, false)
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert_eq!(
            glyphs,
            [
                glyphs::INVITE.rich,
                glyphs::ANSWERED.rich,
                glyphs::FORWARDED.rich,
                glyphs::NOTE_OPEN.rich,
                glyphs::FLAG.rich,
                glyphs::ATTACHMENT.rich,
                glyphs::SYNC_PENDING.rich,
            ]
        );
        assert!(state_glyphs(&entry(false, false), false).is_empty());
        let read = {
            let mut r = entry(false, false);
            r.read = true;
            r.answered = true;
            r
        };
        assert!(spec(&read, Place::Alone).marker.is_none());
        let dot = spec(&entry(false, false), Place::Alone).marker.unwrap();
        assert_eq!(dot.content, glyphs::UNREAD.rich);
    }

    /// A mirrored draft shows the glyph of its server state among its state
    /// glyphs (#0143); one that is not mirrored, and received mail, show none.
    #[test]
    fn a_mirrored_draft_shows_its_server_state() {
        use mp_protocol::state::DraftSyncState;
        let glyphs_of = |e: &EmailEntry| -> Vec<String> {
            state_glyphs(e, false)
                .iter()
                .map(|s| s.content.to_string())
                .collect()
        };
        let mut e = entry(false, false);
        for (state, glyph) in [
            (DraftSyncState::Synced, glyphs::SYNC_DONE.rich),
            (DraftSyncState::Pending, glyphs::SYNC_PENDING.rich),
            (DraftSyncState::Conflict, glyphs::SYNC_CONFLICT.rich),
            (DraftSyncState::Failed, glyphs::SYNC_FAILED.rich),
        ] {
            e.draft_sync = Some(state);
            assert_eq!(glyphs_of(&e), [glyph], "{state:?}");
        }
        e.draft_sync = Some(DraftSyncState::Local);
        assert!(glyphs_of(&e).is_empty(), "a local draft shows no glyph");
        e.draft_sync = None;
        assert!(glyphs_of(&e).is_empty(), "received mail shows no glyph");
    }

    /// An approved draft shows the approved glyph after its server state, in
    /// `success`; a draft not approved, and received mail, show none.
    #[test]
    fn an_approved_draft_shows_the_approved_glyph_last() {
        let mut e = entry(false, false);
        e.msg = None;
        e.draft_id = Some("d1".into());
        e.status = "approved".into();
        e.draft_sync = Some(mp_protocol::state::DraftSyncState::Synced);
        let glyphs = state_glyphs(&e, false);
        let symbols: Vec<&str> = glyphs.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(symbols, [glyphs::SYNC_DONE.rich, glyphs::APPROVED.rich]);
        assert_eq!(glyphs[1].style.fg, Some(theme::active().success));
        let symbols: Vec<String> = state_glyphs(&e, true)
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert_eq!(
            symbols,
            [
                glyphs::SENDING.rich,
                glyphs::SYNC_DONE.rich,
                glyphs::APPROVED.rich
            ],
            "sending stands before the server state, as the desktop badge does"
        );
        e.status = "draft".into();
        assert_eq!(state_glyphs(&e, false).len(), 1, "a draft not approved");
        let mut received = entry(false, false);
        received.status = "approved".into();
        assert!(state_glyphs(&received, false).is_empty(), "received mail");
    }

    /// A parse-skipped draft (#0080) shows the warning glyph alone and its
    /// text in `error`.
    #[test]
    fn a_parse_skipped_draft_renders_as_an_error_row() {
        let mut e = entry(true, true);
        e.msg = None;
        e.skip = Some(mp_protocol::draft::DraftSkip {
            path: "/d/broken.md".to_string(),
            error: "boom".into(),
        });
        let glyphs = state_glyphs(&e, false);
        assert_eq!(glyphs.len(), 1);
        assert_eq!(glyphs[0].content, glyphs::PARSE_SKIP.rich);
        let row = spec(&e, Place::Alone);
        assert_eq!(row.subject_style.fg, Some(theme::active().error));
        assert_eq!(row.sender_style.fg, Some(theme::active().error));
    }

    /// PERSO-179: an expanded conversation is one block, its members hung on
    /// tees and the last one on a corner; the row after it, and a collapsed
    /// conversation, stand alone.
    #[test]
    fn an_expanded_conversation_is_one_block_that_ends_on_its_last_member() {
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
        assert_eq!(Place::Member.branch(), "  \u{251c} ");
        assert_eq!(Place::LastMember.branch(), "  \u{2514} ");
    }

    /// PERSO-179: a member names "Me" for the user's own, "Draft" for a
    /// draft, its sender otherwise.
    #[test]
    fn a_member_names_its_sender_and_the_users_own_reads_me() {
        assert_eq!(member_sender(&member(true)), OWN_SENDER);
        let mut draft = member(true);
        draft.msg = None;
        draft.draft_id = Some("d1".into());
        assert_eq!(member_sender(&draft), DRAFT_SENDER);
        assert_eq!(member_sender(&member(false)), "Ivana");
        assert!(!entry(false, false).member_own(), "a flat row is no member");
    }

    /// The [`RowSpec`] of `email` while a selection is on, `email` in it or
    /// not.
    fn spec_in_selection(email: &EmailEntry, selected: bool) -> RowSpec {
        crate::theme::init(crate::theme::DEFAULT_THEME_NAME);
        let mut app = App::default_for_tests();
        if selected {
            app.selection
                .insert(crate::app::EntryKey::Msg(email.msg.expect("a message")));
        }
        row_spec(&app, email, Place::Alone, true, now(), zone())
    }

    /// The `x` of the cell that holds `symbol` on the line, if any.
    fn cell_of(buf: &Buffer, symbol: &str) -> Option<u16> {
        (0..buf.area().width).find(|&x| buf[(x, 0)].symbol() == symbol)
    }

    /// The sender's first cell and the subject's on a 66-cell line: the
    /// content starts one padding cell in, the sender two cells after it,
    /// the subject at the 21st content cell.
    const SENDER_X: u16 = 3;
    const SUBJECT_X: u16 = 22;

    /// An invitation without an attachment shows the invite glyph alone
    /// before its date, no paperclip.
    #[test]
    fn an_invitation_without_an_attachment_shows_no_paperclip() {
        let e = entry(true, false);
        let glyphs: Vec<String> = state_glyphs(&e, false)
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        assert_eq!(glyphs, [glyphs::INVITE.rich]);
        let buf = drawn(&spec(&e, Place::Alone), 66, false, RowCursor::Off);
        assert_eq!(cells(&buf, 54, 56), format!("{} ", glyphs::INVITE.rich));
        assert_eq!(cell_of(&buf, glyphs::ATTACHMENT.rich), None);
    }

    /// Only the cursor fills its row: a toggle-selected row the cursor has
    /// left keeps no ground, read or unread, so no two rows look focused.
    #[test]
    fn only_the_cursor_row_gets_a_background() {
        let theme = theme::active();
        for read in [false, true] {
            let mut e = entry(false, false);
            e.read = read;
            let row = spec_in_selection(&e, true);
            let off = drawn(&row, 66, false, RowCursor::Off);
            assert!(
                (0..66).all(|x| off[(x, 0)].bg == Color::Reset),
                "read {read}: {:?}",
                (0..66).map(|x| off[(x, 0)].bg).collect::<Vec<_>>()
            );
            let on = drawn(&row, 66, false, RowCursor::Focused);
            assert!(
                (0..66).all(|x| on[(x, 0)].bg == theme.surface),
                "read {read}"
            );
        }
    }

    /// A selected row takes the `selection` foreground on its sender and its
    /// subject; a selected unread sender stays bold, a selected read one
    /// does not turn bold.
    #[test]
    fn selected_rows_keep_the_selection_foreground_and_unread_bold() {
        let theme = theme::active();
        for read in [false, true] {
            let mut e = entry(false, false);
            e.read = read;
            e.from = "Ada".into();
            let buf = drawn(&spec_in_selection(&e, true), 66, false, RowCursor::Off);
            assert_eq!(buf[(SENDER_X, 0)].symbol(), "A");
            assert_eq!(buf[(SENDER_X, 0)].fg, theme.selection, "read {read}");
            assert_eq!(buf[(SUBJECT_X, 0)].symbol(), "S");
            assert_eq!(buf[(SUBJECT_X, 0)].fg, theme.selection, "read {read}");
            assert_eq!(
                buf[(SENDER_X, 0)].modifier.contains(Modifier::BOLD),
                !read,
                "read {read}"
            );
            assert!(!buf[(SUBJECT_X, 0)].modifier.contains(Modifier::BOLD));
        }
        let unselected = drawn(
            &spec_in_selection(&entry(false, false), false),
            66,
            false,
            RowCursor::Off,
        );
        assert_ne!(unselected[(SENDER_X, 0)].fg, theme.selection);
        assert_ne!(unselected[(SUBJECT_X, 0)].fg, theme.selection);
    }

    /// Off the selection, a read row keeps its sender in `text` and not
    /// bold, its subject in `text_muted` and its date faint; an unread row
    /// its sender in bold `text`.
    #[test]
    fn unselected_rows_keep_their_read_state_styling() {
        let theme = theme::active();
        let mut e = entry(false, false);
        e.from = "Ada".into();
        e.date_sort = "2026-12-03T10:00:00".into();
        let unread = drawn(&spec(&e, Place::Alone), 66, false, RowCursor::Off);
        assert_eq!(unread[(SENDER_X, 0)].symbol(), "A");
        assert_eq!(unread[(SENDER_X, 0)].fg, theme.text);
        assert!(unread[(SENDER_X, 0)].modifier.contains(Modifier::BOLD));

        e.read = true;
        let read = drawn(&spec(&e, Place::Alone), 66, false, RowCursor::Off);
        assert_eq!(read[(SENDER_X, 0)].symbol(), "A");
        assert_eq!(read[(SENDER_X, 0)].fg, theme.text);
        assert!(!read[(SENDER_X, 0)].modifier.contains(Modifier::BOLD));
        assert_eq!(read[(SUBJECT_X, 0)].symbol(), "S");
        assert_eq!(read[(SUBJECT_X, 0)].fg, theme.text_muted);
        assert!(!read[(SUBJECT_X, 0)].modifier.contains(Modifier::BOLD));
        assert_eq!(cells(&read, 56, 65), "    3 Dec");
        assert!(
            (60..65).all(|x| read[(x, 0)].fg == theme.text_faint),
            "the read date"
        );
    }

    /// The answered and forwarded marks and the note glyph stand in the
    /// list in `text_muted`, the note's own colour kept for the reader.
    #[test]
    fn the_answered_forwarded_and_note_glyphs_are_muted_in_the_list() {
        use mp_protocol::note::NoteState;
        let theme = theme::active();
        for note in [NoteState::Open, NoteState::HandedOff, NoteState::Done] {
            let mut e = entry(false, false);
            e.read = true;
            e.answered = true;
            e.forwarded = true;
            e.note = Some(note);
            let buf = drawn(&spec(&e, Place::Alone), 66, false, RowCursor::Off);
            for glyph in [
                glyphs::ANSWERED.rich,
                glyphs::FORWARDED.rich,
                note_glyph(note).0,
            ] {
                let x = cell_of(&buf, glyph).unwrap_or_else(|| panic!("{glyph} on the row"));
                assert_eq!(buf[(x, 0)].fg, theme.text_muted, "{glyph} with {note:?}");
            }
        }
    }

    /// The note glyph names its state, each in its own colour where the
    /// reader shows it (PERSO-315).
    #[test]
    fn the_note_glyph_names_its_state() {
        use mp_protocol::note::NoteState;
        let theme = theme::active();
        assert_eq!(
            note_glyph(NoteState::Open),
            (glyphs::NOTE_OPEN.rich, theme.accent)
        );
        assert_eq!(
            note_glyph(NoteState::HandedOff),
            (glyphs::NOTE_HANDED_OFF.rich, theme.accent_alt)
        );
        assert_eq!(
            note_glyph(NoteState::Done),
            (glyphs::NOTE_DONE.rich, theme.success)
        );
    }
}
