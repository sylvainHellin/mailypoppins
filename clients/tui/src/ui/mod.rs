mod activity;
mod availability;
mod calendar;
mod compose;
mod contacts;
/// Pre-rewrite golden-frame capture (#0049 unit 0a); tests only.
///
/// `pub(crate)`, because the daemon-backed half of the suite lives in the root
/// crate's own tests since #0126 (P5-U10e) and builds its frames from this
/// module's fixtures: one fixture, two families, no drift.
#[cfg(any(test, feature = "test-support"))]
pub mod golden_frames;
mod headers;
mod list;
#[cfg(test)]
mod list_window_tests;
mod mini_month;
#[cfg(test)]
mod overlay_tests;
mod overlays;
pub mod preview;
mod reminders;
mod search;
mod sidebar;
mod status;
mod topline;
mod util;
#[cfg(test)]
mod website_screenshot;
mod widgets;

use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::Style;
use ratatui::widgets::Block;
use ratatui::Frame;

use super::app::{width_tier, App, Overlay, Tier, View};
use super::theme::{self, Theme};

/// Paint the whole terminal in the theme's ground: the canvas the cards
/// are drawn on, inside them and in the gaps between them (PERSO-429). The
/// `terminal` theme's ground is `Color::Reset`, so it paints nothing and the
/// terminal's own background shows through.
fn paint_canvas(frame: &mut Frame, theme: &Theme) {
    let area = frame.area();
    frame.render_widget(Block::default().style(Style::default().bg(theme.bg)), area);
}

/// The stacked regions of the herdr-style left column.
struct LeftColumn {
    sidebar: ratatui::layout::Rect,
    /// Email list (Mail view) or content host (non-Mail, narrow tier).
    middle: ratatui::layout::Rect,
    /// Activity-log panel, present only when toggled on in the Mail view.
    activity: Option<ratatui::layout::Rect>,
}

/// The Activity card's height: four lines of log inside its frame and
/// padding.
const ACTIVITY_HEIGHT: u16 = 8;

/// Mailbox rows a capped sidebar still shows, whatever the terminal height.
const SIDEBAR_MIN_MAILBOX_ROWS: u16 = 3;

/// Height of the mailbox sidebar, and of the headers pane sized from it.
///
/// The sidebar wants a row per mailbox plus its frame and padding, a blank row
/// and the alert block (a rejected login or a failed sync), but it is capped at a third of `available` so
/// that an account with many folders does not squeeze the email list below it
/// to a handful of rows. The sidebar scrolls to keep the open mailbox on
/// screen (#0141), so the cap hides nothing for good; the floor keeps a few
/// mailbox rows above the failure block on a short terminal.
fn sidebar_height(app: &App, available: u16) -> u16 {
    // Two frame rows and two padding rows.
    let fixed = 4 + sidebar::alert_rows(app);
    let wanted = app.mailboxes.len() as u16 + 1 + fixed;
    let cap = (available / 3).max(fixed + SIDEBAR_MIN_MAILBOX_ROWS);
    wanted.min(cap)
}

/// Split the Mail view's left column into sidebar / message list / optional
/// activity log (toggled by `!`). The list takes every row the other two
/// leave.
fn split_left_column(app: &App, area: ratatui::layout::Rect, sidebar_height: u16) -> LeftColumn {
    let mut constraints = vec![Constraint::Length(sidebar_height), Constraint::Min(0)];
    if app.show_activity_log {
        constraints.push(Constraint::Length(ACTIVITY_HEIGHT));
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .spacing(1)
        .split(area);

    LeftColumn {
        sidebar: rows[0],
        middle: rows[1],
        activity: rows.get(2).copied(),
    }
}

/// The sidebar column's width in the three-column layout of the wide tier
/// (`Tier::Wide`, from 150 columns).
const WIDE_SIDEBAR_WIDTH: u16 = 24;

/// The reader card's width in the three-column layout: 76 cells of text
/// inside its frame and padding, so a line a sender wrapped at 72 to 76
/// characters stands unbroken (decision-log, 2026-12-10). The list takes
/// what the sidebar and the reader leave: 54 cells at 160 columns, 44 at
/// 150, and every column past 160.
const WIDE_READER_WIDTH: u16 = 80;

/// The cards of the three-column Mail view.
struct ThreeColumns {
    sidebar: ratatui::layout::Rect,
    /// The Activity card at the foot of the sidebar column, when toggled on.
    activity: Option<ratatui::layout::Rect>,
    list: ratatui::layout::Rect,
    reader: ratatui::layout::Rect,
}

/// Split the content area into the sidebar column, the list and the reader,
/// one canvas cell apart (cards-08). The sidebar card takes its column's
/// height, or all of it the Activity card leaves at the foot.
fn three_columns(app: &App, area: ratatui::layout::Rect) -> ThreeColumns {
    let columns = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(WIDE_SIDEBAR_WIDTH),
            Constraint::Min(0),
            Constraint::Length(WIDE_READER_WIDTH),
        ])
        .spacing(1)
        .split(area);
    let (sidebar, activity) = if app.show_activity_log {
        // Half the column: at 24 cells a refusal naming a draft's line
        // wraps over eight rows or more, and the card shows an entry whole
        // (PERSO-359); the sidebar scrolls to its open mailbox (#0141).
        let height = (columns[0].height / 2).max(ACTIVITY_HEIGHT);
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(0), Constraint::Length(height)])
            .spacing(1)
            .split(columns[0]);
        (rows[0], Some(rows[1]))
    } else {
        (columns[0], None)
    };
    ThreeColumns {
        sidebar,
        activity,
        list: columns[1],
        reader: columns[2],
    }
}

