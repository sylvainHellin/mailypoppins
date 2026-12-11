//! Golden-frame capture of the current TUI (#0049, unit 0a).
//!
//! These snapshots are the look-and-feel parity oracle for the data-access
//! layer rewrite: after the nuke there is no byte-identical `.md` write left
//! to diff against, so the rendered frame becomes the contract. They are
//! deliberately few. A frame is snapshotted only where it carries meaning:
//! the mail view (sidebar + list + headers + preview + hint bar), the same
//! view under a multi-row selection, the calendar agenda, and the help
//! overlay. There is no size sweep and no per-widget cosmetic capture.
//!
//! Two properties make the capture trustworthy:
//!
//! - The fixture is frozen. Fixed dates (never `now()`), no account, no
//!   directory walk, no network, and an empty activity log (its entries carry
//!   a `Local` timestamp that would print the wall clock into the frame).
//! - The theme is pinned. `App::new` reads `theme` from the user's global
//!   config, so an unpinned frame would encode the developer's machine.
//!   [`pin_theme`] fixes it to the default palette and asserts it took.
//!
//! ratatui's buffer `Display` prints symbols only, so a colour or modifier
//! regression would slip through a plain text dump. The snapshot therefore
//! carries a second section: per-row runs of the styles that carry meaning
//! (unread bold, cursor row fill, selection foreground, cancelled strike).
//! A full style dump was rejected on purpose; it would fail on every palette
//! tweak and teach the reader to approve diffs blindly.
//!
//! Each frame's `App` is built by a `…_app` function of its own, and the
//! capture helpers, the size and the four base fixtures are `pub`, so the
//! daemon-backed half of the suite can render the same frames from a
//! `state.bootstrap` snapshot (P5-U1) without a second copy of any fixture.
//! That half lives in the root crate's own tests since #0126 (P5-U10e),
//! because it builds its `App` from a daemon this crate may not link.

use std::collections::HashSet;
use std::sync::Arc;

// Both are the frames' own, and a frame is a test function: a build that turns
// `test-support` on for the fixtures alone (the root crate's `src/tui_tests/`)
// compiles this module without them.
#[cfg(test)]
use insta::assert_snapshot;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::Terminal;

use crate::app::{
    AccountPicker, AccountState, App, BlockChooser, BlockedSendersOverlay, CalendarEvent,
    CalendarEventTime, CalendarInfo, CalendarLayout, CommandPalette, ComposeField, ComposeMode,
    ComposeWizard, EmailEntry, EntryKey, MailboxInfo, MailboxKind, MessageRef, Overlay,
    SearchField, SearchOverlayFocus, SignaturesMode, SignaturesOverlay, View,
};
use crate::glyphs;
use crate::theme::{self, Theme};
use mp_core::types::EventFrontmatter;

/// Frame size every golden frame is captured at (#0049 fixes 120x40).
pub const WIDTH: u16 = 120;
pub const HEIGHT: u16 = 40;

// ---------------------------------------------------------------------------
// Capture helpers
// ---------------------------------------------------------------------------

/// Pin the process-wide theme to the default palette.
///
/// `theme::init` takes effect once, so whichever test wins the race sets it
/// for the whole binary, and a test that switches the theme holds a pin; every
/// path in the test binary resolves to the default palette, and the assertion below turns a future divergence into a failure
/// here instead of an unexplained snapshot diff.
pub fn pin_theme() {
    let _ = theme::init(theme::DEFAULT_THEME_NAME);
    // A test that pinned a theme on its own thread (a reduced depth) draws
    // with it; the process-wide one must still be the default.
    if theme::test_theme::pinned().is_some() {
        return;
    }
    assert_eq!(
        *theme::active(),
        Theme::mailypoppins(),
        "golden frames require the default theme; the process theme was pinned elsewhere"
    );
}

/// Render `app` through [`super::view`] on a `TestBackend` and return the
/// snapshot body: the text rows, then the meaning-carrying style runs.
pub fn frame_snapshot(app: &mut App, width: u16, height: u16) -> String {
    buffer_snapshot(&render_buffer(app, width, height))
}

/// The snapshot body of an already rendered `buffer`, as [`frame_snapshot`]
/// prints it.
fn buffer_snapshot(buffer: &Buffer) -> String {
    let (width, height) = (buffer.area().width, buffer.area().height);
    format!(
        "== text {width}x{height} (trailing spaces trimmed) ==\n{}\n\
         == style runs (col ranges are half-open; rows with no meaning-carrying style are omitted) ==\n{}",
        text_rows(buffer),
        style_runs(buffer)
    )
}

/// Render `app` through [`super::view`] on a `TestBackend` and return the
/// buffer, for a test that reads a colour the style runs do not record. The
/// step before the frame runs first and its preview read is waited for, so
/// the frame is the one the loop paints once the body has landed.
pub fn render_buffer(app: &mut App, width: u16, height: u16) -> Buffer {
    super::prepare(app);
    app.settle_preview();
    draw_only(app, width, height)
}

/// The instant a frame is drawn at when its test pinned none: a day after
/// the fixtures' latest mail, so their dates read the same in any zone.
pub const FRAME_NOW: &str = "2026-07-31T12:00:00Z";

/// Draw one frame of `app` without the step before it, for a test that pins
/// what the draw alone does.
pub fn draw_only(app: &mut App, width: u16, height: u16) -> Buffer {
    pin_theme();
    // The layout branches on the app's own idea of the terminal size (the
    // real one gets it from the resize handler), so it must match the backend.
    app.terminal_width = width;
    app.terminal_height = height;
    // The list's dates read against now (PERSO-429): a frame holds one
    // instant unless its test pinned its own.
    let _now = crate::app::test_clock::pinned()
        .is_none()
        .then(|| crate::app::test_clock::PinnedNow::set(FRAME_NOW.parse().unwrap()));

    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|frame| super::view(app, frame)).unwrap();
    terminal.backend().buffer().clone()
}

/// Row `y` of `buffer` as text, each pill cap drawn as `[` or `]`, so a
/// pill reads `[ MAIL ]` in an assertion.
pub fn row_text(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area().width)
        .map(|x| match buffer[(x, y)].symbol() {
            s if s == glyphs::PILL_LEFT.rich => "[",
            s if s == glyphs::PILL_RIGHT.rich => "]",
            s => s,
        })
        .collect()
}

