use std::borrow::Cow;

use mp_core::sync_health::SyncHealth;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

use super::super::app::{
    hint_bindings, view_switch_bindings, App, KeyAction, KeyCtx, Overlay, View,
};
use super::super::{glyphs, theme};
use super::util::display_width;
use super::widgets;

/// Rows the status line occupies: one line without a box.
pub(super) const HINT_BAR_HEIGHT: u16 = 1;

/// The fewest cells between the last pill and the first hint.
const PILL_GAP: usize = 3;

/// The command palette's keys on the status line while it is open.
const PALETTE_HINTS: [(&str, &str); 3] = [
    ("\u{2191}/\u{2193}", "Move"),
    ("Enter", "Run"),
    ("Esc", "Close"),
];

/// A `keys` + label pair of the hint bar; a label is owned when it is not a
/// `KEYMAP` row's own (the event card's, PERSO-270).
type Hint = (&'static str, Cow<'static, str>);

/// One pill of the status line, and its rank: on a line too short for
/// every pill, the highest ranks give way first, the mode pill (rank 0)
/// never.
struct StatusPill {
    text: String,
    fill: Color,
    fg: Color,
    bold: bool,
    rank: u8,
}

impl StatusPill {
    /// The text in a pill drawn in `fill`, bold where the fill is loud.
    fn new(text: String, fill: Color, fg: Color, rank: u8) -> Self {
        let bold = fill != theme::active().soft;
        Self {
            text,
            fill,
            fg,
            bold,
            rank,
        }
    }

    /// Its cells, the two caps included.
    fn width(&self) -> usize {
        display_width(&self.text) + 2
    }
}