/// How many rows of the email list the last frame drawn on this thread
/// built: at most the rows the pane shows, whatever the length of the list.
pub fn list_rows_built() -> usize {
    list::rows_built()
}

/// Bring the preview's memos up to date, the step before a frame.
///
/// The preview body is not carried by the list entry; it is read for the
/// selected message only (#0038 scope item 5). Its read is sent here and
/// lands on a later step, so neither this nor the draw waits on a body, and
/// an answer for a row the cursor has left is dropped (T1). An unchanged
/// selection costs a key comparison. The note, the invite behind the event
/// card (#0038 scope item 6) and the attachments behind the chips are
/// memoised beside it; the invite and the attachments cost nothing for a
/// message without them.
pub fn prepare(app: &mut App) {
    app.take_preview_answers();
    app.refresh_preview_body();
    app.refresh_thread_position();
    app.refresh_preview_note();
    app.refresh_preview_invite();
    app.refresh_preview_attachments();
}

/// Render the entire UI from the current app state. It reads nothing from
/// the daemon: [`prepare`] is the step before it that does. The drawn frame
/// is then brought down to the terminal's colour depth (PERSO-429), which
/// at true colour leaves it as it is.
pub fn view(app: &mut App, frame: &mut Frame) {
    draw_view(app, frame);
    theme::active().depth.finish(frame.buffer_mut());
}

/// Everything [`view`] draws, before the depth pass.
fn draw_view(app: &mut App, frame: &mut Frame) {
    // The canvas goes down first; the cards draw no ground of their own.
    // The width tiers below are `width_tier(app.terminal_width)`, the
    // frame's width, which the key handler reads too, so a key that moves
    // the focus to a card the tier does not draw zooms it in.
    paint_canvas(frame, theme::active());
    let area = frame.area();

    // Top: the view pills and the account (PERSO-429), then a gap row.
    // Bottom row: the pill status line (#0032), one line without a box,
    // under a gap row of its own. The former status bar is gone: its outbox
    // and sync badges were sticky by construction (a `failed` outbox row
    // only leaves on an explicit retry/discard) and the activity log
    // already carries the same events as they happen.
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(topline::TOP_LINE_HEIGHT),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(status::HINT_BAR_HEIGHT),
        ])
        .split(area);

    let top_area = outer[0];
    let main_area = outer[1];
    let hint_area = outer[3];
    topline::render_top_line(app, frame, top_area);

    // Pane zoom (#TKT-0044): one pane owns the whole content area, the other
    // panes step aside, and the hint bar stays put: a zoom must not cost the
    // user the row that says how to leave it. Every
    // width tier collapses to the same single pane, so the narrow tier gets
    // zoom for free.
    if let Some(pane) = app.zoomed_pane() {
        render_zoomed_pane(app, frame, main_area, pane);
        render_status_line_and_overlays(app, frame, hint_area, area);
        return;
    }

    let tier = width_tier(app.terminal_width);
    if tier == Tier::Wide && app.view == View::Mail {
        let wide = three_columns(app, main_area);
        sidebar::render_sidebar(app, frame, wide.sidebar);
        if let Some(activity) = wide.activity {
            let drawn = sidebar::render_activity_log(app, frame, activity);
            app.mark_activity_drawn(drawn);
        }
        list::render_email_list(app, frame, wide.list);
        preview::render_reader(app, frame, wide.reader);
    } else if tier == Tier::Narrow && app.view == View::Mail {
        // One card across the screen (figure cards-05): the focused pane,
        // the list until the reader takes the keyboard, which zooms it in
        // (`width_tier` in the key handler). The sidebar stands aside until
        // `m` focuses it, and the Activity card, as under a zoom.
        let pane = app.zoom_target().unwrap_or(super::app::Focus::List);
        render_zoomed_pane(app, frame, main_area, pane);
    } else if tier != Tier::Narrow {
        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(35), Constraint::Percentage(65)])
            .spacing(1)
            .split(main_area);

        let left_col = columns[0];
        let right_col = columns[1];

        if app.view == View::Mail {
            // Frame and padding rows, one per mailbox, one spare, plus whatever the
            // #0071 sync-failure block needs when there is a failure to show,
            // capped so the email list keeps most of the column.
            let sidebar_height = sidebar_height(app, left_col.height);
            let left = split_left_column(app, left_col, sidebar_height);

            sidebar::render_sidebar(app, frame, left.sidebar);
            list::render_email_list(app, frame, left.middle);
            if let Some(activity) = left.activity {
                let drawn = sidebar::render_activity_log(app, frame, activity);
                app.mark_activity_drawn(drawn);
            }

            // One reader card fills the right column (PERSO-429): the
            // header section on top, the body under its rule.
            preview::render_reader(app, frame, right_col);
        } else {
            // Off Mail the mailbox sidebar carries nothing the view can act on,
            // and it used to sit above a blank left-middle slot (#TKT-0048).
            // Give the whole left column to the view's list and the right
            // column to its detail pane, mirroring the Mail list + preview
            // split.
            if app.view == View::Contacts {
                contacts::render_contacts_split(app, frame, left_col, right_col);
            } else {
                calendar::render_calendar_split(app, frame, left_col, right_col);
            }
        }
    } else if app.view == View::Contacts {
        // Off Mail on the narrow tier: the mailbox sidebar is Mail-only
        // chrome, so the active view's content fills the frame (#TKT-0048).
        // `render_contacts` / `render_calendar` split themselves into list +
        // detail when the single area is wide enough, and show the list
        // alone otherwise.
        contacts::render_contacts(app, frame, main_area);
    } else {
        calendar::render_calendar(app, frame, main_area);
    }

    render_status_line_and_overlays(app, frame, hint_area, area);
}