/// The rendered glyphs, one line per row, prefixed with the row number so a
/// style-run line can be matched back to its text.
pub fn text_rows(buffer: &Buffer) -> String {
    let area = *buffer.area();
    (0..area.height)
        .map(|y| {
            let row: String = (0..area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string();
            format!("{y:02} |{row}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The style tags of one cell, or an empty string when it carries none.
///
/// Only four properties are recorded, because only these four say something
/// the user could act on:
///
/// - `bold`: unread mail in the list, and emphasised chrome.
/// - `strike`: a cancelled calendar event.
/// - `bg:surface`: the mail-list cursor row fill (also the hint/status bars,
///   which share the raised surface).
/// - `bg:selection` / `fg:selection`: the calendar cursor row, and the
///   toggle-selected mail rows plus the highlighted sidebar entry.
pub fn cell_tags(style: ratatui::style::Style) -> String {
    let theme = theme::active();
    let mut tags: Vec<&str> = Vec::new();
    if style.bg == Some(theme.surface) {
        tags.push("bg:surface");
    }
    if style.bg == Some(theme.selection) {
        tags.push("bg:selection");
    }
    if style.fg == Some(theme.selection) {
        tags.push("fg:selection");
    }
    if style.fg == Some(theme.error) {
        tags.push("fg:error");
    }
    if style.add_modifier.contains(Modifier::BOLD) {
        tags.push("bold");
    }
    if style.add_modifier.contains(Modifier::CROSSED_OUT) {
        tags.push("strike");
    }
    tags.join("+")
}

/// Per-row runs of equal style tags, skipping untagged stretches.
pub fn style_runs(buffer: &Buffer) -> String {
    tag_runs(buffer, |x, y| {
        let cell = &buffer[(x, y)];
        // `Cell` exposes fg/bg/modifiers separately; rebuild the style so
        // the tagging works off one value.
        let style = ratatui::style::Style::default()
            .fg(cell.fg)
            .bg(cell.bg)
            .add_modifier(cell.modifier);
        cell_tags(style)
    })
}

/// Per-row runs of equal tags as `tag(x, y)` names each cell, skipping the
/// cells it names with an empty string and the rows with no run left.
fn tag_runs(buffer: &Buffer, tag: impl Fn(u16, u16) -> String) -> String {
    let area = *buffer.area();
    let mut out: Vec<String> = Vec::new();

    for y in 0..area.height {
        let mut runs: Vec<String> = Vec::new();
        let mut current: Option<(String, u16)> = None;

        for x in 0..area.width {
            let tags = tag(x, y);
            match &current {
                Some((open, _)) if *open == tags => {}
                Some((open, start)) => {
                    if !open.is_empty() {
                        runs.push(format!("{open}@{start}..{x}"));
                    }
                    current = Some((tags, x));
                }
                None => current = Some((tags, x)),
            }
        }
        if let Some((open, start)) = current {
            if !open.is_empty() {
                runs.push(format!("{open}@{start}..{}", area.width));
            }
        }

        if !runs.is_empty() {
            out.push(format!("{y:02} |{}", runs.join(" ")));
        }
    }

    out.join("\n")
}

/// [`frame_snapshot`] plus a third section, the [`chrome_runs`]: the frames
/// the cards redesign (PERSO-429) is judged at, where the colour of a frame
/// and of its title is what changes.
pub fn cards_frame_snapshot(app: &mut App, width: u16, height: u16) -> String {
    let buffer = render_buffer(app, width, height);
    format!(
        "{}\n\
         == chrome runs (fg and bg of border and title cells, by theme slot; col ranges are half-open) ==\n{}",
        buffer_snapshot(&buffer),
        chrome_runs(&buffer)
    )
}

/// Whether `symbol` is a box-drawing glyph (U+2500 to U+257F).
fn is_box(symbol: &str) -> bool {
    let mut chars = symbol.chars();
    matches!((chars.next(), chars.next()), (Some(c), None) if ('\u{2500}'..='\u{257f}').contains(&c))
}

/// Whether a box glyph has an arm reaching to its right, so a title can
/// follow it on the same edge (`╭`, `╰`, `─`, `├`, ...).
fn reaches_right(symbol: &str) -> bool {
    matches!(
        symbol,
        "─" | "━"
            | "═"
            | "╌"
            | "┄"
            | "╭"
            | "╰"
            | "┌"
            | "└"
            | "┏"
            | "┗"
            | "╔"
            | "╚"
            | "├"
            | "┬"
            | "┴"
            | "┼"
            | "╠"
            | "╦"
            | "╩"
            | "╬"
    )
}

/// Whether a box glyph has an arm reaching to its left, so a title can end
/// at it on the same edge (`─`, `╮`, `╯`, `┤`, ...).
fn reaches_left(symbol: &str) -> bool {
    matches!(
        symbol,
        "─" | "━"
            | "═"
            | "╌"
            | "┄"
            | "╮"
            | "╯"
            | "┐"
            | "┘"
            | "┓"
            | "┛"
            | "╗"
            | "╝"
            | "┤"
            | "┬"
            | "┴"
            | "┼"
            | "╣"
            | "╦"
            | "╩"
            | "╬"
    )
}

/// The theme slot a colour is, by name, or its own spelling when no slot is.
///
/// Slots are tried in a fixed order and the first that matches names the
/// colour, the chrome slots first: in the default palette `border` is also
/// `text_faint`, `border_focused` also `unread` and `info`, and `selection`
/// also `unread_count` and `code`, and a frame cell is read as the chrome
/// colour it is drawn with.
fn slot_name(color: Color) -> String {
    let t = theme::active();
    let slots = [
        ("border", t.border),
        ("border_focused", t.border_focused),
        ("panel_bg", t.panel_bg),
        ("bg", t.bg),
        ("surface", t.surface),
        ("text", t.text),
        ("text_muted", t.text_muted),
        ("text_faint", t.text_faint),
        ("selection", t.selection),
        ("unread", t.unread),
        ("unread_count", t.unread_count),
        ("accent", t.accent),
        ("accent_alt", t.accent_alt),
        ("heading", t.heading),
        ("emphasis", t.emphasis),
        ("code", t.code),
        ("success", t.success),
        ("warning", t.warning),
        ("error", t.error),
        ("info", t.info),
    ];
    if let Some((name, _)) = slots.iter().find(|(_, slot)| *slot == color) {
        return (*name).to_string();
    }
    match color {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        Color::Indexed(i) => format!("idx{i}"),
        other => format!("{other:?}").to_lowercase(),
    }
}

/// Per-row runs of the fg and bg of the border and title cells, each colour
/// named by its theme slot ([`slot_name`]); a reset colour prints nothing,
/// and a chrome cell with both reset prints `default`.
///
/// A border cell is a box-drawing glyph. A title cell is any cell between
/// a box glyph reaching right and the next box glyph reaching left on the
/// same row, which is where a frame's top or bottom edge carries its title;
/// the text between two vertical bars is content and is not recorded.
/// Box glyphs inside content (a calendar gridline, a quote bar, a
/// conversation branch) are recorded too, which is what they look like.
pub fn chrome_runs(buffer: &Buffer) -> String {
    let width = buffer.area().width;
    tag_runs(buffer, |x, y| {
        let symbol = |x: u16| buffer[(x, y)].symbol();
        let chrome = is_box(symbol(x))
            || ((0..x).rev().find(|&l| is_box(symbol(l))))
                .is_some_and(|l| reaches_right(symbol(l)))
                && ((x + 1..width).find(|&r| is_box(symbol(r))))
                    .is_some_and(|r| reaches_left(symbol(r)));
        if !chrome {
            return String::new();
        }
        let cell = &buffer[(x, y)];
        let mut tags = Vec::new();
        if cell.fg != Color::Reset {
            tags.push(format!("fg:{}", slot_name(cell.fg)));
        }
        if cell.bg != Color::Reset {
            tags.push(format!("bg:{}", slot_name(cell.bg)));
        }
        if tags.is_empty() {
            "default".to_string()
        } else {
            tags.join("+")
        }
    })
}

// ---------------------------------------------------------------------------
// Frozen fixture
// ---------------------------------------------------------------------------

pub fn mailbox(label: &str, icon: &'static str, kind: MailboxKind) -> MailboxInfo {
    MailboxInfo {
        label: label.to_string(),
        icon,
        id: label.to_lowercase(),
        kind,
        server_name: None,
    }
}

/// One frozen inbox entry. Every field is literal: no clock, no filesystem,
/// no store -- `row` is the `messages.id` the entry would have carried.
///
/// No body: since #0038 the entry does not carry one and the preview loads it
/// from the blob store when the cursor lands on the message. A fixture with no
/// store primes that memo by hand instead, so only the bodies of the rows the
/// frames actually park the cursor on exist ([`BODY_ROW_1`], [`BODY_ROW_2`]).
#[allow(clippy::too_many_arguments)]
pub fn email(
    row: i64,
    from: &str,
    subject: &str,
    date: &str,
    read: bool,
    has_attachments: bool,
    is_invite: bool,
) -> EmailEntry {
    EmailEntry {
        draft_sync: None,
        msg: Some(MessageRef::new(row)),
        draft_id: None,
        skip: None,
        selector: None,
        from: from.to_string(),
        to: "sylvain@example.org".to_string(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: subject.to_string(),
        status: "inbox".to_string(),
        date_display: date.to_string(),
        date_sort: format!("{date}T09:00:00"),
        has_attachments,
        read,
        answered: false,
        forwarded: false,
        flagged: false,
        is_invite,
        note: None,
        conv: None,
    }
}

/// The body of the invite the default frames preview (row 1).
const BODY_ROW_1: &str =
    "Hallo Sylvain,\n\nanbei der Plan f\u{fc}r die \u{dc}bergabe.\n\n> Bitte bis Freitag best\u{e4}tigen.\n\nGr\u{fc}\u{df}e\n";

/// The body of the row the selection frame parks the cursor on (row 2).
const BODY_ROW_2: &str = "Danke, sieht gut aus.\n\nEin Punkt bleibt offen: der `export`-Schritt.\n";

pub fn invite_frontmatter() -> EventFrontmatter {
    EventFrontmatter {
        uid: Some("fixture-uid-1".into()),
        method: Some("REQUEST".into()),
        sequence: 0,
        summary: Some("Bauprojekt Ubergabe".into()),
        start: Some("2026-08-03T09:00:00+02:00".into()),
        end: Some("2026-08-03T10:30:00+02:00".into()),
        location: Some("Raum 2.14, Arcisstrasse".into()),
        organizer: Some("planung@example.org".into()),
        rsvp: "needs-action".into(),
        recurrence: String::new(),
        attendees: Vec::new(),
        ..Default::default()
    }
}

/// The frozen mail-view app: four mailboxes, five inbox entries covering a
/// read/unread mix, a unicode subject, an invite and an attachment, no
/// selection. The cursor sits on the invite so the right column shows the
/// event card and the unicode subject unclipped, while the unread entry below
/// still contributes its own bold run to the legend.
pub fn mail_fixture() -> App {
    let mut app = App::default_for_tests();
    // The list reads its dates in this zone (PERSO-429): fixed, so a frame
    // reads the same on any machine.
    app.calendar_view.zone = "Europe/Berlin".parse().unwrap();
    // The account the daemon-backed frames configure (`fixture` in
    // `src/tui_tests/golden_frames_daemon.rs`), so the top line names the
    // same account in both.
    app.account_config.name = "fixture".to_string();

    app.mailboxes = vec![
        mailbox("Inbox", glyphs::MAILBOX_INBOX.get(), MailboxKind::Inbox),
        mailbox("Drafts", glyphs::DRAFTS.get(), MailboxKind::Drafts),
        mailbox("Sent", glyphs::MAILBOX_SENT.get(), MailboxKind::Sent),
        mailbox(
            "Archive",
            glyphs::MAILBOX_ARCHIVE.get(),
            MailboxKind::Archive,
        ),
    ];
    app.mailbox_counts = vec![5, 2, 41, 128];
    // The two unread letters of the Inbox below, as `mailbox.list` counts them.
    app.mailbox_unread = vec![2, 0, 0, 0];
    app.active_mailbox = 0;
    app.sidebar_index = 0;

    let emails = vec![
        email(
            1,
            "Planung Muller <planung@example.org>",
            "Einladung: Baustellen\u{fc}bergabe \u{2014} \u{4f1a}\u{8b70} \u{2713}",
            "2026-07-28",
            false,
            true,
            true,
        ),
        email(
            2,
            "Anna Weber <anna.weber@example.com>",
            "Re: Statusbericht KW31",
            "2026-07-27",
            true,
            false,
            false,
        ),
        email(
            3,
            "scanner@example.net",
            "Scan 2026-07-26 (3 Seiten)",
            "2026-07-26",
            false,
            true,
            false,
        ),
        email(
            4,
            "TUM Newsletter <news@example.edu>",
            "Wochenr\u{fc}ckblick: sehr langer Betreff der garantiert abgeschnitten wird",
            "2026-07-24",
            true,
            false,
            false,
        ),
        email(
            5,
            "buchhaltung@example.org",
            "Rechnung 2026-0714",
            "2026-07-21",
            true,
            true,
            false,
        ),
    ];

    app.emails = Arc::new(emails);
    app.email_cache = vec![Some(Arc::clone(&app.emails)), None, None, None];
    app.rebuild_visible();
    app.list_index = 0;
    app.prime_preview_body(BODY_ROW_1);
    // The entry carries only the invite flag; the parsed event behind the
    // card is memoised for the selected row (#0038 item 6), and a fixture
    // with no store primes that memo the way it primes the body.
    app.prime_preview_invite(invite_frontmatter());
    // The attachment chips name the parts `message.attachments` lists; the
    // fixture primes that memo too.
    app.prime_preview_attachments(vec![mp_protocol::attachment::MessageAttachment {
        part: 1,
        name: "Einladung.ics".to_string(),
        size: 2_150,
        inline: false,
    }]);
    app
}

/// One event of the calendar fixture: a server event of `account` in
/// `calendar`, nobody's invitation until a field below says otherwise.
pub fn calendar_event(
    account: &str,
    calendar: &str,
    id: &str,
    summary: &str,
    time: CalendarEventTime,
) -> CalendarEvent {
    CalendarEvent {
        account: account.into(),
        calendar: calendar.into(),
        id: id.into(),
        uid: format!("{id}@example.org"),
        recurrence_id: None,
        series_master_id: None,
        kind: "single".into(),
        summary: summary.into(),
        time,
        location: None,
        body: None,
        organizer: None,
        attendees: Vec::new(),
        own_response: "none".into(),
        recurrence: None,
        reminder: None,
        online_meeting_url: None,
        is_online_meeting: false,
        online_meeting_provider: None,
        sensitivity: "normal".into(),
        show_as: "busy".into(),
        cancelled: false,
        cancelled_instances: Vec::new(),
        is_organizer: false,
        last_modified: None,
        web_link: None,
        allow_new_time_proposals: true,
        response_requested: true,
        transaction_id: None,
        source: None,
    }
}

/// A timed event's time, its instants in UTC as the daemon sends them.
pub fn timed(start: &str, end: &str) -> CalendarEventTime {
    CalendarEventTime::Timed {
        start: start.into(),
        end: end.into(),
        zone: "Europe/Berlin".into(),
    }
}

/// The frozen calendar: the week of Mon 2026-08-03 with today on the
/// Tuesday, in Europe/Berlin. A timed meeting with attendees, one of whom
/// proposed another time, two occurrences of a recurring Teams jour fixe (the
/// second moved apart from its series), an invitation mail's event
/// overlapping the first of them, a two-day all-day holiday and a cancelled
/// meeting, over the calendars of two accounts, one of them hidden. The
/// agenda layout, cursor on the first row.
pub fn calendar_fixture() -> App {
    use mp_protocol::calendar::{
        CalendarAttendee, CalendarEventSource, CalendarPerson, CalendarTimeSlot, IMIP_CALENDAR_ID,
    };
    let mut app = mail_fixture();
    app.view = View::Calendar;
    let day = |raw: &str| chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").unwrap();
    let person = |email: &str| CalendarPerson {
        name: None,
        email: email.into(),
    };
    let attendee = |name: &str, email: &str, status: &str| CalendarAttendee {
        name: Some(name.into()),
        email: email.into(),
        role: "required".into(),
        status: status.into(),
        proposed_time: None,
    };

    let mut handover = calendar_event(
        "evoqs",
        "cal-main",
        "ev-handover",
        "Baustellen\u{fc}bergabe",
        timed("2026-08-03T07:00:00Z", "2026-08-03T08:00:00Z"),
    );
    handover.location = Some("Raum 2.14".into());
    handover.organizer = Some(person("planung@example.org"));
    let mut ada = attendee("Ada", "ada@example.org", "tentative");
    ada.proposed_time = Some(CalendarTimeSlot {
        start: "2026-08-03T09:00:00Z".into(),
        end: "2026-08-03T10:00:00Z".into(),
    });
    handover.attendees = vec![attendee("Sylvain", "sylvain@example.org", "accepted"), ada];
    handover.own_response = "accepted".into();
    handover.body = Some("Bitte Helm mitbringen.".into());
    handover.web_link = Some("https://outlook.office.com/calendar/item/ev-handover".into());

    let jour = |id: &str, start: &str, end: &str, recurrence_id: &str| {
        let mut occurrence =
            calendar_event("evoqs", "cal-main", id, "Jour fixe", timed(start, end));
        occurrence.recurrence_id = Some(recurrence_id.into());
        occurrence.series_master_id = Some("ev-jour".into());
        occurrence.kind = "occurrence".into();
        occurrence.recurrence = Some("Weekly on Tuesday, Thursday".into());
        occurrence.organizer = Some(person("chef@example.org"));
        occurrence.own_response = "needs-action".into();
        occurrence.online_meeting_url = Some("https://teams.example.org/l/jour-fixe".into());
        occurrence.is_online_meeting = true;
        occurrence.online_meeting_provider = Some("teams-for-business".into());
        occurrence
    };
    let jour_tuesday = jour(
        "ev-jour-1",
        "2026-08-04T08:00:00Z",
        "2026-08-04T09:00:00Z",
        "2026-08-04T08:00:00Z",
    );
    let mut jour_thursday = jour(
        "ev-jour-2",
        "2026-08-06T08:00:00Z",
        "2026-08-06T09:00:00Z",
        "2026-08-06T08:00:00Z",
    );
    jour_thursday.kind = "exception".into();

    let mut colloquium = calendar_event(
        "perso",
        IMIP_CALENDAR_ID,
        "imip:3",
        "PhD Kolloquium",
        timed("2026-08-04T08:30:00Z", "2026-08-04T10:00:00Z"),
    );
    colloquium.location = Some("Hörsaal 1".into());
    colloquium.organizer = Some(person("chair@tum.de"));
    colloquium.own_response = "needs-action".into();
    colloquium.recurrence = None;
    colloquium.source = Some(CalendarEventSource {
        kind: "imip".into(),
        row_id: 3,
        selector: "mp://perso/inbox/kolloquium%40tum.de".into(),
        subject: "Invitation: PhD Kolloquium".into(),
    });

    let holiday = calendar_event(
        "evoqs",
        "cal-holidays",
        "ev-holiday",
        "Sommerfest",
        CalendarEventTime::AllDay {
            start: "2026-08-05".into(),
            end: "2026-08-07".into(),
        },
    );

    let mut cancelled = calendar_event(
        "evoqs",
        "cal-main",
        "ev-cancelled",
        "Abgesagter Termin",
        timed("2026-08-07T12:00:00Z", "2026-08-07T13:00:00Z"),
    );
    cancelled.cancelled = true;
    cancelled.own_response = "accepted".into();

    // The holidays in the mockup's lilac, the others without a colour of
    // their own, so the accent (figure cards-03).
    let calendar =
        |account: &str, id: &str, name: &str, is_default: bool, visible: bool| CalendarInfo {
            account: account.into(),
            id: id.into(),
            name: name.into(),
            color: (id == "cal-holidays").then(|| "#D7A2E8".to_string()),
            is_default,
            can_edit: id != IMIP_CALENDAR_ID,
            visible,
            backend: if id == IMIP_CALENDAR_ID {
                "none"
            } else {
                "graph"
            }
            .into(),
            features: Vec::new(),
        };

    let cv = &mut app.calendar_view;
    cv.loaded = true;
    cv.zone = "Europe/Berlin".parse().unwrap();
    cv.today = day("2026-08-04");
    cv.anchor = day("2026-08-03");
    cv.layout = CalendarLayout::Agenda;
    cv.error = None;
    // `calendar.view`'s order: by start, an all-day event first on its day.
    cv.events = vec![
        handover,
        jour_tuesday,
        colloquium,
        holiday,
        jour_thursday,
        cancelled,
    ];
    cv.calendars = vec![
        calendar("evoqs", "cal-main", "Calendar", true, true),
        calendar("evoqs", "cal-holidays", "Holidays", false, true),
        calendar("evoqs", "cal-birthdays", "Birthdays", false, false),
        calendar("perso", IMIP_CALENDAR_ID, "Invitations", false, true),
    ];
    cv.list_index = 0;
    app.recompute_calendar_entries(None);
    app
}

/// The frozen Contacts view: a small ranked index with the cursor on the top
/// contact, so the frame carries the list column, the shared cursor-row fill
/// and the detail pane at once (#TKT-0048).
pub fn contacts_fixture() -> App {
    use mp_core::contacts::{Contact, ContactIndex, ContactSource};

    let mut app = mail_fixture();
    app.view = View::Contacts;

    let contact = |address: &str, name: &str, sent_to: u32, sent_cc: u32, received: u32| Contact {
        address: address.to_string(),
        display_name: name.to_string(),
        sent_to,
        sent_cc,
        received,
        first_seen: "2026-01-04T08:00:00+00:00".into(),
        last_seen: "2026-07-28T09:00:00+00:00".into(),
        source: ContactSource::Local,
    };

    let mut contacts = std::collections::HashMap::new();
    for c in [
        contact("planung@example.org", "Planung M\u{fc}ller", 12, 3, 20),
        contact("anna.weber@example.com", "Anna Weber", 6, 1, 9),
        contact("buchhaltung@example.org", "Buchhaltung", 2, 0, 4),
    ] {
        contacts.insert(c.address.clone(), c);
    }
    app.contacts_view.index = Some(ContactIndex {
        account: "fixture".into(),
        contacts,
        built_at: "2026-07-28T09:00:00+00:00".into(),
        extractor_version: mp_core::contacts::EXTRACTOR_VERSION,
    });
    app.contacts_view.loaded = true;
    app.recompute_contact_matches();
    app.contacts_view.list_index = 0;
    app
}

/// The frozen Drafts view: the Drafts mailbox active with one parse-skipped
/// draft leading the list as an unopenable error row (#0080), the cursor on
/// it, and one readable draft below. The error row carries the warning glyph
/// and the filename in the theme's `error` colour, and the preview pane shows
/// the parse error and how to fix it.
pub fn drafts_fixture() -> App {
    let mut app = mail_fixture();
    app.active_mailbox = 1;
    app.sidebar_index = 1;

    let skip = EmailEntry {
        draft_sync: None,
        msg: None,
        draft_id: None,
        skip: Some(mp_protocol::draft::DraftSkip {
            path: "/home/u/.local/share/mailypoppins/work/drafts/2026-07-30-reply-to-anna.md"
                .to_string(),
            error: "Failed to parse frontmatter: attachments[0]: invalid type: string \"/x\""
                .to_string(),
        }),
        selector: None,
        from: String::new(),
        to: String::new(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: "2026-07-30-reply-to-anna.md".to_string(),
        status: "error".to_string(),
        date_display: "2026-07-30".to_string(),
        date_sort: "2026-07-30T00:00:00".to_string(),
        read: true,
        answered: false,
        forwarded: false,
        flagged: false,
        has_attachments: false,
        is_invite: false,
        note: None,
        conv: None,
    };
    let draft = EmailEntry {
        draft_sync: None,
        msg: None,
        draft_id: Some("draft-1".to_string()),
        skip: None,
        selector: None,
        from: String::new(),
        to: "anna.weber@example.com".to_string(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: "Re: Statusbericht KW31".to_string(),
        status: "draft".to_string(),
        date_display: "2026-07-29".to_string(),
        date_sort: "2026-07-29T09:00:00".to_string(),
        read: true,
        answered: false,
        forwarded: false,
        flagged: false,
        has_attachments: false,
        is_invite: false,
        note: None,
        conv: None,
    };
    app.emails = Arc::new(vec![skip, draft]);
    app.email_cache = vec![None, Some(Arc::clone(&app.emails)), None, None];
    app.rebuild_visible();
    app.list_index = 0;
    app
}

// ---------------------------------------------------------------------------
// Golden frames
// ---------------------------------------------------------------------------

/// The default mail view: sidebar, list, headers, preview (with the invite
/// event card), activity log and hint bar.
#[test]
pub fn golden_mail_view() {
    let mut app = mail_fixture();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The cells of the three marks a reduced depth must keep apart, read off
/// the true-colour mail view: the focused cursor row's fill, the focused
/// card's title pill and the unread dots.
#[cfg(test)]
fn depth_marks() -> [Vec<(u16, u16)>; 3] {
    let buffer = render_buffer(&mut mail_fixture(), WIDTH, HEIGHT);
    let t = Theme::mailypoppins();
    let mut marks: [Vec<(u16, u16)>; 3] = Default::default();
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let cell = &buffer[(x, y)];
            if cell.bg == t.surface {
                marks[0].push((x, y));
            }
            if cell.bg == t.border_focused {
                marks[1].push((x, y));
            }
            if cell.symbol() == glyphs::UNREAD.rich && cell.fg == t.signal {
                marks[2].push((x, y));
            }
        }
    }
    for (name, cells) in ["cursor row", "focus pill", "unread mark"]
        .iter()
        .zip(&marks)
    {
        assert!(!cells.is_empty(), "the mail view shows no {name}");
    }
    marks
}

/// The mail view drawn with `theme` pinned on this thread, as a snapshot:
/// the text, the runs of the attributes a reduced depth draws with, and at
/// 256 colours the chrome runs, by the pinned theme's slots.
#[cfg(test)]
fn depth_frame(theme: Theme) -> (Buffer, String) {
    let _pin = theme::test_theme::PinnedTheme::set(theme);
    depth_frame_snapshot(&mut mail_fixture())
}

/// `app` drawn with the theme pinned on this thread, as the reduced-depth
/// frames snapshot it, beside the buffer it was read off: the daemon twins
/// of those frames capture through it too.
pub fn depth_frame_snapshot(app: &mut App) -> (Buffer, String) {
    let theme = theme::active();
    let buffer = render_buffer(app, WIDTH, HEIGHT);
    let mut out = format!(
        "== text {WIDTH}x{HEIGHT} (trailing spaces trimmed) ==\n{}\n\
         == depth runs (rev, bold; a fill off the canvas and the focus and signal foregrounds, by slot) ==\n{}",
        text_rows(&buffer),
        depth_runs(&buffer)
    );
    if theme.depth == theme::Depth::Ansi256 {
        out.push_str(&format!(
            "\n== chrome runs (fg and bg of border and title cells, by theme slot) ==\n{}",
            chrome_runs(&buffer)
        ));
    }
    (buffer, out)
}

/// Per-row runs of what a frame at a reduced depth tells its marks apart
/// by: `rev` and `bold`, a fill off the canvas, and the two foregrounds
/// that carry a mark (the focus and the signal), named by slot.
fn depth_runs(buffer: &Buffer) -> String {
    let t = theme::active();
    tag_runs(buffer, |x, y| {
        let cell = &buffer[(x, y)];
        let mut tags = Vec::new();
        if cell.bg != Color::Reset && cell.bg != t.bg {
            tags.push(format!("bg:{}", slot_name(cell.bg)));
        }
        if cell.fg != Color::Reset && [t.border_focused, t.signal].contains(&cell.fg) {
            tags.push(format!("fg:{}", slot_name(cell.fg)));
        }
        if cell.modifier.contains(Modifier::REVERSED) {
            tags.push("rev".to_string());
        }
        if cell.modifier.contains(Modifier::BOLD) {
            tags.push("bold".to_string());
        }
        tags.join("+")
    })
}

/// The mail view on a 256-colour terminal (PERSO-429 unit 11): no RGB
/// reaches the terminal, and the cursor row, the focus pill and the unread
/// dot keep three indices apart from each other and from the canvas.
#[test]
pub fn golden_mail_view_at_256_colours() {
    let [cursor, pill, unread] = depth_marks();
    let theme = Theme::mailypoppins().at_depth(theme::Depth::Ansi256);
    let (buffer, snapshot) = depth_frame(theme);
    for cell in &buffer.content {
        assert!(
            !matches!(cell.fg, Color::Rgb(..)) && !matches!(cell.bg, Color::Rgb(..)),
            "an RGB colour reached a 256-colour frame: {cell:?}"
        );
    }
    let colour = |cells: &[(u16, u16)], read: fn(&ratatui::buffer::Cell) -> Color| {
        let colours: HashSet<String> = cells
            .iter()
            .map(|&(x, y)| format!("{:?}", read(&buffer[(x, y)])))
            .collect();
        assert_eq!(colours.len(), 1, "one mark, one colour: {colours:?}");
        read(&buffer[cells[0]])
    };
    let fill = colour(&cursor, |c| c.bg);
    let focus = colour(&pill, |c| c.bg);
    let dot = colour(&unread, |c| c.fg);
    assert_eq!(
        (fill, focus, dot),
        (theme.surface, theme.border_focused, theme.signal)
    );
    let apart: HashSet<String> = [fill, focus, dot, theme.bg]
        .iter()
        .map(|c| format!("{c:?}"))
        .collect();
    assert_eq!(
        apart.len(),
        4,
        "{fill:?} {focus:?} {dot:?} on {:?}",
        theme.bg
    );
    assert_snapshot!(snapshot);
}

/// The mail view with no colour (`NO_COLOR`): no cell carries a colour,
/// the cursor row is reversed, the focus pill reversed and bold, and the
/// unread dot bold on the terminal's own ground.
#[test]
pub fn golden_mail_view_with_no_colour() {
    let [cursor, pill, unread] = depth_marks();
    let (buffer, snapshot) = depth_frame(Theme::mailypoppins().at_depth(theme::Depth::NoColor));
    for cell in &buffer.content {
        assert_eq!(
            (cell.fg, cell.bg),
            (Color::Reset, Color::Reset),
            "a colour reached a no-colour frame: {cell:?}"
        );
    }
    let has = |&(x, y): &(u16, u16), m: Modifier| buffer[(x, y)].modifier.contains(m);
    for cell in &cursor {
        assert!(has(cell, Modifier::REVERSED), "cursor row at {cell:?}");
    }
    for cell in &pill {
        assert!(
            has(cell, Modifier::REVERSED) && has(cell, Modifier::BOLD),
            "focus pill at {cell:?}"
        );
    }
    let off_cursor: Vec<_> = unread.iter().filter(|c| !cursor.contains(c)).collect();
    assert!(
        !off_cursor.is_empty(),
        "every unread dot sits on the cursor row"
    );
    for cell in off_cursor {
        assert!(
            has(cell, Modifier::BOLD) && !has(cell, Modifier::REVERSED),
            "unread dot at {cell:?}"
        );
    }
    assert_snapshot!(snapshot);
}

/// A Nerd Font icon: a code point in a private use area.
#[cfg(test)]
fn is_private_use(c: char) -> bool {
    matches!(c as u32, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD)
}

/// With `glyphs = "plain"` no frame draws a Nerd Font icon: the mail view,
/// an open conversation, the calendar week, the command palette and the
/// help, at the cards size and on the narrow screen (PERSO-429).
#[test]
fn no_plain_frame_draws_a_private_use_glyph() {
    let _plain = glyphs::test_glyphs::PinnedGlyphs::set(glyphs::GlyphSet::Plain);
    type Scene = (&'static str, fn() -> App);
    let scenes: [Scene; 5] = [
        ("mail", mail_fixture),
        ("conversation", conversation_app),
        ("calendar-week", calendar_week_app),
        ("palette", command_palette_app),
        ("help", help_overlay_app),
    ];
    let mut failures = Vec::new();
    for (name, build) in scenes {
        for (width, height) in [CARDS_WIDE, CARDS_NARROW] {
            let buffer = render_buffer(&mut build(), width, height);
            for y in 0..height {
                for x in 0..width {
                    let symbol = buffer[(x, y)].symbol();
                    if symbol.chars().any(is_private_use) {
                        failures.push(format!(
                            "{name} {width}x{height} at ({x}, {y}): {:?} in {:?}",
                            symbol,
                            row_text(&buffer, y).trim_end()
                        ));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every single-line input ends its typed text with the one caret of the
/// cards design, [`glyphs::INPUT_CARET`] (the palette query's in the
/// mockups), and no frame draws a full block for it: the search line and
/// the date and attach prompts it lends its slot to, the note text, the
/// search form, the mailbox and save pickers, the signature name, the help
/// and activity filters and a compose field (PERSO-429).
#[test]
fn every_single_line_input_draws_the_one_caret() {
    type Scene = (&'static str, fn() -> App);
    let scenes: [Scene; 11] = [
        ("search line", || {
            let mut app = mail_fixture();
            app.focus = crate::app::Focus::Search;
            app.search_query = "qwz1".to_string();
            app
        }),
        ("jump-date prompt", || {
            let mut app = mail_view_jump_date_prompt_app();
            app.jump_date_input = Some("qwz1".to_string());
            app
        }),
        ("attach prompt", || {
            let mut app = drafts_view_attach_prompt_app();
            app.attach_file_input = Some("qwz1".to_string());
            app
        }),
        ("note text", || {
            let mut app = mail_view_note_prompt_app();
            if let Some(prompt) = app.note_prompt.as_mut() {
                prompt.stage = crate::app::NoteStage::Text {
                    preset: None,
                    text: "qwz1".to_string(),
                    send: false,
                };
            }
            app
        }),
        ("search form", || {
            let mut app = search_form_empty_app();
            app.search_form.from = "qwz1".to_string();
            app
        }),
        ("mailbox picker", || {
            let mut app = mail_fixture();
            app.overlay = Overlay::Mailbox(crate::app::MailboxPicker {
                query: "qwz1".to_string(),
                candidates: Vec::new(),
                filtered: Vec::new(),
                selected: 0,
                purpose: crate::app::PickerPurpose::Jump,
            });
            app
        }),
        ("save picker", || {
            let mut app = mail_fixture();
            app.overlay = Overlay::Dir(crate::app::DirPicker {
                mode: crate::app::DirPickerMode::Zoxide,
                query: "qwz1".to_string(),
                zoxide_results: Vec::new(),
                zoxide_available: true,
                current_dir: std::path::PathBuf::from("/tmp"),
                dir_entries: Vec::new(),
                selected: 0,
                sources: Vec::new(),
            });
            app
        }),
        ("signature name", || {
            let mut app = signatures_overlay_app();
            if let Overlay::Signatures(overlay) = &mut app.overlay {
                overlay.mode = SignaturesMode::New;
                overlay.input = "qwz1".to_string();
            }
            app
        }),
        ("help filter", || {
            let mut app = help_overlay_app();
            app.help_filter = "qwz1".to_string();
            app.help_filter_active = true;
            app
        }),
        ("activity filter", || {
            let mut app = mail_fixture();
            app.overlay = Overlay::Activity;
            app.activity_filter = "qwz1".to_string();
            app.activity_filter_active = true;
            app
        }),
        ("compose field", || {
            let mut app = compose_wizard_with_body_app();
            if let Overlay::Compose(wizard) = &mut app.overlay {
                wizard.focus = ComposeField::Subject;
                wizard.subject = "qwz1".to_string();
            }
            app
        }),
    ];
    let caret = glyphs::INPUT_CARET.get();
    let mut failures = Vec::new();
    for (name, build) in scenes {
        let buffer = render_buffer(&mut build(), WIDTH, HEIGHT);
        let rows: Vec<String> = (0..HEIGHT).map(|y| row_text(&buffer, y)).collect();
        match rows.iter().find(|row| row.contains("qwz1")) {
            Some(row) if row.contains(&format!("qwz1{caret}")) => {}
            Some(row) => failures.push(format!("{name}: no caret after the text in {row:?}")),
            None => failures.push(format!("{name}: the typed text is not drawn")),
        }
        if let Some(row) = rows.iter().find(|row| row.contains('\u{2588}')) {
            failures.push(format!("{name}: a block in {row:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The mail view with `glyphs = "plain"` at the cards size: the pills keep
/// their fill with a space for each cap, the list's dots and marks are
/// their Unicode fallbacks, and the sidebar names its mailboxes without
/// icons.
#[test]
pub fn golden_mail_view_with_plain_glyphs() {
    let _plain = glyphs::test_glyphs::PinnedGlyphs::set(glyphs::GlyphSet::Plain);
    let (width, height) = CARDS_WIDE;
    assert_snapshot!(frame_snapshot(&mut mail_fixture(), width, height));
}

/// The mail view with two rows toggle-selected: adds the checkbox column, the
/// selection foreground runs, and the `N SELECTED` hint-bar badge. Captured
/// separately because the selection changes the list layout, and the default
/// frame above is the one users see most.
pub fn mail_view_with_selection_app() -> App {
    let mut app = mail_fixture();
    app.selection = HashSet::from([
        EntryKey::Msg(MessageRef::new(1)),
        EntryKey::Msg(MessageRef::new(3)),
    ]);
    // Cursor off the selection: the cursor fill and the selection foreground
    // are separate signals and must stay separable in the legend.
    app.list_index = 1;
    app.prime_preview_body(BODY_ROW_2);
    app
}

#[test]
pub fn golden_mail_view_with_selection() {
    let mut app = mail_view_with_selection_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The mail view with the second status axis on screen (#TKT-0051): the same
/// fixture with one answered row and one forwarded row, so the marker column
/// carries three of its states at once (unread, answered, forwarded).
///
/// The fourth state, the blank marker of a plain read row, is not in this
/// frame: every already-read row here is mutated into a history glyph. Nor is
/// the precedence rule that matters most, unread outranking a history glyph,
/// which would render as an unread marker and so show nothing a frame can
/// tell apart. Both are pinned by the unit tests in `ui::list` instead; what
/// this frame is for is the glyphs' column geometry, which the default frame
/// above cannot show.
///
/// Captured separately from the default frame, which stays the read/unread
/// picture users see most, and which is what the pre-nuke parity capture was
/// recorded against.
pub fn mail_view_with_the_status_axis_app() -> App {
    let mut app = mail_fixture();
    let mut emails = (*app.emails).clone();
    emails[1].answered = true;
    emails[3].forwarded = true;
    // Answered outranks forwarded on one row, which is the only precedence
    // rule a frame can show.
    emails[4].answered = true;
    emails[4].forwarded = true;
    app.emails = Arc::new(emails);
    app.email_cache = vec![Some(Arc::clone(&app.emails)), None, None, None];
    app.rebuild_visible();
    app
}

#[test]
pub fn golden_mail_view_with_the_status_axis() {
    let mut app = mail_view_with_the_status_axis_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The flagged-only view (#0079): the same fixture with two rows flagged and
/// the filter armed, so the frame carries the title's `(flagged)` marker, the
/// narrowed list, and the status line's `shown/total` pair.
pub fn mail_view_flagged_filter_app() -> App {
    let mut app = mail_fixture();
    let mut emails = (*app.emails).clone();
    emails[1].flagged = true;
    emails[3].flagged = true;
    app.emails = Arc::new(emails);
    app.email_cache = vec![Some(Arc::clone(&app.emails)), None, None, None];
    app.flagged_only = true;
    app.rebuild_visible();
    app.prime_preview_body(BODY_ROW_2);
    app
}

#[test]
pub fn golden_mail_view_flagged_filter() {
    let mut app = mail_view_flagged_filter_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// A note (PERSO-315) as the frames show it, on `key` of the fixture.
pub fn fixture_note(
    id: &str,
    key: &str,
    state: mp_protocol::note::NoteState,
) -> mp_protocol::note::Note {
    mp_protocol::note::Note {
        id: id.to_string(),
        selector: Some(format!("mp://work/INBOX/{key}")),
        account: "work".to_string(),
        message_id: Some(key.to_string()),
        draft_id: None,
        preset: Some("r".to_string()),
        text: "Yes for Tuesday, ask for the agenda".to_string(),
        state,
        result: (state == mp_protocol::note::NoteState::Done)
            .then(|| "Drafted a reply: mp://work/drafts/d-tuesday".to_string()),
        created: "2026-11-16T09:00:00Z".to_string(),
        updated: "2026-11-16T09:30:00Z".to_string(),
        from: "Stefan Fuchs <s.fuchs@example.org>".to_string(),
        to: "sylvain@example.org".to_string(),
        subject: format!("Subject of {key}"),
        orphaned: false,
    }
}

/// The notes on mail (PERSO-315): three rows carrying a note in each state,
/// one of them flagged too, and the cursor on the done one, whose band above
/// the body names the instruction and the agent's result.
pub fn mail_view_with_notes_app() -> App {
    use mp_protocol::note::NoteState;
    let mut app = mail_fixture();
    let mut emails = (*app.emails).clone();
    for (i, email) in emails.iter_mut().enumerate() {
        email.selector = Some(format!("mp://work/INBOX/m{i}@example.org"));
    }
    emails[1].note = Some(NoteState::Done);
    emails[2].note = Some(NoteState::Open);
    emails[2].flagged = true;
    emails[3].note = Some(NoteState::HandedOff);
    app.emails = Arc::new(emails);
    app.email_cache = vec![Some(Arc::clone(&app.emails)), None, None, None];
    app.rebuild_visible();
    app.list_index = 1;
    app.prime_preview_body(BODY_ROW_2);
    app.prime_preview_note(
        fixture_note("n1", "m1@example.org", NoteState::Done),
        Some("Reply".to_string()),
    );
    app
}

#[test]
pub fn golden_mail_view_with_notes() {
    let mut app = mail_view_with_notes_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The note prompt `n` opens over the list (PERSO-315), on the presets the
/// daemon ships built in.
pub fn mail_view_note_prompt_app() -> App {
    let mut app = mail_fixture();
    app.prime_preview_body(BODY_ROW_2);
    app.note_prompt = Some(crate::app::NotePrompt::new(
        crate::app::NoteTarget::Rows(vec!["mp://work/INBOX/m1@example.org".to_string()]),
        mp_core::config::default_note_presets(),
        None,
    ));
    app
}

#[test]
pub fn golden_mail_view_note_prompt() {
    let mut app = mail_view_note_prompt_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The notes list (`N`, PERSO-315): a note in each state and one asking for
/// a new email, the cursor on the done one, its result under the rows.
pub fn notes_overlay_app() -> App {
    use mp_protocol::note::NoteState;
    let mut app = mail_fixture();
    let mut new_email = fixture_note("n4", "none", NoteState::Open);
    new_email.selector = None;
    new_email.message_id = None;
    new_email.preset = None;
    new_email.text = "Ask Anna for the slides of Thursday".to_string();
    new_email.from = String::new();
    new_email.subject = String::new();
    app.overlay = Overlay::Notes(Box::new(crate::app::NotesOverlay {
        notes: vec![
            new_email,
            fixture_note("n3", "m3@example.org", NoteState::HandedOff),
            fixture_note("n2", "m2@example.org", NoteState::Done),
            fixture_note("n1", "m1@example.org", NoteState::Open),
        ],
        selected: 2,
        prompt: None,
        presets: mp_core::config::default_note_presets(),
    }));
    app
}

#[test]
pub fn golden_notes_overlay() {
    let mut app = notes_overlay_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The notes list with `a`'s prompt typing free text (PERSO-428): the line
/// says Enter saves and Ctrl+S saves and sends.
pub fn notes_overlay_text_prompt_app() -> App {
    let mut app = notes_overlay_app();
    if let Overlay::Notes(overlay) = &mut app.overlay {
        let mut prompt = crate::app::NotePrompt::new(
            crate::app::NoteTarget::NewEmail("work".to_string()),
            mp_core::config::default_note_presets(),
            None,
        );
        prompt.stage = crate::app::NoteStage::Text {
            preset: None,
            text: "Ask Anna".to_string(),
            send: false,
        };
        overlay.prompt = Some(prompt);
    }
    app
}

#[test]
pub fn golden_notes_overlay_text_prompt() {
    let mut app = notes_overlay_text_prompt_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The jump-to-date prompt armed (#0017): the `date:` input row the list pane
/// borrows from the search slot, with the typed text and the block cursor,
/// over an unfiltered list. Nothing else moves, which is the property that
/// distinguishes this from `/`: the rows are the same rows in the same order.
pub fn mail_view_jump_date_prompt_app() -> App {
    let mut app = mail_fixture();
    app.jump_date_input = Some("last week".to_string());
    app.prime_preview_body(BODY_ROW_2);
    app
}

#[test]
pub fn golden_mail_view_jump_date_prompt() {
    let mut app = mail_view_jump_date_prompt_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The preview pane zoomed to the whole content area (#TKT-0044).
///
/// What the frame pins is that a zoom is a *layout* change and nothing else:
/// the pane keeps its own renderer, its own border and its own title, the
/// sidebar, list and headers are gone, and the hint bar stays: the row that
/// says how to leave a zoom must survive it. The
/// badge reads `BODY ZOOM`, which is the only chrome left that can say the
/// other panes are hidden rather than empty.
pub fn mail_view_zoomed_preview_app() -> App {
    let mut app = mail_fixture();
    app.focus = crate::app::Focus::Preview;
    app.zoomed = true;
    app
}

#[test]
pub fn golden_mail_view_zoomed_preview() {
    let mut app = mail_view_zoomed_preview_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The email list zoomed, from the same fixture (#TKT-0044).
///
/// The list is the pane a zoom changes most: the same table gets the whole
/// width, so the subject column stops being truncated at 40 columns. Captured
/// beside the preview zoom because the two exercise different renderers under
/// the same layout branch.
pub fn mail_view_zoomed_list_app() -> App {
    let mut app = mail_fixture();
    app.zoomed = true;
    app
}

#[test]
pub fn golden_mail_view_zoomed_list() {
    let mut app = mail_view_zoomed_list_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The calendar agenda plus the shared event card.
#[test]
pub fn golden_calendar_view() {
    let mut app = calendar_fixture();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The Calendar view with the cursor on the cancelled event (#0031): the row
/// keeps its strike-through badge *and* the detail pane leads with the
/// cancellation banner above an otherwise complete card -- a tombstone the
/// user can still read, never a deleted event.
pub fn calendar_view_cancelled_event_detail_app() -> App {
    let mut app = calendar_fixture();
    app.calendar_view.list_index = 6;
    app
}

#[test]
pub fn golden_calendar_view_cancelled_event_detail() {
    let mut app = calendar_view_cancelled_event_detail_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The Contacts view: the ranked list owning the left column, the shared
/// cursor-row fill, and the detail pane on the right (#TKT-0048).
#[test]
pub fn golden_contacts_view() {
    let mut app = contacts_fixture();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The Drafts view with a parse-skipped draft as an error row (#0080): the
/// warning glyph and filename in the error colour lead the list where the
/// draft would sit, and the preview names the parse failure and the fix.
#[test]
pub fn golden_drafts_view_with_a_parse_skip() {
    let mut app = drafts_fixture();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The attach-file prompt armed on a Drafts row (#0098): the `attach:` input
/// row the list pane borrows from the search slot, with the typed path and the
/// block cursor, over the unfiltered Drafts list. The same one-line borrow the
/// jump-to-date prompt uses, only the prefix and the mailbox differ.
pub fn drafts_view_attach_prompt_app() -> App {
    let mut app = drafts_fixture();
    // Cursor on the readable draft below the parse-skip row.
    app.list_index = 1;
    app.attach_file_input = Some("~/Documents/report.pdf".to_string());
    app
}

#[test]
pub fn golden_drafts_view_attach_prompt() {
    let mut app = drafts_view_attach_prompt_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The two inline prompts over the list name the keys that confirm and
/// cancel them (PERSO-403), as the Calendar's jump prompt and every overlay
/// do: the bar below names no key while a text input holds the keyboard.
#[test]
fn the_inline_prompts_name_enter_and_esc() {
    for (name, mut app, keys) in [
        (
            "jump-to-date",
            mail_view_jump_date_prompt_app(),
            "Enter: go | Esc: cancel",
        ),
        (
            "attach",
            drafts_view_attach_prompt_app(),
            "Enter: attach | Esc: cancel",
        ),
    ] {
        let text = text_rows(&render_buffer(&mut app, WIDTH, HEIGHT));
        assert!(
            text.contains(keys),
            "the {name} prompt does not say {keys:?}:\n{text}"
        );

        // An overlay takes the keys before any input (`App::text_input`), so
        // the prompt under it names none.
        app.overlay = Overlay::Help;
        let text = text_rows(&render_buffer(&mut app, WIDTH, HEIGHT));
        assert!(
            !text.contains(keys),
            "the {name} prompt says {keys:?} under the help overlay:\n{text}"
        );
    }
}

/// The help overlay floating over the dimmed mail view. Rendered straight
/// through `ui::view` with `Overlay::Help` set, exactly as the event loop
/// leaves the state after `?`; no event loop is needed.
pub fn help_overlay_app() -> App {
    let mut app = mail_fixture();
    app.overlay = Overlay::Help;
    app
}

#[test]
pub fn golden_help_overlay() {
    let mut app = help_overlay_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The help overlay filtered on `agent` shows the notes list's `x` and the
/// note prompt's send-now keys in their PERSO-428 wording.
#[test]
pub fn help_overlay_names_the_send_to_agent_keys() {
    let mut app = help_overlay_app();
    app.help_filter = "agent".to_string();
    let text = text_rows(&render_buffer(&mut app, WIDTH, HEIGHT));
    // A help row holds the description at the left and its keys at the
    // right edge (PERSO-429), so each wording is checked with its key.
    for (wording, keys) in [
        ("Send the open notes to the agent", "x"),
        ("In the note prompt: save, then", "Ctrl+S"),
    ] {
        let rest = text
            .lines()
            .find_map(|row| row.split_once(wording).map(|(_, rest)| rest));
        assert!(
            rest.is_some_and(|rest| rest.contains(&format!("  {keys} "))),
            "the help does not say {wording:?} with {keys:?}:\n{text}"
        );
    }
}

/// The note chooser's send line names the Shift of a preset's capital with
/// the glyph table's mark, as the line above it takes the clear key's
/// (PERSO-429).
#[test]
fn the_note_chooser_takes_its_shift_mark_from_the_glyph_table() {
    let text = text_rows(&render_buffer(
        &mut mail_view_note_prompt_app(),
        WIDTH,
        HEIGHT,
    ));
    let row = text
        .lines()
        .find(|row| row.contains("save, then send to agent"))
        .unwrap_or_else(|| panic!("no send line in the note chooser:\n{text}"));
    let mark = format!("{}key", crate::glyphs::SHIFT.get());
    assert!(row.contains(&mark), "{mark:?} missing: {row}");
}

/// The command palette (`:` / `Ctrl+p`, #0100) floating over the dimmed mail
/// view, freshly opened with an empty query so the full runnable catalogue
/// shows from the top, its first entry highlighted. Pins the palette chrome
/// (query line, action list, footer) and proves it derives from `KEYMAP`.
pub fn command_palette_app() -> App {
    let mut app = mail_fixture();
    app.overlay = Overlay::Palette(CommandPalette::new(app.theme_name));
    app
}

#[test]
pub fn golden_command_palette() {
    let mut app = command_palette_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The command palette filtered with `theme` (PERSO-440): the `app` group of
/// `Theme: <name>` rows, the default theme marked `current`.
pub fn command_palette_themes_app() -> App {
    let mut app = command_palette_app();
    for c in "theme".chars() {
        app.handle_key(crossterm::event::KeyCode::Char(c).into());
    }
    app
}

#[test]
pub fn golden_command_palette_themes() {
    let mut app = command_palette_themes_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The mail view, its preview body drawn and cached, switched from the
/// palette to `tokyo-night` under a theme pinned at `depth`, then drawn
/// again: `(before, after)`.
#[cfg(test)]
fn mail_view_across_a_theme_switch(depth: theme::Depth) -> (Buffer, Buffer) {
    use crossterm::event::KeyCode;
    let mut app = mail_fixture();
    let before = render_buffer(&mut app, WIDTH, HEIGHT);
    app.handle_key(KeyCode::Char(':').into());
    for c in "tokyo".chars() {
        app.handle_key(KeyCode::Char(c).into());
    }
    app.handle_key(KeyCode::Enter.into());
    assert_eq!(
        *theme::active(),
        Theme::tokyo_night().at_depth(depth),
        "the palette switched the theme"
    );
    // The status line's confirmation is not the subject: drop it so the
    // frame differs from the first one only in its colours.
    app.status_message = None;
    app.status_log.clear();
    let after = render_buffer(&mut app, WIDTH, HEIGHT);
    (before, after)
}

/// Every cell of `after` whose foreground or background is a slot colour of
/// `old` and of no slot of `new`: a colour the switch left behind.
#[cfg(test)]
fn stale_cells(after: &Buffer, old: &Theme, new: &Theme) -> Vec<String> {
    let new_colours: HashSet<Color> = theme::named_slots(new).map(|(_, c)| c).into();
    let stale: HashSet<(&str, Color)> = theme::named_slots(old)
        .into_iter()
        .filter(|(_, c)| !new_colours.contains(c))
        .collect();
    let area = after.area;
    let mut found = Vec::new();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &after[(x, y)];
            for (slot, colour) in &stale {
                if cell.fg == *colour || cell.bg == *colour {
                    found.push(format!("({x},{y}) {:?} keeps {slot}", cell.symbol()));
                }
            }
        }
    }
    found
}

/// A switch from the palette redraws every view in the new theme at once
/// (PERSO-440): no cell keeps a colour of the old theme's, the cached
/// preview body included, whose rows change colour.
#[test]
fn a_theme_switch_leaves_no_colour_of_the_old_theme() {
    let old = Theme::mailypoppins();
    let _pin = theme::test_theme::PinnedTheme::set(old);
    let (before, after) = mail_view_across_a_theme_switch(theme::Depth::TrueColor);

    let stale = stale_cells(&after, &old, &Theme::tokyo_night());
    assert!(stale.is_empty(), "{}", stale.join("\n"));
    let body_y = (0..HEIGHT)
        .find(|&y| row_text(&after, y).contains("Hallo Sylvain"))
        .expect("the preview body is on screen");
    let recoloured = (0..WIDTH).any(|x| {
        let (was, is) = (&before[(x, body_y)], &after[(x, body_y)]);
        was.symbol() == is.symbol() && was.symbol() != " " && was.fg != is.fg
    });
    assert!(recoloured, "the cached body row {body_y} changed colour");
}

/// At 256 colours the switched theme is brought down to the terminal's
/// depth like the one it replaced: no cell of the redrawn frame is RGB.
#[test]
fn a_theme_switch_keeps_the_terminal_depth() {
    let old = Theme::mailypoppins().at_depth(theme::Depth::Ansi256);
    let _pin = theme::test_theme::PinnedTheme::set(old);
    let (_, after) = mail_view_across_a_theme_switch(theme::Depth::Ansi256);

    let area = after.area;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let cell = &after[(x, y)];
            assert!(
                !matches!(cell.fg, Color::Rgb(..)) && !matches!(cell.bg, Color::Rgb(..)),
                "({x},{y}) {:?} is RGB at 256 colours: {cell:?}",
                cell.symbol()
            );
        }
    }
    let stale = stale_cells(
        &after,
        &old,
        &Theme::tokyo_night().at_depth(theme::Depth::Ansi256),
    );
    assert!(stale.is_empty(), "{}", stale.join("\n"));
}

/// The account picker (`ga`, #0147) floating over the dimmed mail view: three
/// accounts in config order, `work` current, the cursor on `home`, which has
/// new mail and so carries the dot.
pub fn account_picker_app() -> App {
    let mut app = mail_fixture();
    app.accounts = ["work", "home", "club"]
        .into_iter()
        .map(AccountState::for_tests)
        .collect();
    app.accounts[1].has_unseen = true;
    app.active_account = 0;
    app.account_config.name = "work".to_string();
    app.overlay = Overlay::Account(AccountPicker { selected: 1 });
    app
}

#[test]
pub fn golden_account_picker() {
    let mut app = account_picker_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The signatures overlay (`cs`, #0107) in browse mode: three signature files
/// with the account default starred, the cursor on the second, and the browse
/// footer. Built from a literal state (never the real signatures directory),
/// so the frame stays frozen like every other fixture here.
pub fn signatures_overlay_app() -> App {
    let mut app = mail_fixture();
    app.overlay = Overlay::Signatures(SignaturesOverlay {
        account: "work".to_string(),
        names: vec![
            "casual".to_string(),
            "work".to_string(),
            "work-external".to_string(),
        ],
        default: Some("work".to_string()),
        selected: 1,
        mode: SignaturesMode::Browse,
        input: String::new(),
    });
    app
}

#[test]
pub fn golden_signatures_overlay() {
    let mut app = signatures_overlay_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The block chooser (`B`, PERSO-261) on a sender's address and its domain,
/// the cursor on the domain: the two rows, what a block does, and the footer
/// naming what Enter blocks.
pub fn block_chooser_app() -> App {
    let mut app = mail_fixture();
    let mut chooser =
        BlockChooser::for_sender("Offers <Offers@Shop.Example>", &[]).expect("an address");
    chooser.select(1);
    app.overlay = Overlay::BlockSender(chooser);
    app
}

#[test]
pub fn golden_block_chooser() {
    let mut app = block_chooser_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The block chooser on a colleague's message: the domain is the user's own,
/// so its row is dimmed with the reason and the cursor stays on the address.
pub fn block_chooser_own_domain_app() -> App {
    let mut app = mail_fixture();
    let mut chooser = BlockChooser::for_sender(
        "Robin <robin@company.example>",
        &["me@company.example".to_string()],
    )
    .expect("the address is offered");
    chooser.select(1);
    app.overlay = Overlay::BlockSender(chooser);
    app
}

#[test]
pub fn golden_block_chooser_own_domain() {
    let mut app = block_chooser_own_domain_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The blocked senders (`sb`, PERSO-261): an address and a domain, the cursor
/// on the second.
pub fn blocked_senders_app() -> App {
    let mut app = mail_fixture();
    app.overlay = Overlay::BlockedSenders(BlockedSendersOverlay {
        entries: vec![
            "@spam.example".to_string(),
            "offers@shop.example".to_string(),
        ],
        selected: 1,
    });
    app
}

#[test]
pub fn golden_blocked_senders() {
    let mut app = blocked_senders_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The Outlook-shape server-search form (#0086b), empty: the scope toggle, the
/// four text fields, the two date fields, the attachment toggle and the empty
/// Advanced line with its placeholder. `From` is focused (the default landing).
pub fn search_form_empty_app() -> App {
    let mut app = mail_fixture();
    app.overlay = Overlay::Search;
    app.server_search_focus = SearchOverlayFocus::Field(SearchField::From);
    app
}

#[test]
pub fn golden_search_form_empty() {
    let mut app = search_form_empty_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The same form filled from the structured fields with the attachment toggle
/// on and `Current Mailbox` scope, so the frame carries a value in every field
/// row and the `[x]` toggle state. The Advanced line is empty, so the
/// structured fields render live (not greyed).
pub fn search_form_filled_app() -> App {
    let mut app = mail_fixture();
    app.overlay = Overlay::Search;
    app.server_search_focus = SearchOverlayFocus::Field(SearchField::Keywords);
    app.search_form = crate::app::SearchForm {
        scope: crate::app::SearchScopeState(crate::app::SearchScope::CurrentMailbox),
        from: "boss@corp.com".to_string(),
        to: String::new(),
        subject: "budget".to_string(),
        keywords: "invoice OR receipt".to_string(),
        after: "2026-01-01".to_string(),
        before: "2026-07-01".to_string(),
        attachment: true,
        advanced: String::new(),
    };
    app
}

#[test]
pub fn golden_search_form_filled() {
    let mut app = search_form_filled_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// A New compose wizard with the inline body field focused and a short
/// multi-line message typed into it (#0097). Pins the body label, the wrapped
/// body text with its cursor block, and the Ctrl+g submit hint that replaced
/// the old Subject-is-last layout.
pub fn compose_wizard_with_body_app() -> App {
    let mut app = mail_fixture();
    app.overlay = Overlay::Compose(ComposeWizard {
        mode: ComposeMode::New,
        to: "alice@example.com".to_string(),
        cc: String::new(),
        bcc: String::new(),
        subject: "Lunch Thursday".to_string(),
        body: "Works for me.\nSee you at noon.".to_string(),
        focus: ComposeField::Body,
        signature_name: None,
        signature_initial: None,
        signature_edited: false,
        available_signatures: Vec::new(),
        suggestions: Vec::new(),
        suggestion_idx: 0,
        contacts: None,
    });
    app.focus = crate::app::Focus::ComposeWizard;
    app
}

#[test]
pub fn golden_compose_wizard_with_body() {
    let mut app = compose_wizard_with_body_app();
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

// ---------------------------------------------------------------------------
// Cards sizes (PERSO-429)
// ---------------------------------------------------------------------------
//
// The screens the cards redesign is judged at, at the two sizes its figures
// are drawn at, with the chrome runs on top of the style runs: today's look,
// pinned before the redesign changes it, so each of its steps is a snapshot
// diff.

/// The wide size of the cards figures, width by height.
pub const CARDS_WIDE: (u16, u16) = (160, 44);
/// The narrow size of the cards figures, width by height.
pub const CARDS_NARROW: (u16, u16) = (80, 24);

/// The mail view with the reader focused: the default fixture with the
/// keyboard on the body instead of the list, so the focused frame moves.
pub fn mail_view_reader_focus_app() -> App {
    let mut app = mail_fixture();
    app.focus = crate::app::Focus::Preview;
    app
}

/// The Inbox as conversations (#0142): the invite alone on top, the
/// Statusbericht conversation open on its three members (one of them the
/// user's own reply from Sent), the newsletter conversation closed, and two
/// lone rows. The cursor on the first member.
pub fn conversation_app() -> App {
    use crate::app::{ConvHeader, ConvRole};
    let mut app = mail_fixture();
    app.list_modes.grouped_by_default = true;
    let base = (*app.emails).clone();
    let thread = "<kw31@example.com>";
    let header = |mut e: EmailEntry, thread: &str, count: u64, expanded: bool| {
        e.conv = Some(ConvRole::Header(ConvHeader {
            thread_id: thread.to_string(),
            count,
            participants: vec!["Anna Weber".into(), "Sylvain".into()],
            member_ids: e.msg.into_iter().collect(),
            latest_read: e.read,
            date_display: e.date_display.clone(),
            date_sort: e.date_sort.clone(),
            expanded,
            ..Default::default()
        }));
        e
    };
    let member = |row: i64, from: &str, date: &str, mailbox: &str, own: bool| {
        let mut e = email(
            row,
            from,
            "Re: Statusbericht KW31",
            date,
            true,
            false,
            false,
        );
        e.conv = Some(ConvRole::Member {
            thread_id: thread.to_string(),
            mailbox: mailbox.to_string(),
            own,
        });
        e
    };
    app.emails = Arc::new(vec![
        base[0].clone(),
        header(base[1].clone(), thread, 3, true),
        member(
            21,
            "Anna Weber <anna.weber@example.com>",
            "2026-07-27",
            "inbox",
            false,
        ),
        member(
            22,
            "Sylvain <sylvain@example.org>",
            "2026-07-26",
            "sent",
            true,
        ),
        member(
            23,
            "Anna Weber <anna.weber@example.com>",
            "2026-07-25",
            "inbox",
            false,
        ),
        base[2].clone(),
        header(base[3].clone(), "<news@example.edu>", 2, false),
        base[4].clone(),
    ]);
    app.email_cache = vec![Some(Arc::clone(&app.emails)), None, None, None];
    app.rebuild_visible();
    app.list_index = 2;
    app.prime_preview_body(BODY_ROW_2);
    app
}

/// The calendar week grid of the frozen calendar, cursor on the first event.
pub fn calendar_week_app() -> App {
    let mut app = calendar_fixture();
    app.calendar_view.layout = CalendarLayout::Week;
    app.recompute_calendar_entries(None);
    app
}

#[test]
pub fn golden_cards_mail_list_focus_160x44() {
    let (w, h) = CARDS_WIDE;
    assert_snapshot!(cards_frame_snapshot(&mut mail_fixture(), w, h));
}

#[test]
pub fn golden_cards_mail_list_focus_80x24() {
    let (w, h) = CARDS_NARROW;
    assert_snapshot!(cards_frame_snapshot(&mut mail_fixture(), w, h));
}

#[test]
pub fn golden_cards_mail_reader_focus_160x44() {
    let (w, h) = CARDS_WIDE;
    assert_snapshot!(cards_frame_snapshot(
        &mut mail_view_reader_focus_app(),
        w,
        h
    ));
}

#[test]
pub fn golden_cards_mail_reader_focus_80x24() {
    let (w, h) = CARDS_NARROW;
    assert_snapshot!(cards_frame_snapshot(
        &mut mail_view_reader_focus_app(),
        w,
        h
    ));
}

#[test]
pub fn golden_cards_conversation_160x44() {
    let (w, h) = CARDS_WIDE;
    assert_snapshot!(cards_frame_snapshot(&mut conversation_app(), w, h));
}

#[test]
pub fn golden_cards_conversation_80x24() {
    let (w, h) = CARDS_NARROW;
    assert_snapshot!(cards_frame_snapshot(&mut conversation_app(), w, h));
}

#[test]
pub fn golden_cards_calendar_week_160x44() {
    let (w, h) = CARDS_WIDE;
    assert_snapshot!(cards_frame_snapshot(&mut calendar_week_app(), w, h));
}

#[test]
pub fn golden_cards_calendar_week_80x24() {
    let (w, h) = CARDS_NARROW;
    assert_snapshot!(cards_frame_snapshot(&mut calendar_week_app(), w, h));
}

#[test]
pub fn golden_cards_command_palette_160x44() {
    let (w, h) = CARDS_WIDE;
    assert_snapshot!(cards_frame_snapshot(&mut command_palette_app(), w, h));
}

#[test]
pub fn golden_cards_command_palette_80x24() {
    let (w, h) = CARDS_NARROW;
    assert_snapshot!(cards_frame_snapshot(&mut command_palette_app(), w, h));
}

#[test]
pub fn golden_cards_contacts_160x44() {
    let (w, h) = CARDS_WIDE;
    assert_snapshot!(cards_frame_snapshot(&mut contacts_fixture(), w, h));
}

#[test]
pub fn golden_cards_contacts_80x24() {
    let (w, h) = CARDS_NARROW;
    assert_snapshot!(cards_frame_snapshot(&mut contacts_fixture(), w, h));
}

#[test]
pub fn golden_cards_help_160x44() {
    let (w, h) = CARDS_WIDE;
    assert_snapshot!(cards_frame_snapshot(&mut help_overlay_app(), w, h));
}

#[test]
pub fn golden_cards_help_80x24() {
    let (w, h) = CARDS_NARROW;
    assert_snapshot!(cards_frame_snapshot(&mut help_overlay_app(), w, h));
}

/// The oracle is only worth anything if it is reproducible: two renders of the
/// same fixture must be byte-identical. This catches a `now()` or a hash-order
/// dependency creeping into a renderer without waiting for a snapshot review
/// to notice.
#[test]
pub fn frames_are_reproducible() {
    for build in [
        mail_fixture as fn() -> App,
        calendar_fixture as fn() -> App,
        contacts_fixture as fn() -> App,
        drafts_fixture as fn() -> App,
        conversation_app as fn() -> App,
        calendar_week_app as fn() -> App,
    ] {
        let first = frame_snapshot(&mut build(), WIDTH, HEIGHT);
        let second = frame_snapshot(&mut build(), WIDTH, HEIGHT);
        assert_eq!(first, second, "frame render is not deterministic");
    }
}

/// Guards the legend itself. A tag table that silently stopped tagging would
/// make every future frame diff look clean, so pin the three states the
/// legend exists for.
#[test]
pub fn legend_tags_the_states_it_claims_to() {
    pin_theme();
    let theme = theme::active();
    assert_eq!(cell_tags(ratatui::style::Style::default()), "");
    assert_eq!(
        cell_tags(
            ratatui::style::Style::default()
                .fg(theme.text)
                .add_modifier(Modifier::BOLD)
        ),
        "bold"
    );
    assert_eq!(
        cell_tags(
            ratatui::style::Style::default()
                .bg(theme.surface)
                .fg(theme.selection)
        ),
        "bg:surface+fg:selection"
    );
    assert_eq!(
        cell_tags(ratatui::style::Style::default().bg(theme.selection)),
        "bg:selection"
    );
    // A colour the legend has no opinion about stays untagged.
    assert_eq!(
        cell_tags(ratatui::style::Style::default().fg(Color::Rgb(1, 2, 3))),
        ""
    );
}

/// Guards the chrome legend on a buffer built by hand. Row 0 is a pane top
/// with a title: its box glyphs and every title cell between the corner and
/// the rule are chrome, the title text in its own colour, the space after the
/// last box glyph is not. Row 1 is a body line: the text between two
/// vertical bars is content, a colour no slot names prints as hex, and a reset
/// background prints nothing. The border colour is also `text_faint`'s and the
/// focused one also `unread`'s and `info`'s: the chrome slot names them.
#[test]
pub fn chrome_runs_name_border_and_title_colours_by_slot() {
    use ratatui::layout::Rect;
    use ratatui::style::Style;

    pin_theme();
    let theme = theme::active();
    let mut buffer = Buffer::empty(Rect::new(0, 0, 8, 2));
    let frame = Style::default().fg(theme.border).bg(theme.panel_bg);
    let title = Style::default().fg(theme.text).bg(theme.panel_bg);
    for (x, symbol, style) in [
        (0, "╭", frame),
        (1, " ", frame),
        (2, "A", title),
        (3, "b", title),
        (4, " ", frame),
        (5, "─", frame),
        (6, "╮", frame),
        (7, " ", frame),
    ] {
        buffer[(x, 0)].set_symbol(symbol).set_style(style);
    }
    let bar = Style::default().fg(theme.border_focused);
    let text = Style::default().fg(theme.text);
    for (x, symbol, style) in [
        (0, "│", bar),
        (1, "a", text),
        (2, "b", text),
        (3, "│", bar),
        (4, "─", Style::default().fg(Color::Rgb(1, 2, 3))),
    ] {
        buffer[(x, 1)].set_symbol(symbol).set_style(style);
    }

    assert_eq!(
        chrome_runs(&buffer),
        "00 |fg:border+bg:panel_bg@0..2 fg:text+bg:panel_bg@2..4 fg:border+bg:panel_bg@4..7\n\
         01 |fg:border_focused@0..1 fg:border_focused@3..4 fg:#010203@4..5"
    );
}