/// The status line of the cards design (PERSO-429; herdr's mode/hint bar,
/// #0032), on the last row: pills for the mode, the profile, the mailbox,
/// the position in the list, the sync state and the waiting reminders, then
/// the next valid keystrokes for the current context, right-aligned and
/// derived from `KEYMAP`. When a leader prefix is pending the hints are
/// that prefix's continuations, making the leader discoverable (Space ->
/// the `m/c/a` view switch; `g` -> `gm`, `gt`). The event card's keys
/// depend on its event, so they come from the card rather than `KEYMAP`
/// (PERSO-270), and the command palette shows its `PALETTE` badge and its
/// own keys (figure cards-04). Overlay contexts with their own inline chips
/// (confirm, pickers, compose, ...) show no hints (`key_context()` returns `None`),
/// and neither does a text input that holds the keyboard (the mail filter,
/// a prompt of the list, the contacts search). The line ends on the leader
/// that changes the view ([`view_hint`]), whose own list names the views.
pub(super) fn render_hint_bar(app: &App, frame: &mut Frame, area: Rect) {
    let t = theme::active();
    let bg = t.bg;
    // The panes' background, so the bottom of the screen does not read as a
    // foreign slab of colour.
    frame.render_widget(Block::default().style(Style::default().bg(bg)), area);
    // The line starts where a card's frame does, one cell in from the
    // screen's edge, and ends as far from the other side.
    let inner = Rect {
        x: area.x.saturating_add(1),
        width: area.width.saturating_sub(2),
        ..area
    };
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    // The profile the TUI runs on (PERSO-176), in every context, so the demo
    // profile cannot pass for the real mailbox while a dialog is open either.
    let profile = app
        .profile
        .as_ref()
        .map(|name| StatusPill::new(format!(" profile {name} "), t.warning, t.ink, 1));

    // The command palette's own line (figure cards-04): its badge, the
    // profile and its keys. Space types into the query there, so the view
    // keys are not offered.
    if matches!(app.overlay, Overlay::Palette(_)) {
        let mut spans: Vec<Span> =
            widgets::pill(" PALETTE ".to_string(), t.accent, t.ink, true).to_vec();
        if let Some(pill) = profile {
            spans.push(Span::raw(" "));
            spans.extend(widgets::pill(pill.text, pill.fill, pill.fg, pill.bold));
        }
        let key_style = Style::default().fg(t.text).add_modifier(Modifier::BOLD);
        let label_style = Style::default().fg(t.text_muted);
        let mut right: Vec<Span> = Vec::new();
        for (i, (keys, label)) in PALETTE_HINTS.iter().enumerate() {
            if i > 0 {
                right.push(Span::raw("  "));
            }
            right.push(Span::styled(*keys, key_style));
            right.push(Span::raw(" "));
            right.push(Span::styled(*label, label_style));
        }
        let left_width: usize = spans.iter().map(|span| span.width()).sum();
        let right_width: usize = right.iter().map(|span| span.width()).sum();
        if left_width + PILL_GAP + right_width <= usize::from(inner.width) {
            let gap = usize::from(inner.width) - left_width - right_width;
            spans.push(Span::raw(" ".repeat(gap)));
            spans.extend(right);
        }
        let bar = Paragraph::new(Line::from(spans)).style(Style::default().bg(bg));
        frame.render_widget(bar, inner);
        return;
    }

    // Only the profile, or an empty line, when there is nothing contextual
    // to show, so the panes above keep their height.
    let Some(ctx) = app.key_context() else {
        if let Some(pill) = profile {
            let spans = widgets::pill(pill.text, pill.fill, pill.fg, pill.bold).to_vec();
            let bar = Paragraph::new(Line::from(spans)).style(Style::default().bg(bg));
            frame.render_widget(bar, inner);
        }
        return;
    };

    // A reading pane (List / Headers / Body) shares the promoted MESSAGE
    // actions (#0092), so the hint bar merges the pane's own keys with the
    // message set; otherwise the bar would advertise only `j/k` and `v`.
    let msg_pane = matches!(ctx, KeyCtx::List | KeyCtx::Headers | KeyCtx::Preview);
    let pending = app.pending_prefix();
    let (badge, hints): (String, Vec<Hint>) = if let Some(p) = pending {
        // Leader pending: its continuations (Space -> the `m/c/a` view
        // switch; `g` -> `gm`, `gt`, ...), the ones the which-key popup
        // lists, in its order.
        let conts: Vec<Hint> = app
            .pending_continuations()
            .into_iter()
            .map(|kb| (kb.keys, kb.hint_label().into()))
            .collect();
        // The leader badge: a printable name for Space, otherwise the
        // uppercased key (e.g. `g` -> `G`).
        let badge = if p == ' ' {
            "SPACE".to_string()
        } else {
            p.to_uppercase().to_string()
        };
        (badge, conts)
    } else if let Overlay::EventCard(card) = &app.overlay {
        // The card's footer keys, capitalised like the `KEYMAP` hints.
        let hs = card
            .key_hints()
            .into_iter()
            .map(|(keys, label)| (keys, Cow::Owned(capitalised(label))))
            .collect();
        (mode_label(app, ctx), hs)
    } else {
        // Off-Mail, only the view-agnostic Global bindings actually fire
        // (mail-specific Global keys are swallowed by the dispatcher, #0033).
        // Filter the Global hint row to match so we don't advertise swallowed
        // keys (`1-9 Jump to mailbox`, `/ Filter by metadata`) in Contacts /
        // Calendar. Pane contexts (Contacts list) are unaffected.
        let off_mail = app.view != View::Mail;
        // The reminder badge takes the room of the Calendar view's `a/d/w
        // Layout` pair, so `c Calendars` and `n New` fit the terminal that
        // holds every hint without a reminder; the help overlay keeps the
        // layout keys.
        let crowded = ctx == KeyCtx::Calendar && !app.reminders.is_empty();
        let mut hs: Vec<(&str, Cow<str>)> = hint_bindings(ctx)
            .filter(|kb| !(off_mail && ctx == KeyCtx::Global && !kb.action.is_view_agnostic()))
            .filter(|kb| !(crowded && kb.action == KeyAction::CalendarAgenda))
            .map(|kb| (kb.keys, kb.hint_label().into()))
            .collect();
        if msg_pane {
            for kb in hint_bindings(KeyCtx::Message) {
                if !hs.iter().any(|(k, _)| *k == kb.keys) {
                    hs.push((kb.keys, kb.hint_label().into()));
                }
            }
        }
        (mode_label(app, ctx), hs)
    };

    // The pills in the order they stand: the mode, the profile, the Mail
    // view's mailbox and position, the sync state, the waiting calendar
    // reminders (PERSO-255) with the key that opens them, from every view.
    let mut pills = vec![StatusPill::new(format!(" {badge} "), t.accent, t.ink, 0)];
    pills.extend(profile);
    if app.view == View::Mail {
        if let Some(mailbox) = app.mailboxes.get(app.active_mailbox) {
            let text = format!(" {} {} ", mailbox.icon, mailbox.label);
            pills.push(StatusPill::new(text, t.soft, t.text, 4));
        }
        if !app.visible.is_empty() {
            let text = format!(" {}/{} ", app.list_index + 1, app.visible.len());
            pills.push(StatusPill::new(text, t.soft, t.text, 5));
        }
    }
    pills.extend(sync_pill(app));
    if !app.reminders.is_empty() {
        let text = format!(" {} {} (R) ", glyphs::REMINDER.rich, app.reminders.len());
        pills.push(StatusPill::new(text, t.signal, t.ink, 2));
    }

    let key_style = Style::default().fg(t.text).add_modifier(Modifier::BOLD);
    let label_style = Style::default().fg(t.text_muted);
    let total = usize::from(inner.width);

    // The view keys close the line where Space changes the view: in a pane,
    // with no leader pending. A text input, which takes Space as a character,
    // has no hint row at all (`key_context`). The pills and the hints give
    // way to the view keys, and a line too short for them beside the mode
    // pill shows none, where a clipped one would name half a key.
    let view = view_hint()
        .filter(|_| pending.is_none() && matches!(app.overlay, Overlay::None))
        .map(|(keys, label)| {
            let width = display_width(&keys) + 1 + display_width(&label);
            (keys, label, width)
        })
        .filter(|(_, _, width)| pills[0].width() + PILL_GAP + width <= total);
    let view_width = view.as_ref().map_or(0, |(_, _, width)| width + 2);

    // The pills that fit beside the view keys, taken by rank until one
    // does not: the mode pill always.
    let budget = total.saturating_sub(view_width.saturating_sub(2) + PILL_GAP);
    let mut ranked: Vec<usize> = (0..pills.len()).collect();
    ranked.sort_by_key(|&i| pills[i].rank);
    let mut kept = vec![false; pills.len()];
    let mut used = 0;
    for (n, i) in ranked.into_iter().enumerate() {
        let width = usize::from(n > 0) + pills[i].width();
        if n > 0 && used + width > budget {
            break;
        }
        used += width;
        kept[i] = true;
    }
    let mut spans: Vec<Span> = Vec::with_capacity(pills.len() * 4 + hints.len() * 4 + 4);
    for (i, pill) in pills.into_iter().enumerate().filter(|(i, _)| kept[*i]) {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        spans.extend(widgets::pill(pill.text, pill.fill, pill.fg, pill.bold));
    }

    // Drop whole `keys` + label pairs that do not fit between the pills and
    // the view keys and mark the cut with an ellipsis, rather than letting
    // ratatui clip the last one mid-word (#0078). The help overlay (`?`)
    // still lists every binding in full, so nothing dropped here is
    // unreachable.
    let room = total.saturating_sub(used + PILL_GAP + view_width);
    let mut right: Vec<Span> = Vec::with_capacity(hints.len() * 4 + 4);
    let mut right_width = 0;
    let mut truncated = false;
    for (i, (keys, label)) in hints.iter().enumerate() {
        let sep = usize::from(i > 0) * 2;
        let width = sep + display_width(keys) + 1 + display_width(label);
        // The ellipsis needs cells of its own unless this is the last pair.
        let reserve = if i + 1 == hints.len() { 0 } else { 2 };
        if right_width + width + reserve > room {
            truncated = true;
            break;
        }
        right_width += width;
        if i > 0 {
            right.push(Span::raw("  "));
        }
        right.push(Span::styled(*keys, key_style));
        right.push(Span::raw(" "));
        right.push(Span::styled(label.clone(), label_style));
    }
    let marker = if right_width == 0 { "…" } else { " …" };
    if truncated && right_width + display_width(marker) <= room {
        right_width += display_width(marker);
        right.push(Span::styled(marker, label_style));
    }
    if let Some((keys, label, width)) = view {
        if right_width > 0 {
            right_width += 2;
            right.push(Span::raw("  "));
        }
        right_width += width;
        right.push(Span::styled(keys, key_style));
        right.push(Span::raw(" "));
        right.push(Span::styled(label, label_style));
    }
    // The hints stand right-aligned, at least the gap away from the pills.
    let pad = total.saturating_sub(used + right_width).max(PILL_GAP);
    if right_width > 0 {
        spans.push(Span::raw(" ".repeat(pad)));
        spans.extend(right);
    }

    let bar = Paragraph::new(Line::from(spans)).style(Style::default().bg(bg));
    frame.render_widget(bar, inner);
}