/// The status line, then the overlays over the frame. The activity log's
/// entry the line said as its message counts as seen from this frame on
/// (PERSO-429), unless an overlay drew over the line: a panel's cleared
/// margin takes the bottom row of a short terminal.
fn render_status_line_and_overlays(
    app: &mut App,
    frame: &mut Frame,
    hint_area: ratatui::layout::Rect,
    area: ratatui::layout::Rect,
) {
    let said = status::render_hint_bar(app, frame, hint_area)
        .map(|at| (at, row_symbols(frame, hint_area)));
    render_overlays(app, frame, area);
    if let Some((at, line)) = said {
        if row_symbols(frame, hint_area) == line {
            app.mark_status_seen(at);
        }
    }
}

/// The characters drawn in the first row of `area`, styles left out: a
/// dimmed backdrop still shows them.
fn row_symbols(frame: &mut Frame, area: ratatui::layout::Rect) -> String {
    let buffer = frame.buffer_mut();
    (area.x..area.right())
        .map(|x| buffer[(x, area.y)].symbol())
        .collect()
}

/// Draw one pane over the whole content area (#TKT-0044).
///
/// The panes keep their own renderers and their own borders, so a zoomed pane
/// is the pane the user already knows, wider: nothing about the content is
/// special-cased for the zoom, which is what keeps the two layouts from
/// drifting apart.
fn render_zoomed_pane(
    app: &mut App,
    frame: &mut Frame,
    area: ratatui::layout::Rect,
    pane: super::app::Focus,
) {
    use super::app::Focus;
    match pane {
        Focus::Sidebar => {
            sidebar::render_sidebar(app, frame, area);
            list::render_note_prompt_over(app, frame, area);
        }
        Focus::Headers | Focus::Preview => {
            preview::render_reader(app, frame, area);
            list::render_note_prompt_over(app, frame, area);
        }
        // `Focus::Search` is folded into `List` by `App::zoom_target`, and
        // `ComposeWizard` never zooms; both are unreachable here.
        Focus::List | Focus::Search | Focus::ComposeWizard => {
            list::render_email_list(app, frame, area)
        }
    }
}

/// The single-overlay dispatch, shared by the split and zoomed layouts.
fn render_overlays(app: &mut App, frame: &mut Frame, area: ratatui::layout::Rect) {
    // Exactly one overlay at a time by construction (#0032): a single match
    // on `app.overlay` replaces the former if-cascade of independent overlay
    // flags. Dim the whole frame first so the modal visually floats above the
    // recessed main view; the command palette and the help overlay keep the
    // status line live for their own keys (figure cards-04), so their
    // backdrop stops above it.
    let own_keys = matches!(app.overlay, Overlay::Palette(_) | Overlay::Help);
    if app.overlay.is_active() {
        let backdrop = if own_keys {
            ratatui::layout::Rect {
                height: area.height.saturating_sub(status::HINT_BAR_HEIGHT),
                ..area
            }
        } else {
            area
        };
        widgets::dim_background(frame, backdrop);
    }
    // The palette and the help overlay sit between the top line and the
    // status line: their cleared margin may take the gap rows, never the
    // view pills or the status line.
    let body = overlay_body(area);
    // The `Help`/`Activity`/`Search`/`Compose`/`EventCard` renderers take
    // `&mut App` (they clamp scroll offsets against the computed viewport), so
    // they can't run while holding an immutable borrow of `app.overlay`.
    // Dispatch those via a discriminant check; the payload-carrying overlays
    // render by ref.
    match &app.overlay {
        Overlay::None
        | Overlay::Help
        | Overlay::Activity
        | Overlay::Search
        | Overlay::Compose(_)
        | Overlay::EventCard(_) => {}
        Overlay::Confirm(dialog) => overlays::render_confirm_dialog(dialog, frame, area),
        Overlay::Attachment(picker) => overlays::render_attachment_picker(picker, frame, area),
        Overlay::Account(picker) => {
            overlays::render_account_picker(picker, &app.accounts, app.active_account, frame, area)
        }
        Overlay::Dir(picker) => overlays::render_dir_picker(picker, frame, area),
        Overlay::Mailbox(picker) => overlays::render_mailbox_picker(picker, frame, area),
        Overlay::Signatures(overlay) => overlays::render_signatures_overlay(overlay, frame, area),
        Overlay::BlockSender(chooser) => overlays::render_block_chooser(chooser, frame, area),
        Overlay::BlockedSenders(overlay) => overlays::render_blocked_senders(overlay, frame, area),
        Overlay::Notes(overlay) => overlays::render_notes(overlay, frame, area),
        Overlay::Rsvp(overlay) => overlays::render_rsvp_overlay(overlay, frame, area),
        Overlay::EventForm(form) => {
            overlays::render_event_form(form, &app.calendar_view.availability, frame, area)
        }
        Overlay::EventRemove(overlay) => overlays::render_event_remove(overlay, frame, area),
        Overlay::EventScope(chooser) => overlays::render_event_scope(chooser, frame, area),
        Overlay::Calendars(overlay) => calendar::render_calendars_overlay(overlay, frame, area),
        Overlay::Reminders(overlay) => {
            reminders::render_reminders_overlay(app, overlay, frame, area)
        }
        Overlay::Thread(overlay) => overlays::render_thread_overlay(overlay, frame, area),
        Overlay::Palette(palette) => overlays::render_command_palette(palette, frame, body),
        Overlay::Error(error) => overlays::render_persistent_error(error, frame, area),
    }
    if matches!(app.overlay, Overlay::Help) {
        overlays::render_help_overlay(app, frame, body);
    } else if matches!(app.overlay, Overlay::Activity) {
        activity::render_activity_overlay(app, frame, area);
        app.mark_activity_seen();
    } else if matches!(app.overlay, Overlay::Search) {
        search::render_search_overlay(app, frame, area);
    } else if matches!(app.overlay, Overlay::Compose(_)) {
        compose::render_compose_wizard(app, frame, area);
    } else if matches!(app.overlay, Overlay::EventCard(_)) {
        calendar::render_event_card(app, frame, area);
    }

    // which-key popup (#0092): when a mnemonic family leader is pending and no
    // modal overlay owns the screen, float the pending family's continuations
    // (key + label) so the chord is discoverable while it is being typed. The
    // hint bar shows the same set inline; this is the larger, centred surface.
    if !app.overlay.is_active() && app.pending_prefix().is_some() {
        render_prefix_popup(app, frame, area);
    }
}

/// The rows of `area` an overlay panel and its cleared margin may take
/// without covering the top line's view pills or the status line: from the
/// gap row under the pills to the gap row above the status line.
fn overlay_body(area: ratatui::layout::Rect) -> ratatui::layout::Rect {
    let top = topline::TOP_LINE_HEIGHT.saturating_sub(1).min(area.height);
    ratatui::layout::Rect {
        y: area.y + top,
        height: area
            .height
            .saturating_sub(top)
            .saturating_sub(status::HINT_BAR_HEIGHT),
        ..area
    }
}