/// The pill of the active account's last sync: green when it went through,
/// red when it failed, none before the first one has reported.
fn sync_pill(app: &App) -> Option<StatusPill> {
    let t = theme::active();
    let (glyph, label, fill) = match &app.accounts.get(app.active_account)?.sync_health {
        SyncHealth::Unknown => return None,
        SyncHealth::Ok { .. } => (glyphs::SYNC_DONE, "synced", t.success),
        SyncHealth::Failed { .. } => (glyphs::SYNC_FAILED, "sync failed", t.error),
    };
    Some(StatusPill::new(
        format!(" {} {label} ", glyph.rich),
        fill,
        t.ink,
        3,
    ))
}

/// The one hint the bar ends on: the leader the `KEYMAP` rows that change
/// the view share, `Space Views`. The leader's own list names the views
/// (PERSO-361), so the bar costs the hints of no more than one.
fn view_hint() -> Option<(String, String)> {
    let (leader, _) = view_switch_bindings().next()?.keys.rsplit_once(' ')?;
    Some((leader.to_string(), "Views".to_string()))
}

/// `label` with its first letter in upper case.
fn capitalised(label: &str) -> String {
    let mut chars = label.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The badge label for a non-prefixed context. A live selection takes over the
/// badge (herdr's `N SELECTED`) since that is the most useful mode cue.
fn mode_label(app: &App, ctx: KeyCtx) -> String {
    // A zoom hides the other panes, so the bar has to say so: the badge is the
    // only chrome left that can (#TKT-0044). It suffixes whatever the badge
    // would otherwise be, selection included, because both facts matter.
    let zoom = if app.zoomed_pane().is_some() {
        " ZOOM"
    } else {
        ""
    };
    if !app.selection.is_empty() {
        return format!("{} SELECTED{zoom}", app.selection.len());
    }
    let base = match ctx {
        KeyCtx::Global => "MAIL",
        // `key_context()` never returns Message (it reports the focused pane),
        // but the match must be exhaustive; a reading pane is still "MAIL".
        KeyCtx::Message => "MAIL",
        KeyCtx::Sidebar => "MAILBOXES",
        KeyCtx::List => "MAIL",
        KeyCtx::Headers => "HEADERS",
        KeyCtx::Preview => "BODY",
        KeyCtx::ServerSearch => "SEARCH",
        KeyCtx::Contacts => "CONTACTS",
        KeyCtx::Calendar => "CALENDAR",
        KeyCtx::EventCard => "EVENT",
        KeyCtx::Activity => "ACTIVITY",
        KeyCtx::Notes => "NOTES",
        KeyCtx::Help => "HELP",
    };
    format!("{base}{zoom}")
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent};
    use ratatui::style::Modifier;

    use super::super::golden_frames::{self as gf, render_buffer};
    use super::super::util::display_width;
    use crate::app::{App, KeyCtx, Overlay, TextInput, View};
    use crate::glyphs;

    /// The hint bar at the golden width.
    fn hint_row(app: &mut App) -> String {
        hint_row_at(app, gf::WIDTH)
    }

    /// The status line on a terminal of `width` columns: the last row of
    /// the screen, each pill cap as `[` or `]`.
    fn hint_row_at(app: &mut App, width: u16) -> String {
        let buffer = render_buffer(app, width, gf::HEIGHT);
        gf::row_text(&buffer, gf::HEIGHT - 1)
    }

    /// The hints of a status line: what follows its last pill.
    fn hints_of(row: &str) -> &str {
        row.rsplit_once(']').map_or(row, |(_, hints)| hints)
    }

    /// A pending leader's hints are the continuations the which-key popup
    /// lists, in its order: a `KEYMAP` row with no keys to show (the second
    /// `g` of `gg`) is no hint, and `ga` is left out with one account, where
    /// it runs nothing. A leader with nothing to list shows its badge alone.
    #[test]
    fn a_pending_leader_hints_the_continuations_the_popup_lists() {
        type Fixture = fn() -> App;
        let fixtures: [(&str, Fixture); 3] = [
            ("mail", gf::mail_fixture),
            ("contacts", gf::contacts_fixture),
            ("calendar", gf::calendar_fixture),
        ];
        for (view, fixture) in fixtures {
            let mut app = fixture();
            app.handle_key(KeyEvent::from(KeyCode::Char('g')));
            assert_eq!(app.pending_prefix(), Some('g'), "{view}: g is pending");
            let popup = app.prefix_popup_rows();
            // Wide enough that no hint is cut.
            let row = hint_row_at(&mut app, 300);
            assert!(row.starts_with(" [ G ]"), "{view}: no G badge: {row}");
            let hints = hints_of(&row);
            let Some((first, _)) = popup.first() else {
                assert_eq!(hints.trim(), "", "{view}: the badge alone: {row}");
                continue;
            };
            assert!(
                hints.trim_start().starts_with(&format!("{first} ")),
                "{view}: the first hint follows the pills: {row}"
            );
            let mut rest = hints;
            for (keys, _) in &popup {
                let at = rest
                    .find(&format!(" {keys} "))
                    .unwrap_or_else(|| panic!("{view}: {keys:?} missing or out of order: {row}"));
                rest = &rest[at + 1 + keys.len()..];
            }
            assert!(
                !hints.contains("  ga "),
                "{view}: ga runs nothing with one account: {row}"
            );
        }
    }

    type Fixture = fn() -> App;

    /// What every hint bar ends on: the leader that opens the views.
    const VIEW_KEYS: &str = "Space Views";

    /// A view, and the hints of the Space leader that lead to the other two.
    type OtherViews = (Fixture, [(char, &'static str, View); 2]);

    const OTHER_VIEWS: [OtherViews; 3] = [
        (
            gf::mail_fixture,
            [
                ('c', "Contacts", View::Contacts),
                ('a', "Calendar", View::Calendar),
            ],
        ),
        (
            gf::contacts_fixture,
            [('m', "Mail", View::Mail), ('a', "Calendar", View::Calendar)],
        ),
        (
            gf::calendar_fixture,
            [('m', "Mail", View::Mail), ('c', "Contacts", View::Contacts)],
        ),
    ];

    /// The hint bar ends on the leader that changes the view (PERSO-361),
    /// `Space Views`, in every view: at the right end of the line, at every
    /// width that has room for it, the zoom included.
    #[test]
    fn the_hint_bar_ends_on_the_keys_to_the_other_views() {
        for (fixture, _) in OTHER_VIEWS {
            for width in [300, gf::WIDTH, 100, 80] {
                let row = hint_row_at(&mut fixture(), width);
                assert!(row.ends_with(&format!("  {VIEW_KEYS} ")), "{width}: {row}");
            }
        }
        let row = hint_row(&mut gf::mail_view_zoomed_preview_app());
        assert!(row.starts_with(" [ BODY ZOOM ] "), "{row}");
        assert!(row.ends_with(&format!("  {VIEW_KEYS} ")), "{row}");
    }

    /// The leader the bar names leads where it says: Space lists the other
    /// two views, and their keys switch to them.
    #[test]
    fn the_view_keys_of_the_hint_bar_switch_the_view() {
        for (fixture, targets) in OTHER_VIEWS {
            for (key, name, target) in targets {
                let mut app = fixture();
                app.handle_key(KeyEvent::from(KeyCode::Char(' ')));
                let row = hint_row(&mut app);
                assert!(
                    hints_of(&row).contains(&format!(" Space {key} {name} ")),
                    "{row}"
                );
                app.handle_key(KeyEvent::from(KeyCode::Char(key)));
                assert_eq!(app.view, target, "Space {key}");
            }
        }
    }

    /// The hints of a status line, without the pills before them and the
    /// view keys they end on.
    fn before_the_view_keys(row: &str, keys: &str) -> String {
        hints_of(row)
            .strip_suffix(&format!("{keys} "))
            .unwrap_or_else(|| panic!("{keys:?} is not at the end: {row}"))
            .trim()
            .to_string()
    }

    /// The context's hints give way to the view keys: where the line is too
    /// short for both, whole hints are dropped from its end and marked with
    /// `…`, and the view keys stay.
    #[test]
    fn the_hints_are_cut_before_the_view_keys() {
        for (fixture, _) in OTHER_VIEWS {
            let keys = VIEW_KEYS;
            let whole = before_the_view_keys(&hint_row_at(&mut fixture(), 300), keys);
            assert!(!whole.contains('…'), "300 columns hold every hint: {whole}");
            for width in [gf::WIDTH, 100, 80, 60] {
                let row = hint_row_at(&mut fixture(), width);
                let shown = before_the_view_keys(&row, keys);
                let Some(kept) = shown.strip_suffix('…') else {
                    assert_eq!(shown, whole, "{width}: nothing is cut");
                    continue;
                };
                let kept = kept.trim_end();
                assert!(
                    whole
                        .strip_prefix(kept)
                        .is_some_and(|rest| kept.is_empty() || rest.starts_with("  ")),
                    "{width}: cut between two hints: {row}"
                );
            }
            let narrow = hint_row_at(&mut fixture(), 80);
            assert!(
                before_the_view_keys(&narrow, keys).ends_with('…'),
                "80 columns cut the hints: {narrow}"
            );
        }
    }

    /// On a 60-column line the pills and the view keys stay, the hints
    /// between them are cut down to the first and marked with `…`, and
    /// nothing runs into the pills or off the line (PERSO-429).
    #[test]
    fn a_60_column_line_keeps_the_view_keys_and_cuts_the_hints() {
        let row = hint_row_at(&mut gf::mail_fixture(), 60);
        let inbox = glyphs::MAILBOX_INBOX.rich;
        assert!(
            row.starts_with(&format!(" [ MAIL ] [ {inbox} Inbox ] [ 1/5 ]   ")),
            "{row}"
        );
        assert_eq!(
            hints_of(&row).trim(),
            format!("j/k Navigate …  {VIEW_KEYS}"),
            "{row}"
        );
        assert!(row.ends_with(&format!("  {VIEW_KEYS} ")), "{row}");
        assert_eq!(row.chars().count(), 60, "{row}");
    }

    /// The pills of the status line: each a fill between two caps of its
    /// colour, the mode in the link colour with `ink` text, the mailbox
    /// and the position soft with plain text. The hints close the line
    /// right-aligned, one cell from its edge: keys in bold text, labels
    /// muted.
    #[test]
    fn the_status_line_draws_its_pills_and_right_aligns_the_hints() {
        let t = crate::theme::active();
        let mut app = gf::mail_fixture();
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let y = gf::HEIGHT - 1;
        let cell = |x: u16| &buffer[(x, y)];
        // ` [ MAIL ] [ I Inbox ] [ 1/5 ]`, x from 1.
        let pills = [
            (1, " MAIL ", t.accent, t.ink, true),
            (10, " \u{0} Inbox ", t.soft, t.text, false),
            (22, " 1/5 ", t.soft, t.text, false),
        ];
        for (x, text, fill, fg, bold) in pills {
            let end = x + 1 + text.chars().count() as u16;
            assert_eq!(cell(x).symbol(), glyphs::PILL_LEFT.rich, "left cap at {x}");
            assert_eq!(cell(x).fg, fill, "left cap colour at {x}");
            assert_eq!(
                cell(end).symbol(),
                glyphs::PILL_RIGHT.rich,
                "right cap at {end}"
            );
            assert_eq!(cell(end).fg, fill, "right cap colour at {end}");
            for (i, ch) in text.chars().enumerate() {
                let c = cell(x + 1 + i as u16);
                if ch != '\u{0}' {
                    assert_eq!(c.symbol(), ch.to_string(), "{text:?} at {i}");
                }
                assert_eq!((c.bg, c.fg), (fill, fg), "{text:?} colours at {i}");
                assert_eq!(c.modifier.contains(Modifier::BOLD), bold, "{text:?} weight");
            }
        }
        let w = gf::WIDTH;
        assert_eq!(cell(w - 1).symbol(), " ", "a margin cell at the edge");
        assert_eq!(cell(w - 2).symbol(), "s", "`Views` ends one cell in");
        let space = w - 2 - display_width(VIEW_KEYS) as u16 + 1;
        assert_eq!(cell(space).symbol(), "S");
        assert_eq!(cell(space).fg, t.text, "a key is text");
        assert!(cell(space).modifier.contains(Modifier::BOLD), "and bold");
        assert_eq!(cell(w - 2).fg, t.text_muted, "a label is muted");
    }

    /// The position pill counts the rows the list shows and follows the
    /// cursor; it is the Mail view's alone.
    #[test]
    fn the_position_pill_follows_the_cursor_in_the_mail_view() {
        let mut app = gf::mail_fixture();
        assert!(hint_row(&mut app).contains("[ 1/5 ]"));
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        assert!(hint_row(&mut app).contains("[ 3/5 ]"));
        for mut app in [gf::contacts_fixture(), gf::calendar_fixture()] {
            let row = hint_row(&mut app);
            assert!(!row.contains("/5 ]"), "{row}");
        }
    }

    /// The sync pill says what the active account's last sync did: green
    /// when it went through, red when it failed, and nothing before the
    /// first one has reported.
    #[test]
    fn the_sync_pill_reports_the_active_accounts_last_sync() {
        use mp_core::sync_health::SyncHealth;
        let t = crate::theme::active();
        let at = chrono::Local::now();
        let cases = [
            (SyncHealth::Unknown, None),
            (
                SyncHealth::Ok { at },
                Some((glyphs::SYNC_DONE.rich, "synced", t.success)),
            ),
            (
                SyncHealth::Failed {
                    reason: "timeout".into(),
                    at,
                    consecutive: 2,
                },
                Some((glyphs::SYNC_FAILED.rich, "sync failed", t.error)),
            ),
        ];
        for (health, expected) in cases {
            let mut app = gf::mail_fixture();
            let mut account = crate::app::AccountState::new(app.account_config.clone());
            account.sync_health = health.clone();
            app.accounts = vec![account];
            let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
            let row = gf::row_text(&buffer, gf::HEIGHT - 1);
            let Some((glyph, label, fill)) = expected else {
                assert!(!row.contains("sync"), "{health:?}: {row}");
                continue;
            };
            let pill = format!("[ {glyph} {label} ]");
            let at = row
                .find(&pill)
                .unwrap_or_else(|| panic!("{health:?}: no {pill:?}: {row}"));
            let x = row[..at].chars().count() as u16 + 2;
            let cell = &buffer[(x, gf::HEIGHT - 1)];
            assert_eq!((cell.bg, cell.fg), (fill, t.ink), "{health:?}");
        }
    }

    /// The waiting reminders stand in an orange pill of their own, with
    /// the key that opens them.
    #[test]
    fn the_reminders_stand_in_an_orange_pill() {
        let t = crate::theme::active();
        let mut app = gf::mail_fixture();
        app.reminders = vec![reminder(), reminder(), reminder()];
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let row = gf::row_text(&buffer, gf::HEIGHT - 1);
        let pill = format!("[ {} 3 (R) ]", glyphs::REMINDER.rich);
        let at = row.find(&pill).unwrap_or_else(|| panic!("{row}"));
        let x = row[..at].chars().count() as u16 + 1;
        let cell = &buffer[(x, gf::HEIGHT - 1)];
        assert_eq!((cell.bg, cell.fg), (t.signal, t.ink), "{row}");
    }

    fn reminder() -> mp_protocol::reminder::CalendarReminder {
        serde_json::from_value(serde_json::json!({
            "account": "poppins", "event": "e1", "summary": "Tea",
            "start": "2026-11-30T10:00:00Z", "minutes_before": 15,
        }))
        .expect("a reminder")
    }

    /// The profile and the waiting reminders stand in pills beside the
    /// others and the view keys still close the line at 80 columns, the
    /// hints between them cut to the marker.
    #[test]
    fn the_view_keys_stay_beside_the_profile_and_the_reminders() {
        let mut app = gf::mail_fixture();
        app.profile = Some("demo".to_string());
        app.reminders = vec![reminder(), reminder()];
        let row = hint_row_at(&mut app, 80);
        let (inbox, clock) = (glyphs::MAILBOX_INBOX.rich, glyphs::REMINDER.rich);
        assert!(
            row.starts_with(&format!(
                " [ MAIL ] [ profile demo ] [ {inbox} Inbox ] [ 1/5 ] [ {clock} 2 (R) ]   "
            )),
            "{row}"
        );
        assert_eq!(hints_of(&row).trim(), format!("…  {VIEW_KEYS}"), "{row}");
        assert!(row.ends_with(&format!("  {VIEW_KEYS} ")), "{row}");
        assert_eq!(row.chars().count(), 80, "{row}");
    }

    /// Where the pills and the view keys do not fit together, the pills
    /// give way from the least telling, the mode pill last, and the view
    /// keys stay; a line too short for the view keys beside the mode pill
    /// shows none of them, where a clipped one would name half a view.
    #[test]
    fn the_pills_give_way_before_the_view_keys() {
        let mut app = gf::mail_fixture();
        app.profile = Some("demo".to_string());
        app.reminders = vec![reminder()];
        let row = hint_row_at(&mut app, 56);
        let clock = glyphs::REMINDER.rich;
        assert!(
            row.starts_with(&format!(" [ MAIL ] [ profile demo ] [ {clock} 1 (R) ]   ")),
            "{row}"
        );
        assert!(!row.contains("Inbox"), "the mailbox goes first: {row}");
        assert!(!row.contains("1/5"), "and the position: {row}");
        assert!(row.ends_with(&format!("  {VIEW_KEYS} ")), "{row}");
        assert_eq!(row.chars().count(), 56, "{row}");

        let row = hint_row_at(&mut gf::mail_fixture(), 20);
        assert!(row.starts_with(" [ MAIL ]"), "{row}");
        assert!(!row.contains("Space") && !row.contains("Views"), "{row}");
        assert_eq!(row.chars().count(), 20, "{row}");
    }

    /// The view keys show where Space changes the view. A pending leader's
    /// continuations take the line, the Space leader's being the three views
    /// under their short names, and an overlay that has the keyboard shows
    /// its own keys alone.
    #[test]
    fn the_view_keys_show_only_where_space_changes_the_view() {
        let mut app = gf::mail_fixture();
        app.handle_key(KeyEvent::from(KeyCode::Char(' ')));
        let row = hint_row(&mut app);
        assert!(row.starts_with(" [ SPACE ]"), "{row}");
        assert!(
            hints_of(&row).contains(" Space m Mail  Space c Contacts  Space a Calendar"),
            "{row}"
        );
        assert!(!row.contains("Views"), "{row}");

        let mut app = gf::mail_fixture();
        app.handle_key(KeyEvent::from(KeyCode::Char('g')));
        let row = hint_row(&mut app);
        assert!(row.starts_with(" [ G ]"), "{row}");
        assert!(hints_of(&row).contains(" gm "), "{row}");
        assert!(!row.contains("Space"), "{row}");

        for mut app in [gf::help_overlay_app(), card_app(0, |_| {})] {
            let row = hint_row(&mut app);
            assert!(!row.contains("Space"), "{row}");
        }
    }

    /// The app after `keys`, each a bare character.
    fn typed(mut app: App, keys: &str) -> App {
        for c in keys.chars() {
            app.handle_key(KeyEvent::from(KeyCode::Char(c)));
        }
        app
    }

    /// Every input that takes the keys ahead of the panes without being an
    /// overlay, armed: the mail filter, the jump-to-date prompt of the Mail
    /// and the Calendar view, the attach-file prompt, the note prompt on its
    /// presets and on its text, and the contacts search.
    fn text_inputs() -> Vec<(&'static str, TextInput, App)> {
        use TextInput as T;
        let (mail, contacts, calendar) =
            (gf::mail_fixture, gf::contacts_fixture, gf::calendar_fixture);
        let note = gf::mail_view_note_prompt_app;
        vec![
            ("mail filter", T::MailFilter, typed(mail(), "fm")),
            (
                "jump to date",
                T::JumpDate,
                gf::mail_view_jump_date_prompt_app(),
            ),
            (
                "calendar jump to date",
                T::JumpDate,
                typed(calendar(), "gt"),
            ),
            (
                "attach file",
                T::AttachFile,
                gf::drafts_view_attach_prompt_app(),
            ),
            ("note presets", T::Note, note()),
            ("note text", T::Note, typed(note(), " ")),
            ("contacts search", T::ContactsSearch, typed(contacts(), "/")),
        ]
    }

    /// The fixtures of [`text_inputs`] arm every input there is, and an
    /// overlay opened over one takes the keyboard from it.
    #[test]
    fn the_text_input_fixtures_arm_every_text_input() {
        let mut armed = Vec::new();
        for (name, input, mut app) in text_inputs() {
            assert_eq!(app.text_input(), Some(input), "{name}");
            armed.push(input);
            app.overlay = Overlay::Help;
            assert_eq!(app.text_input(), None, "{name} under the help");
        }
        for input in TextInput::ALL {
            assert!(armed.contains(&input), "no fixture arms {input:?}");
        }
        for mut app in [gf::mail_fixture(), gf::contacts_fixture()] {
            assert_eq!(app.text_input(), None, "a pane has the keyboard");
            assert!(hint_row(&mut app).contains("Space"), "and names the views");
        }
    }

    /// While a text input holds the keyboard, Space is a character of the
    /// text and changes no view, so the hint bar names no view key.
    #[test]
    fn a_text_input_that_holds_the_keyboard_shows_no_view_key() {
        let mut wrong = Vec::new();
        for (name, _, mut app) in text_inputs() {
            let view = app.view;
            let row = hint_row(&mut app);
            if row.contains("Space") {
                wrong.push(format!("{name}: {}", row.trim_end()));
            }
            // What Space does there: it arms no leader and leaves the view.
            for key in [' ', 'c'] {
                app.handle_key(KeyEvent::from(KeyCode::Char(key)));
                assert_eq!(app.pending_prefix(), None, "{name}: {key:?} arms a leader");
                assert_eq!(app.view, view, "{name}: {key:?} changes the view");
            }
        }
        assert!(
            wrong.is_empty(),
            "view keys beside an input that takes Space:\n{}",
            wrong.join("\n")
        );
    }

    /// A text input takes every key as its own, `j` and `Enter` as much as
    /// Space, so the hint bar names no key while one is armed, as it names
    /// none beside a dialog: the line is empty but for the profile.
    #[test]
    fn a_text_input_that_holds_the_keyboard_takes_the_hints_off_the_bar() {
        let inside = |row: String| row.trim().to_string();
        let mut wrong = Vec::new();
        for (name, _, mut app) in text_inputs() {
            let row = inside(hint_row(&mut app));
            if !row.is_empty() {
                wrong.push(format!("{name}: {row}"));
            }
            app.profile = Some("demo".to_string());
            let row = inside(hint_row(&mut app));
            if row != "[ profile demo ]" {
                wrong.push(format!("{name} on a profile: {row}"));
            }
        }
        assert!(
            wrong.is_empty(),
            "hints beside an input that takes their keys:\n{}",
            wrong.join("\n")
        );
    }

    /// The Calendar view with the event card open on the cursor's event.
    fn card_app(cursor: usize, edit: impl FnOnce(&mut App)) -> App {
        let mut app = gf::calendar_fixture();
        app.calendar_view.list_index = cursor;
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(matches!(app.overlay, Overlay::EventCard(_)));
        edit(&mut app);
        app
    }

    fn card(app: &mut App) -> &mut crate::app::EventCardOverlay {
        let Overlay::EventCard(card) = &mut app.overlay else {
            panic!("the event card is open");
        };
        card
    }

    /// The hint bar names the profile the TUI runs on (PERSO-176), in every
    /// context, an overlay with no hints of its own included, and says
    /// nothing on the default profile.
    #[test]
    fn the_hint_bar_names_the_active_profile() {
        let mut app = gf::calendar_fixture();
        assert!(!hint_row(&mut app).contains("profile"), "default profile");

        app.profile = Some("demo".to_string());
        let row = hint_row(&mut app);
        assert!(row.contains("profile demo"), "{row}");

        app.overlay = Overlay::Confirm(crate::app::ConfirmDialog {
            title: "Archive 2 emails?".to_string(),
            detail: "2 selected emails".to_string(),
            action: crate::app::ConfirmAction::Archive,
        });
        assert_eq!(app.key_context(), None, "a dialog has no hints");
        let row = hint_row(&mut app);
        assert!(row.contains("profile demo"), "no hints: {row}");
    }

    /// The event card reports its own context (PERSO-270), so the hint bar
    /// names it and lists the keys the card takes in the event's state.
    #[test]
    fn the_event_card_reports_its_context_and_keys() {
        // A server event the user attends: answer, edit, remove.
        let mut app = card_app(0, |_| {});
        assert_eq!(app.key_context(), Some(KeyCtx::EventCard));
        let row = hint_row(&mut app);
        assert!(row.starts_with(" [ EVENT ]"), "badge: {row}");
        for hint in ["V Respond", "E Edit", "D Cancel or delete", "Esc Close"] {
            assert!(row.contains(hint), "{hint:?} missing: {row}");
        }
        assert!(!row.contains("p Use"), "no proposal to use: {row}");
        assert!(!row.contains("Tab "), "no proposal to pick: {row}");

        // The organizer with two proposed times: use one, pick the next.
        let mut app = card_app(0, |app| {
            let card = card(app);
            card.event.is_organizer = true;
            let mut second = card.event.attendees[1].clone();
            second.email = "bob@example.org".into();
            card.event.attendees.push(second);
        });
        let row = hint_row(&mut app);
        for hint in ["p Use this time", "Tab Next proposal", "E Edit", "D Cancel"] {
            assert!(row.contains(hint), "{hint:?} missing: {row}");
        }
        assert!(
            !row.contains("V Respond"),
            "the organizer answers nobody: {row}"
        );

        // An invitation mail's event: answer, open the mail or its `.ics`.
        let mut app = card_app(0, |app| {
            let source = gf::calendar_fixture()
                .calendar_view
                .events
                .iter()
                .find_map(|event| event.source.clone())
                .unwrap();
            card(app).event.source = Some(source);
        });
        let row = hint_row(&mut app);
        for hint in ["V Respond", "m Open the mail", "e Open the .ics"] {
            assert!(row.contains(hint), "{hint:?} missing: {row}");
        }
        assert!(
            !row.contains("E Edit"),
            "a mail's event is not edited: {row}"
        );
    }
}