/// Draw the which-key popup for the pending family leader (#0092): a small
/// overlay panel anchored above the status line, centred, its keys in the
/// focus colour (PERSO-429).
fn render_prefix_popup(app: &App, frame: &mut Frame, area: ratatui::layout::Rect) {
    use ratatui::layout::Rect;
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::Paragraph;

    let Some(p) = app.pending_prefix() else {
        return;
    };
    let rows = app.prefix_popup_rows();
    if rows.is_empty() {
        return;
    }

    let theme = super::theme::active();
    let key_w = rows
        .iter()
        .map(|(k, _)| k.chars().count())
        .max()
        .unwrap_or(3)
        .max(3);
    let inner_w = rows
        .iter()
        .map(|(k, d)| key_w.max(k.chars().count()) + 2 + d.chars().count())
        .max()
        .unwrap_or(12);
    let title = App::prefix_family_name(p);

    let pad = 2 * widgets::PANEL_PAD_X;
    let width = (inner_w as u16 + pad)
        .max(title.chars().count() as u16 + 2 + pad)
        .min(area.width.saturating_sub(2));
    // The status line is the frame's last row, and the cleared margin takes
    // one more above it.
    let height = (rows.len() as u16 + 2).min(area.height.saturating_sub(3));
    let popup = Rect::new(
        area.x + (area.width.saturating_sub(width)) / 2,
        area.bottom().saturating_sub(2 + height),
        width,
        height,
    );
    let Some(inner) = widgets::render_panel_shell(frame, popup, Some(title)) else {
        return;
    };

    let lines: Vec<Line> = rows
        .iter()
        .map(|(keys, desc)| {
            Line::from(vec![
                Span::styled(
                    format!("{keys:<key_w$}"),
                    Style::default()
                        .fg(theme.border_focused)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("  {desc}"), Style::default().fg(theme.text)),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    //! The canvas the cards are drawn on, the gaps between them, and the
    //! rows the layout gives the hint bar and each card.

    use ratatui::backend::TestBackend;
    use ratatui::buffer::{Buffer, Cell};
    use ratatui::Terminal;

    use super::golden_frames::{self as gf, render_buffer};
    use super::paint_canvas;
    use crate::app::App;
    use crate::theme::{self, Theme};

    fn row_text(buffer: &Buffer, y: u16) -> String {
        (0..buffer.area().width)
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    }

    /// A painted theme grounds every cell in its `bg`; the terminal theme
    /// paints nothing, so the terminal's own background shows.
    #[test]
    fn the_canvas_is_the_themes_ground_and_the_terminal_theme_paints_none() {
        for (theme, painted) in [(Theme::mailypoppins(), true), (Theme::terminal(), false)] {
            let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();
            terminal.draw(|frame| paint_canvas(frame, &theme)).unwrap();
            let buffer = terminal.backend().buffer();
            for y in 0..6 {
                for x in 0..20 {
                    if painted {
                        assert_eq!(buffer[(x, y)].bg, theme.bg, "ground at ({x},{y})");
                    } else {
                        assert_eq!(buffer[(x, y)], Cell::default(), "nothing at ({x},{y})");
                    }
                }
            }
        }
    }

    /// The row the cards start on: under the top line and its gap row.
    const CARDS_TOP: u16 = super::topline::TOP_LINE_HEIGHT;

    /// The top border of every card on the screen, one string per card row.
    fn card_title_rows(buffer: &Buffer) -> Vec<String> {
        (0..buffer.area().height)
            .map(|y| row_text(buffer, y))
            .filter(|row| row.contains('╭'))
            .collect()
    }

    /// Every card names itself in lower case, as the cards design does and
    /// as `message`, `agenda` and `calendars` already do (PERSO-429): the
    /// sidebar of one account is `mailboxes`, then the `activity` card, and
    /// the calendar's event card and event strip are `event`.
    #[test]
    fn the_cards_name_themselves_in_lower_case() {
        let (w, h) = gf::CARDS_WIDE;
        let mut mail = gf::mail_fixture();
        mail.show_activity_log = true;
        let mail = card_title_rows(&render_buffer(&mut mail, w, h)).join("\n");
        assert!(mail.contains(" mailboxes "), "{mail}");
        assert!(mail.contains(" activity "), "{mail}");
        assert!(
            !mail.contains("Mail") && !mail.contains("Activity"),
            "{mail}"
        );

        let (nw, nh) = gf::CARDS_NARROW;
        for (mut app, w, h) in [
            (gf::calendar_fixture(), gf::WIDTH, gf::HEIGHT),
            (gf::calendar_week_app(), nw, nh),
        ] {
            let rows = card_title_rows(&render_buffer(&mut app, w, h)).join("\n");
            assert!(rows.contains(" event "), "{w}: {rows}");
            assert!(!rows.contains("Event"), "{w}: {rows}");
        }
    }

    /// The cards start at the terminal's left edge, under the top line and
    /// its gap row, with no frame around the whole screen, and stand one
    /// cell apart, the gap on the canvas.
    #[test]
    fn the_cards_stand_one_cell_apart_on_the_canvas() {
        let mut app = gf::mail_fixture();
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let ground = theme::active().bg;
        let y = CARDS_TOP;
        assert_eq!(buffer[(0, y)].symbol(), "╭", "the sidebar card's corner");
        assert!(row_text(&buffer, y).contains(" mailboxes "));
        let left_edge = (1..gf::WIDTH)
            .find(|&x| buffer[(x, y)].symbol() == "╮")
            .expect("the sidebar card's right corner");
        let gap = &buffer[(left_edge + 1, y)];
        assert_eq!(gap.symbol(), " ", "a gap column between the columns");
        assert_eq!(gap.bg, ground, "the gap is canvas");
        assert_eq!(buffer[(left_edge + 2, y)].symbol(), "╭", "the headers card");
        // Under the sidebar, a gap row, then the list card.
        let bottom = (y + 1..gf::HEIGHT)
            .find(|&y| buffer[(0, y)].symbol() == "╰")
            .expect("the sidebar card's bottom corner");
        assert_eq!(buffer[(0, bottom + 1)].symbol(), " ", "a gap row");
        assert_eq!(buffer[(0, bottom + 1)].bg, ground);
        assert_eq!(buffer[(0, bottom + 2)].symbol(), "╭", "the list card");
        assert_eq!(buffer[(gf::WIDTH - 1, gf::HEIGHT - 3)].symbol(), "╯");
    }

    type Fixture = fn() -> App;

    /// Every view, the zoom included, with the badge its hint bar starts on.
    const VIEWS: [(&str, Fixture, &str); 4] = [
        ("mail", gf::mail_fixture, " MAIL "),
        ("zoom", gf::mail_view_zoomed_preview_app, " BODY ZOOM "),
        ("contacts", gf::contacts_fixture, " CONTACTS "),
        ("calendar", gf::calendar_fixture, " CALENDAR "),
    ];

    /// The golden size and one terminal of each width tier.
    const SIZES: [(u16, u16); 4] = [(gf::WIDTH, gf::HEIGHT), (80, 24), (79, 24), (39, 16)];

    /// The hint bar is one line without a box, the last row of the screen,
    /// in every view and width tier (PERSO-361); a card closes one gap row
    /// above it.
    #[test]
    fn the_hint_bar_is_one_unboxed_line_at_the_bottom_of_the_screen() {
        for (width, height) in SIZES {
            for (name, fixture, badge) in VIEWS {
                let what = format!("{name} at {width}x{height}");
                let mut app = fixture();
                let buffer = render_buffer(&mut app, width, height);
                let bar = row_text(&buffer, height - 1);
                assert!(bar.contains(badge), "{what}: the badge: {bar}");
                assert!(
                    !bar.contains(['│', '─', '╭', '╮', '╰', '╯']),
                    "{what}: a box around the hints: {bar}"
                );
                assert_eq!(
                    row_text(&buffer, height - 2).trim(),
                    "",
                    "{what}: the gap row"
                );
                assert_eq!(
                    buffer[(0, height - 3)].symbol(),
                    "╰",
                    "{what}: a card closes over the gap row"
                );
            }
        }
    }

    /// No view draws a View box (PERSO-361): the hint bar's badge names the
    /// view the user is in.
    #[test]
    fn no_view_draws_a_view_box() {
        for (width, height) in SIZES {
            for (name, fixture, _) in VIEWS {
                let mut app = fixture();
                let buffer = render_buffer(&mut app, width, height);
                for y in 0..height {
                    let row = row_text(&buffer, y);
                    assert!(!row.contains("╭ View"), "{name} at {width}x{height}: {row}");
                }
            }
        }
    }

    /// The rows the View box and the hint bar's box held are the message
    /// list's: with the activity log closed, the list card runs from under
    /// the sidebar down to the gap row over the hint bar.
    #[test]
    fn the_message_list_runs_down_to_the_hint_bar() {
        let mut app = gf::mail_fixture();
        app.show_activity_log = false;
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let top = (0..gf::HEIGHT)
            .find(|&y| {
                let row = row_text(&buffer, y);
                row.starts_with('╭') && row.contains(" Inbox ")
            })
            .expect("the list card's title row");
        for y in top + 1..gf::HEIGHT - 3 {
            assert_eq!(buffer[(0, y)].symbol(), "│", "row {y} is the list's");
        }
        assert_eq!(buffer[(0, gf::HEIGHT - 3)].symbol(), "╰");
    }

    /// The week grid's one-line Event strip, which stood beside the View
    /// box, spans the screen under the grid, one gap row below it.
    #[test]
    fn the_week_grids_event_strip_spans_the_screen() {
        let mut app = gf::calendar_fixture();
        app.calendar_view.layout = crate::app::CalendarLayout::Week;
        app.recompute_calendar_entries(None);
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let top = row_text(&buffer, gf::HEIGHT - 5);
        assert!(top.starts_with("╭ event "), "the strip's title: {top}");
        assert_eq!(buffer[(gf::WIDTH - 1, gf::HEIGHT - 5)].symbol(), "╮");
        let line = row_text(&buffer, gf::HEIGHT - 4);
        assert!(line.contains("Enter for the card"), "{line}");
        assert_eq!(buffer[(0, gf::HEIGHT - 6)].symbol(), " ", "the gap row");
        assert_eq!(buffer[(0, gf::HEIGHT - 7)].symbol(), "╰", "the grid closes");
    }

    /// One function names the tier of a width, for the layout and the keys
    /// alike: wide from 150 columns, medium from 100, narrow below.
    #[test]
    fn the_width_tiers_break_at_100_and_150_columns() {
        use crate::app::{width_tier, Tier};
        for (width, tier) in [
            (0, Tier::Narrow),
            (80, Tier::Narrow),
            (99, Tier::Narrow),
            (100, Tier::Medium),
            (149, Tier::Medium),
            (150, Tier::Wide),
            (160, Tier::Wide),
        ] {
            assert_eq!(width_tier(width), tier, "{width}");
        }
    }

    /// The width tiers stay keyed on the terminal's own width: 100 columns
    /// keep the split with the reader, and 99 show one card, the list card
    /// across the whole width, as on the narrow figure (cards-05), with no
    /// sidebar and no activity card.
    #[test]
    fn the_width_tiers_hold_at_100_columns() {
        let mut app = gf::mail_fixture();
        let medium = render_buffer(&mut app, 100, 24);
        let medium_text: String = (0..24).map(|y| row_text(&medium, y)).collect();
        assert!(medium_text.contains(" message "), "100 columns: the reader");

        for (w, h) in [(99, 24), (80, 24), (39, 16)] {
            let mut app = gf::mail_fixture();
            let buffer = render_buffer(&mut app, w, h);
            let text: String = (0..h).map(|y| row_text(&buffer, y)).collect();
            assert!(!text.contains(" message "), "{w}: no reader");
            assert!(!text.contains("mailboxes"), "{w}: no sidebar");
            assert!(!text.contains("activity"), "{w}: no activity card");
            assert!(text.contains("Inbox"), "{w}: the list card");
            assert_eq!(
                corners(&buffer, CARDS_TOP),
                [(0, "left"), (w - 1, "right")],
                "{w}: one card across the width"
            );
            assert_eq!(buffer[(0, h - 3)].symbol(), "╰", "{w}: down to the gap row");
        }
    }

    /// A narrow screen draws the focused pane alone, so the focus never
    /// rests on a card the user cannot see: the reader when it has the
    /// keyboard, the list otherwise.
    #[test]
    fn a_narrow_screen_draws_the_focused_pane() {
        let (w, h) = gf::CARDS_NARROW;
        let mut app = gf::mail_view_reader_focus_app();
        let buffer = render_buffer(&mut app, w, h);
        let top = row_text(&buffer, CARDS_TOP);
        assert!(top.contains("message"), "{top}");
        assert_eq!(corners(&buffer, CARDS_TOP), [(0, "left"), (w - 1, "right")]);
    }

    /// The x of every top-left and top-right card corner on row `y`.
    fn corners(buffer: &Buffer, y: u16) -> Vec<(u16, &str)> {
        (0..buffer.area().width)
            .filter_map(|x| {
                let symbol = buffer[(x, y)].symbol();
                matches!(symbol, "╭" | "╮").then_some((x, symbol))
            })
            .map(|(x, s)| (x, if s == "╭" { "left" } else { "right" }))
            .collect()
    }

    /// At 160 columns the Mail view stands its three cards side by side,
    /// sidebar 24, list 54 and reader 80 cells, one canvas cell apart
    /// (decision-log, reader width). The reader keeps its 80 cells at every
    /// wide width and the list takes what is left: 44 cells at 150.
    #[test]
    fn the_wide_mail_view_is_three_cards_of_24_54_and_80() {
        for (w, list_right) in [(160, 78), (150, 68), (190, 108)] {
            let h = gf::CARDS_WIDE.1;
            let mut app = gf::mail_fixture();
            app.show_activity_log = false;
            let buffer = render_buffer(&mut app, w, h);
            assert_eq!(
                corners(&buffer, CARDS_TOP),
                [
                    (0, "left"),
                    (23, "right"),
                    (25, "left"),
                    (list_right, "right"),
                    (list_right + 2, "left"),
                    (w - 1, "right")
                ],
                "{w}: {}",
                row_text(&buffer, CARDS_TOP)
            );
            assert_eq!(w - (list_right + 2), 80, "{w}: the reader is 80 wide");
            let top = row_text(&buffer, CARDS_TOP);
            assert!(top[..top.find('╮').unwrap()].contains("mailboxes"), "{top}");
            assert!(top.contains("Inbox"), "{top}");
            // Each card runs down to the gap row over the status line.
            for x in [0, 25, list_right + 2] {
                assert_eq!(
                    buffer[(x, h - 3)].symbol(),
                    "╰",
                    "{w}: the card at {x} closes"
                );
            }
        }
    }

    /// The wide reader holds 76 cells of text, so a line its sender wrapped
    /// at 76 characters stands on one row, unbroken.
    #[test]
    fn the_wide_reader_shows_a_76_character_line_unbroken() {
        let line = "The figures are also on the shared ledger page, with the nursery line apart.";
        assert_eq!(line.chars().count(), 76);
        let (w, h) = gf::CARDS_WIDE;
        let mut app = gf::mail_fixture();
        app.list_index = 1;
        app.prime_preview_body(format!("Dear Mary,\n\n{line}\n\nGeorge\n"));
        let buffer = render_buffer(&mut app, w, h);
        let rows: Vec<String> = (0..h).map(|y| row_text(&buffer, y)).collect();
        assert!(
            rows.iter().any(|row| row.contains(line)),
            "the line is broken:\n{}",
            rows.join("\n")
        );
    }

    /// In the wide layout the activity card takes the lower half of the
    /// sidebar column, under the sidebar card, and the list keeps the full
    /// height.
    #[test]
    fn the_wide_activity_card_closes_the_sidebar_column() {
        let (w, h) = gf::CARDS_WIDE;
        let mut app = gf::mail_fixture();
        app.show_activity_log = true;
        let buffer = render_buffer(&mut app, w, h);
        let title = (CARDS_TOP..h)
            .find(|&y| buffer[(0, y)].symbol() == "╭" && row_text(&buffer, y).contains("activity"))
            .expect("the activity card");
        // The content area runs from row 2 to row h - 3: half its rows.
        let column = h - 4;
        assert_eq!(
            title,
            h - 3 - (column / 2 - 1),
            "half the column, closing on the gap row"
        );
        let left: String = row_text(&buffer, title).chars().take(24).collect();
        assert!(left.contains("activity"), "in the sidebar column: {left}");
        assert_eq!(
            buffer[(0, title - 2)].symbol(),
            "╰",
            "the sidebar card above"
        );
        assert_eq!(buffer[(25, CARDS_TOP)].symbol(), "╭", "the list card");
        assert_eq!(buffer[(25, h - 3)].symbol(), "╰", "the list runs down");
    }

    /// A zoom at the wide size still gives the one pane the whole content
    /// area: the reader card spans the screen.
    #[test]
    fn a_zoom_at_the_wide_size_spans_the_screen() {
        let (w, h) = gf::CARDS_WIDE;
        let mut app = gf::mail_view_zoomed_preview_app();
        let buffer = render_buffer(&mut app, w, h);
        assert_eq!(corners(&buffer, CARDS_TOP), [(0, "left"), (w - 1, "right")]);
        assert_eq!(buffer[(0, h - 3)].symbol(), "╰");
    }

    /// Under 150 columns the Mail view keeps the two columns it had: the
    /// sidebar card above the list card on the left, the reader on the
    /// right, the left column 35 % of the width.
    #[test]
    fn under_150_columns_the_mail_view_keeps_two_columns() {
        for (w, h) in [(149, 44), (120, 40)] {
            let mut app = gf::mail_fixture();
            app.show_activity_log = false;
            let buffer = render_buffer(&mut app, w, h);
            let row = corners(&buffer, CARDS_TOP);
            assert_eq!(row.len(), 4, "two cards at {w}: {row:?}");
            assert_eq!(row[0], (0, "left"));
            let left = w * 35 / 100;
            assert!(
                row[1].0 + 1 >= left - 1 && row[1].0 < left + 1,
                "the left column is 35 % at {w}: {row:?}"
            );
            let list = (CARDS_TOP + 1..h)
                .find(|&y| buffer[(0, y)].symbol() == "╭")
                .expect("a card under the sidebar");
            assert!(
                row_text(&buffer, list).contains("Inbox"),
                "list under sidebar"
            );
        }
    }

    /// An account with many folders gets a sidebar of at most a third of the
    /// column, so the email list below it keeps the room (and the headers pane
    /// beside it stays aligned); an account with few keeps its natural height,
    /// a row per mailbox, a spare row, and the card's frame and padding.
    #[test]
    fn the_sidebar_is_capped_so_the_email_list_keeps_the_room() {
        let mut app = gf::mail_fixture();
        let natural = app.mailboxes.len() as u16 + 5;
        assert_eq!(super::sidebar_height(&app, 60), natural);

        app.mailboxes = (0..12)
            .map(|i| crate::app::MailboxInfo {
                label: format!("Folder{i:02}"),
                icon: "*",
                id: format!("f{i}"),
                kind: crate::app::MailboxKind::Extra,
                server_name: Some(format!("Folder{i:02}")),
            })
            .collect();
        app.mailbox_counts = vec![0; 12];
        assert_eq!(super::sidebar_height(&app, 30), 10, "a third of 30");
        assert_eq!(super::sidebar_height(&app, 90), 17, "uncapped when tall");
        assert_eq!(super::sidebar_height(&app, 9), 7, "floor of 3 mailboxes");
    }

    /// No terminal is too small to paint: down to a single cell the layout
    /// renders without a panic, with and without a modal.
    #[test]
    fn tiny_terminals_render_without_panicking() {
        for width in 1..=8 {
            for height in 1..=8 {
                let mut app = gf::mail_fixture();
                let _ = render_buffer(&mut app, width, height);
                let mut app = gf::help_overlay_app();
                let _ = render_buffer(&mut app, width, height);
            }
        }
        // At three cells wide and seven high the list card is whole between
        // the top line's two rows and the hint bar's.
        let mut app = gf::mail_fixture();
        let buffer = render_buffer(&mut app, 3, 7);
        assert_eq!(buffer[(0, CARDS_TOP)].symbol(), "╭");
        assert_eq!(buffer[(2, CARDS_TOP + 2)].symbol(), "╯");
    }
}
