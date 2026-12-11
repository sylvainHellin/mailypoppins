use std::borrow::Cow;

use chrono::Datelike;
use mp_core::sync_health::SyncHealth;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

use super::super::app::{
    hint_bindings, view_switch_bindings, width_tier, App, KeyAction, KeyCtx, Overlay, Tier, View,
    KEYMAP,
};
use super::super::{glyphs, theme};
use super::activity::level_color;
use super::preview::has_quote_runs;
use super::util::{display_width, truncate};
use super::widgets;

/// Rows the status line occupies: one line without a box.
pub(super) const HINT_BAR_HEIGHT: u16 = 1;

/// The fewest cells between the last pill and the first hint.
const PILL_GAP: usize = 3;

/// The fewest cells, a word or two, a status message on the narrow line is
/// cut to so the sync pill and the pills ranked ahead of it stand beside
/// it; on a line shorter still the message is not cut for them.
const NOTICE_MIN: usize = 10;

/// The help overlay's keys on the status line (`handle_help_key`): `j/k`
/// scroll it, `/` filters it, `Esc` or `?` closes it.
const HELP_HINTS: [(&str, &str); 3] = [("j/k", "Scroll"), ("/", "Filter"), ("Esc", "Close")];

/// The help overlay's keys while its filter takes the typing: `Enter`
/// keeps the filter, `Esc` clears it.
const HELP_FILTER_HINTS: [(&str, &str); 2] = [("Enter", "Keep"), ("Esc", "Clear")];

/// The keys of a reading pane in the order they give way last (the cards
/// design's `MAIL_PRIORITY`): moving, reading, the palette that finds the
/// rest, then the actions on a message. A key not named here gives way
/// first, from the end of the line.
const HINT_PRIORITY: [&str; 10] = ["j/k", "Enter", ":", "r", "a", "v", "ff", "d", "?", "cn"];

/// The contacts view's keys in the order they give way last, as
/// [`HINT_PRIORITY`] ranks a reading pane's: moving, searching, then the
/// view's main action, composing to the contact, before the others.
const CONTACTS_HINT_PRIORITY: [&str; 6] = ["j/k", "/", "Enter / n", "c", "v", "r"];

/// The rank list the hints of `ctx` give way by.
fn hint_priority(ctx: KeyCtx) -> &'static [&'static str] {
    match ctx {
        KeyCtx::Contacts => &CONTACTS_HINT_PRIORITY,
        _ => &HINT_PRIORITY,
    }
}

/// A `keys` + label pair of the hint bar; a label is owned when it is not a
/// `KEYMAP` row's own (the event card's, PERSO-270).
type Hint = (&'static str, Cow<'static, str>);

/// One pill of the status line, and its rank: on a line too short for
/// every pill, the highest ranks give way first, the mode pill (rank 0)
/// never. A pill that `yields` repeats what a card already shows, so it
/// gives way before any key hint does.
struct StatusPill {
    text: String,
    fill: Color,
    fg: Color,
    bold: bool,
    rank: u8,
    yields: bool,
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
            yields: false,
        }
    }

    /// The pill, giving way before any key hint.
    fn yielding(self) -> Self {
        Self {
            yields: true,
            ..self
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
/// (PERSO-270), and the command palette and the help overlay show their
/// badge and their own keys (figure cards-04). Overlay contexts with their own inline chips
/// (confirm, pickers, compose, ...) show no hints (`key_context()` returns `None`),
/// and neither does a text input that holds the keyboard (the mail filter,
/// a prompt of the list, the contacts search). The line ends on the leader
/// that changes the view ([`view_hint`]), whose own list names the views.
///
/// Returns the activity log's entry the line said as its message, if it
/// drew one, so the caller marks it seen (PERSO-429).
pub(super) fn render_hint_bar(app: &App, frame: &mut Frame, area: Rect) -> Option<usize> {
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
        return None;
    }

    // The profile the TUI runs on (PERSO-176), in every context, so the demo
    // profile cannot pass for the real mailbox while a dialog is open either.
    let profile = app
        .profile
        .as_ref()
        .map(|name| StatusPill::new(format!(" profile {name} "), t.warning, t.ink, 1));

    // The command palette's and the help overlay's own line (figure
    // cards-04): the badge, the profile and the overlay's keys. Space types
    // into the palette's query and help holds the keyboard until it closes,
    // so the view keys are not offered.
    let arrows = format!("{}/{}", glyphs::ARROW_UP.get(), glyphs::ARROW_DOWN.get());
    let palette_hints = [
        (arrows.as_str(), "Move"),
        ("Enter", "Run"),
        ("Esc", "Close"),
    ];
    let own: Option<(&str, &[(&str, &str)])> = match app.overlay {
        Overlay::Palette(_) => Some((" PALETTE ", &palette_hints)),
        Overlay::Help if app.help_filter_active => Some((" HELP ", &HELP_FILTER_HINTS)),
        Overlay::Help => Some((" HELP ", &HELP_HINTS)),
        _ => None,
    };
    if let Some((badge, own_hints)) = own {
        let mut spans: Vec<Span> = widgets::pill(badge.to_string(), t.accent, t.ink, true).to_vec();
        if let Some(pill) = profile {
            spans.push(Span::raw(" "));
            spans.extend(widgets::pill(pill.text, pill.fill, pill.fg, pill.bold));
        }
        let key_style = Style::default().fg(t.text).add_modifier(Modifier::BOLD);
        let label_style = Style::default().fg(t.text_muted);
        let mut right: Vec<Span> = Vec::new();
        for (i, (keys, label)) in own_hints.iter().enumerate() {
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
        return None;
    }

    // Only the profile, or an empty line, when there is nothing contextual
    // to show, so the panes above keep their height.
    let Some(ctx) = app.key_context() else {
        if let Some(pill) = profile {
            let spans = widgets::pill(pill.text, pill.fill, pill.fg, pill.bold).to_vec();
            let bar = Paragraph::new(Line::from(spans)).style(Style::default().bg(bg));
            frame.render_widget(bar, inner);
        }
        return None;
    };

    // A reading pane (List / Headers / Body) shares the promoted MESSAGE
    // actions (#0092), so the hint bar merges the pane's own keys with the
    // message set; otherwise the bar would advertise only `j/k` and `v`.
    let msg_pane = matches!(ctx, KeyCtx::List | KeyCtx::Headers | KeyCtx::Preview);
    let pending = app.pending_prefix();
    // The key that gives way before every other, when one does.
    let mut first_to_go: Option<&str> = None;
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
            // The message actions, then the palette that finds every other
            // one (figure cards-05), the recall path once hints give way.
            let palette =
                hint_bindings(KeyCtx::Global).filter(|kb| kb.action == KeyAction::OpenPalette);
            for kb in hint_bindings(KeyCtx::Message).chain(palette) {
                if !hs.iter().any(|(k, _)| *k == kb.keys) {
                    hs.push((kb.keys, kb.hint_label().into()));
                }
            }
        }
        // The quote fold, last on the line, while the open message has a
        // quoted run to fold. It outranks the editor (PERSO-429): `e
        // Editor` gives way first, before any other key of no rank.
        if ctx == KeyCtx::Preview && has_quote_runs(app.preview_body.text()) {
            let fold = KEYMAP
                .iter()
                .find(|kb| kb.ctx == KeyCtx::Preview && kb.action == KeyAction::ToggleQuotes);
            if let Some(kb) = fold {
                hs.push((kb.keys, Cow::Borrowed("Quotes")));
                first_to_go = hint_bindings(KeyCtx::Message)
                    .find(|kb| kb.action == KeyAction::OpenEditor)
                    .map(|kb| kb.keys);
            }
        }
        (mode_label(app, ctx), hs)
    };

    // The pills in the order they stand: the mode, the profile, the Mail
    // view's mailbox, the open message's place in its conversation and the
    // list position, the Calendar view's week and the invitations in it
    // waiting for an answer, the sync state, the waiting calendar
    // reminders (PERSO-255) with the key that opens them, from every view.
    // On the narrow tier the list card's own title and foot show the
    // mailbox and the position (figure cards-05), so the line leaves them out.
    let mut pills = vec![StatusPill::new(format!(" {badge} "), t.accent, t.ink, 0)];
    // On one card the activity log is off screen, so its unseen warnings
    // and errors stand in a pill beside the mode, with the key that reads
    // them (PERSO-429), all but the one the line says as its message; a
    // running message is cut before the pill, or the sync pill, gives way.
    let notice = narrow_notice(app);
    let alert = alert_pill(app, notice.as_ref().and_then(|(_, _, at)| *at));
    let alert_width = alert.as_ref().map_or(0, |pill| 1 + pill.width());
    pills.extend(alert);
    let sync = sync_pill(app);
    let sync_rank = sync.as_ref().map(|pill| pill.rank);
    pills.extend(profile);
    if app.view == View::Mail && width_tier(app.terminal_width) != Tier::Narrow {
        if let Some(mailbox) = app.mailboxes.get(app.active_mailbox) {
            let text = format!(" {} {} ", mailbox.icon, mailbox.label);
            pills.push(StatusPill::new(text, t.soft, t.text, 4));
        }
        // The open message's place in its conversation (PERSO-429), beside
        // the mailbox as the cards mockup has it; the first to give way. It
        // counts as the list position and the list card's foot do, `i/n`.
        if let Some((at, total)) = app.conversation_position() {
            let text = format!(" {at}/{total} ");
            pills.push(StatusPill::new(text, t.soft, t.text, 6));
        }
        // The list position, which the list card's foot shows too: it gives
        // way before any key hint.
        if !app.visible.is_empty() {
            let text = format!(" {}/{} ", app.list_index + 1, app.visible.len());
            pills.push(StatusPill::new(text, t.soft, t.text, 5).yielding());
        }
    }
    if app.view == View::Calendar {
        // The week the grid shows, the first to give way, before any key
        // hint too: on the wide tier the week card's title names it
        // (figure cards-03).
        let cv = &app.calendar_view;
        let week = cv.layout.days(cv.anchor).0.iso_week().week();
        let pill = StatusPill::new(format!(" week {week} "), t.soft, t.text, 5);
        pills.push(pill.yielding());
        // The shown invitations still waiting for an answer, none at zero;
        // they give way before the sync state.
        let waiting = to_answer(app);
        if waiting > 0 {
            let text = format!(" {}{waiting} to answer ", glyphs::INVITE.lead());
            pills.push(StatusPill::new(text, t.signal, t.ink, 4));
        }
    }
    pills.extend(sync);
    if !app.reminders.is_empty() {
        let text = format!(" {} {} (R) ", glyphs::REMINDER.get(), app.reminders.len());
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

    // On one card no activity card is drawn (PERSO-429), so the latest
    // status message stands after the mode pill while it lasts, cut to the
    // room the view keys and the warning pill leave, and the sync pill with
    // every pill ranked ahead of it (the profile, the reminders) while the
    // message keeps `NOTICE_MIN` cells;
    // the other pills and the hints give way to it in their usual order.
    // `reserved` is its cells and the space before.
    let notice = notice.map(|(message, colour, at)| {
        let room = total.saturating_sub(
            pills[0].width() + alert_width + 1 + view_width.saturating_sub(2) + PILL_GAP,
        );
        // The pills after the mode pill up to the sync pill's rank, each
        // with the space before it, the warning pill's already counted.
        let ahead = sync_rank.map(|rank| {
            let ranked = pills.iter().skip(1).filter(|pill| pill.rank <= rank);
            ranked.map(|pill| 1 + pill.width()).sum::<usize>() - alert_width
        });
        let room = ahead
            .and_then(|ahead| room.checked_sub(ahead))
            .filter(|&left| left >= NOTICE_MIN)
            .unwrap_or(room);
        (truncate(&message, room), colour, at)
    });
    let reserved = notice
        .as_ref()
        .filter(|(text, _, _)| !text.is_empty())
        .map_or(0, |(text, _, _)| 1 + display_width(text));

    // The pills that fit beside the view keys, taken by rank until one
    // does not: the mode pill always.
    let budget = total.saturating_sub(view_width.saturating_sub(2) + PILL_GAP + reserved);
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
    // Whole `keys` + label pairs give way where the line is too short for
    // them all, never a clipped one (#0078, PERSO-429): the most telling
    // stay ([`hint_priority`]), the others go from the end of the line, and
    // the ones kept stand in their own order. The help overlay (`?`) and
    // the palette (`:`) still list every binding, so nothing left out here
    // is unreachable. Before any hint goes, the pills that repeat a card
    // give way: one shows only beside every hint.
    let room = |used: usize| total.saturating_sub(used + reserved + PILL_GAP + view_width);
    let priority = hint_priority(ctx);
    let mut kept_hints = hints_that_fit(&hints, room(used), priority, first_to_go);
    if kept_hints.contains(&false) && kept.iter().zip(&pills).any(|(k, p)| *k && p.yields) {
        for (keep, pill) in kept.iter_mut().zip(&pills) {
            *keep &= !pill.yields;
        }
        let shown: Vec<usize> = (0..pills.len()).filter(|&i| kept[i]).collect();
        used = shown.iter().map(|&i| pills[i].width()).sum::<usize>() + shown.len() - 1;
        kept_hints = hints_that_fit(&hints, room(used), priority, first_to_go);
    }
    let mut spans: Vec<Span> = Vec::with_capacity(pills.len() * 4 + hints.len() * 4 + 4);
    for (i, pill) in pills.into_iter().enumerate().filter(|(i, _)| kept[*i]) {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        spans.extend(widgets::pill(pill.text, pill.fill, pill.fg, pill.bold));
    }
    let mut said = None;
    if let Some((text, colour, at)) = notice.filter(|_| reserved > 0) {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(text, Style::default().fg(colour)));
        said = at;
    }

    let mut right: Vec<Span> = Vec::with_capacity(hints.len() * 4 + 4);
    let mut right_width = 0;
    for (keys, label) in hints
        .iter()
        .zip(&kept_hints)
        .filter_map(|(h, k)| k.then_some(h))
    {
        if right_width > 0 {
            right_width += 2;
            right.push(Span::raw("  "));
        }
        right_width += hint_width(keys, label);
        right.push(Span::styled(*keys, key_style));
        right.push(Span::raw(" "));
        right.push(Span::styled(label.clone(), label_style));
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
    let pad = total
        .saturating_sub(used + reserved + right_width)
        .max(PILL_GAP);
    if right_width > 0 {
        spans.push(Span::raw(" ".repeat(pad)));
        spans.extend(right);
    }

    let bar = Paragraph::new(Line::from(spans)).style(Style::default().bg(bg));
    frame.render_widget(bar, inner);
    said
}

/// The status message the Mail view's one card (below 100 columns) says on
/// the status line, with its level's colour, while its ticks run, and its
/// entry in the activity log, the latest with its text: the wider tiers
/// draw it in the activity card.
fn narrow_notice(app: &App) -> Option<(String, Color, Option<usize>)> {
    if app.view != View::Mail
        || width_tier(app.terminal_width) != Tier::Narrow
        || app.status_ticks == 0
    {
        return None;
    }
    let message = app.status_message.as_deref()?;
    let at = app
        .status_log
        .iter()
        .rposition(|entry| entry.message == message);
    let colour = at
        .and_then(|at| app.status_log.get(at))
        .map_or(theme::active().info, |entry| level_color(&entry.level));
    Some((message.to_string(), colour, at))
}

/// Below 100 columns no view draws an activity card, so the warnings and
/// errors of the log not yet seen stand in a pill, in every view: their
/// count and `(!)`, the key that opens the log, in the warning colour, the
/// error colour while an error is among them. `said` is the entry the line
/// says as its message, which needs no pill. Rank 1, beside the mode pill.
fn alert_pill(app: &App, said: Option<usize>) -> Option<StatusPill> {
    if width_tier(app.terminal_width) != Tier::Narrow {
        return None;
    }
    let (count, error) = app.unseen_alerts(said);
    if count == 0 {
        return None;
    }
    let t = theme::active();
    let fill = if error { t.error } else { t.warning };
    let text = format!(" {} {count} (!) ", glyphs::ACTIVITY_ALERT.get());
    Some(StatusPill::new(text, fill, t.ink, 1))
}

/// The cells of one `keys` + label pair.
fn hint_width(keys: &str, label: &str) -> usize {
    display_width(keys) + 1 + display_width(label)
}

/// Which of `hints` stand on a line of `room` cells, two cells apart: taken
/// by their rank in `priority`, a key of no rank after every ranked one and
/// the earlier before the later, `first_to_go` after them all, until the
/// next does not fit.
fn hints_that_fit(
    hints: &[Hint],
    room: usize,
    priority: &[&str],
    first_to_go: Option<&str>,
) -> Vec<bool> {
    let rank = |keys: &str| {
        if first_to_go == Some(keys) {
            return priority.len() + 1;
        }
        priority
            .iter()
            .position(|ranked| *ranked == keys)
            .unwrap_or(priority.len())
    };
    let mut order: Vec<usize> = (0..hints.len()).collect();
    order.sort_by_key(|&i| (rank(hints[i].0), i));
    let mut kept = vec![false; hints.len()];
    let mut width = 0;
    for i in order {
        let (keys, label) = &hints[i];
        let next = width + usize::from(width > 0) * 2 + hint_width(keys, label);
        if next > room {
            break;
        }
        width = next;
        kept[i] = true;
    }
    kept
}

/// How many of the events the Calendar view shows wait for the user's
/// answer (`needs-action`), each counted once however many days it covers.
fn to_answer(app: &App) -> usize {
    let cv = &app.calendar_view;
    let mut waiting: Vec<usize> = cv
        .entries
        .iter()
        .map(|entry| entry.event)
        .filter(|&i| {
            cv.events
                .get(i)
                .is_some_and(|e| e.own_response == "needs-action")
        })
        .collect();
    waiting.sort_unstable();
    waiting.dedup();
    waiting.len()
}

/// The pill of the active account's last sync: green with its time, in the
/// zone the TUI shows its times in, when it went through, red when it
/// failed, none before the first one has reported. A sync under way leaves
/// the last one's pill standing.
fn sync_pill(app: &App) -> Option<StatusPill> {
    let t = theme::active();
    let (glyph, label, fill) = match &app.accounts.get(app.active_account)?.sync_health {
        SyncHealth::Unknown => return None,
        SyncHealth::Ok { at } => {
            let time = at.with_timezone(&app.calendar_view.zone).format("%H:%M");
            (glyphs::SYNC_DONE, format!("synced {time}"), t.success)
        }
        SyncHealth::Failed { .. } => (glyphs::SYNC_FAILED, "sync failed".to_string(), t.error),
    };
    Some(StatusPill::new(
        format!(" {}{label} ", glyph.lead()),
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

    /// A terminal wide enough for every hint of the mail and calendar
    /// fixtures, where the pills that repeat a card (the list position,
    /// the week) stand beside them.
    const WIDE: u16 = 160;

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
    /// lists, in its order: a `KEYMAP` row with no keys to show is no hint,
    /// and `ga` is left out with one account, where it runs nothing. A
    /// leader with nothing to list shows its badge alone.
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
    /// short for both, whole hints are left out, the others keep their
    /// order, no marker stands for the missing ones, and the view keys stay.
    #[test]
    fn the_hints_are_cut_before_the_view_keys() {
        for (fixture, _) in OTHER_VIEWS {
            let keys = VIEW_KEYS;
            let whole = before_the_view_keys(&hint_row_at(&mut fixture(), 300), keys);
            let all: Vec<&str> = whole.split("  ").collect();
            for width in [gf::WIDTH, 100, 80, 60] {
                let row = hint_row_at(&mut fixture(), width);
                assert!(!row.contains('…'), "{width}: no marker: {row}");
                let shown = before_the_view_keys(&row, keys);
                let mut rest = all.iter();
                for hint in shown.split("  ").filter(|hint| !hint.is_empty()) {
                    assert!(
                        rest.any(|whole| whole == &hint),
                        "{width}: {hint:?} is not a whole hint in its place: {row}"
                    );
                }
            }
            let narrow = hint_row_at(&mut fixture(), 80);
            assert!(
                before_the_view_keys(&narrow, keys).len() < whole.len(),
                "80 columns leave hints out: {narrow}"
            );
        }
    }

    /// On a 60-column line the mode pill and the view keys stay, the
    /// hints between them are the two most telling that fit, and nothing
    /// runs into the pills or off the line (PERSO-429).
    #[test]
    fn a_60_column_line_keeps_the_view_keys_and_cuts_the_hints() {
        let row = hint_row_at(&mut gf::mail_fixture(), 60);
        assert!(row.starts_with(" [ MAIL ]   "), "{row}");
        assert_eq!(
            hints_of(&row).trim(),
            format!("j/k Navigate  Enter Read  {VIEW_KEYS}"),
            "{row}"
        );
        assert!(row.ends_with(&format!("  {VIEW_KEYS} ")), "{row}");
        assert_eq!(row.chars().count(), 60, "{row}");
    }

    /// The contacts view's hints give way in its own order (PERSO-429):
    /// `r Refresh` first, then `v vCard` and `c Copy`, and `Enter / n
    /// Compose`, the view's main action, only after them.
    #[test]
    fn the_contacts_hints_keep_compose_until_after_vcard_and_refresh() {
        let hints_at = |width: u16| {
            let row = hint_row_at(&mut gf::contacts_fixture(), width);
            before_the_view_keys(&row, VIEW_KEYS)
                .split("  ")
                .filter(|hint| !hint.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        let mut shown = hints_at(300);
        let mut gone = Vec::new();
        for width in (40..300).rev() {
            let now = hints_at(width);
            gone.extend(shown.iter().filter(|hint| !now.contains(hint)).cloned());
            shown = now;
        }
        assert_eq!(
            gone,
            [
                "r Refresh",
                "v vCard",
                "c Copy",
                "Enter / n Compose",
                "/ Search",
                "j/k Navigate"
            ],
            "the order the hints give way in"
        );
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
        let buffer = render_buffer(&mut app, WIDE, gf::HEIGHT);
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
        let w = WIDE;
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
        assert!(hint_row_at(&mut app, WIDE).contains("[ 1/5 ]"));
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        assert!(hint_row_at(&mut app, WIDE).contains("[ 3/5 ]"));
        for mut app in [gf::contacts_fixture(), gf::calendar_fixture()] {
            let row = hint_row_at(&mut app, WIDE);
            assert!(!row.contains("/5 ]"), "{row}");
        }
    }

    /// The open message's place in its conversation stands after the
    /// mailbox pill, oldest first, and the reader title says it in words
    /// (PERSO-429): the third of five, whatever their row ids.
    #[test]
    fn the_third_of_five_reads_3_of_5_in_the_title_and_3_5_in_the_pill() {
        let mut app = gf::mail_fixture();
        app.prime_thread_position(1, &[40, 12, 1, 50, 3]);
        let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
        let text = gf::text_rows(&buffer);
        assert!(
            text.contains("message \u{b7} 3 of 5 in conversation "),
            "{text}"
        );
        let row = gf::row_text(&buffer, gf::HEIGHT - 1);
        let mailbox = row.find(" Inbox ]").expect(&row);
        let pill = row.find("[ 3/5 ]").expect(&row);
        assert!(mailbox < pill, "{row}");
    }

    /// A message alone in its conversation shows no counter in either place.
    #[test]
    fn a_lone_message_shows_no_counter() {
        for prime in [false, true] {
            let mut app = gf::mail_fixture();
            if prime {
                app.prime_thread_position(1, &[1]);
            }
            let buffer = render_buffer(&mut app, gf::WIDTH, gf::HEIGHT);
            let text = gf::text_rows(&buffer);
            assert!(!text.contains(" of 1"), "{text}");
            assert!(!text.contains("in conversation"), "{text}");
            assert!(text.contains("message "), "{text}");
        }
    }

    /// In a conversation list the place comes from the members the list
    /// holds, no call made: the cursor's member of three, oldest first.
    #[test]
    fn the_conversation_pill_counts_the_expanded_members() {
        let mut app = gf::conversation_app();
        // The members are listed newest first: rows 21, 22, 23.
        app.list_index = 3;
        assert!(hint_row(&mut app).contains("[ 2/3 ]"));
        app.list_index = 2;
        assert!(hint_row(&mut app).contains("[ 3/3 ]"));
    }

    /// The status line counts in one notation, the list card's foot's
    /// `i/n`: the place in the conversation (the second of three) and the
    /// list position (the fourth of eight rows) both read with a slash, and
    /// no pill spells `of`.
    #[test]
    fn the_status_line_counts_as_the_list_foot_does() {
        let mut app = gf::conversation_app();
        app.list_index = 3;
        let row = hint_row_at(&mut app, 220);
        assert!(row.contains("[ 2/3 ]"), "the place: {row}");
        assert!(row.contains("[ 4/8 ]"), "the list position: {row}");
        assert!(!row.contains(" of "), "one notation: {row}");
    }

    /// The conversation pill gives way before the mailbox. The list
    /// position gives way to the hints before either.
    #[test]
    fn the_conversation_pill_gives_way_before_the_mailbox() {
        let mut app = gf::mail_fixture();
        app.prime_thread_position(1, &[40, 12, 1, 50, 3]);
        let full = hint_row_at(&mut app, 160);
        assert!(full.contains("[ 3/5 ]"), "{full}");
        // A long profile name crowds the line on the medium tier, the
        // narrowest that shows the mailbox at all.
        app.profile = Some("a-profile-name-long-enough-to-crowd-the-line".to_string());
        let rows: Vec<String> = (crate::app::MEDIUM_MIN_WIDTH..160)
            .rev()
            .map(|width| hint_row_at(&mut app, width))
            .collect();
        assert!(
            rows.iter()
                .any(|row| !row.contains("[ 3/5 ]") && row.contains(" Inbox ]")),
            "the pill gives way while the mailbox stays"
        );
        for row in &rows {
            if row.contains("[ 3/5 ]") {
                assert!(row.contains(" Inbox ]"), "{row}");
            }
        }
    }

    /// The sync pill says what the active account's last sync did: green
    /// with its time when it went through, an `Ok` at 08:40 UTC reading
    /// 09:40 in Europe/Berlin, red when it failed, and nothing before the
    /// first one has reported.
    #[test]
    fn the_sync_pill_reports_the_active_accounts_last_sync() {
        use mp_core::sync_health::SyncHealth;
        let t = crate::theme::active();
        let at = at_0840_utc();
        let cases = [
            (SyncHealth::Unknown, None),
            (
                SyncHealth::Ok { at },
                Some((glyphs::SYNC_DONE.rich, "synced 09:40", t.success)),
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
            app.calendar_view.zone = "Europe/Berlin".parse().unwrap();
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

    /// 08:40 UTC on a winter day: 09:40 in Europe/Berlin, 03:40 in New York.
    fn at_0840_utc() -> chrono::DateTime<chrono::Local> {
        "2026-11-30T08:40:00Z"
            .parse::<chrono::DateTime<chrono::Utc>>()
            .unwrap()
            .with_timezone(&chrono::Local)
    }

    /// `app` with one account whose last sync ended in `health`.
    fn with_health(mut app: App, health: mp_core::sync_health::SyncHealth) -> App {
        let mut account = crate::app::AccountState::new(app.account_config.clone());
        account.sync_health = health;
        app.accounts = vec![account];
        app
    }

    /// The sync time is read in the zone the TUI shows its times in, not
    /// the host's: the same instant reads 03:40 in New York.
    #[test]
    fn the_sync_time_follows_the_tuis_zone() {
        use mp_core::sync_health::SyncHealth;
        let mut app = with_health(gf::mail_fixture(), SyncHealth::Ok { at: at_0840_utc() });
        app.calendar_view.zone = "America/New_York".parse().unwrap();
        let row = hint_row(&mut app);
        let pill = format!("[ {} synced 03:40 ]", glyphs::SYNC_DONE.rich);
        assert!(row.contains(&pill), "{row}");
    }

    /// A failed sync names no time: the pill says it failed, as before.
    #[test]
    fn a_failed_sync_shows_no_time() {
        use mp_core::sync_health::SyncHealth;
        let health = SyncHealth::Failed {
            reason: "timeout".into(),
            at: at_0840_utc(),
            consecutive: 1,
        };
        let mut app = with_health(gf::mail_fixture(), health);
        app.calendar_view.zone = "Europe/Berlin".parse().unwrap();
        let row = hint_row(&mut app);
        let pill = format!("[ {} sync failed ]", glyphs::SYNC_FAILED.rich);
        assert!(row.contains(&pill), "{row}");
        assert!(!row.contains("09:40") && !row.contains("synced"), "{row}");
    }

    /// The fixture's week with only the first `keep` of its invitations
    /// still waiting for an answer, the others accepted.
    fn week_with_invitations(keep: usize) -> App {
        let mut app = gf::calendar_week_app();
        let waiting = app
            .calendar_view
            .events
            .iter_mut()
            .filter(|event| event.own_response == "needs-action");
        for event in waiting.skip(keep) {
            event.own_response = "accepted".into();
        }
        app
    }

    /// The pill counting the shown week's invitations waiting for an answer.
    fn to_answer(n: usize) -> String {
        format!("[ {} {n} to answer ]", glyphs::INVITE.rich)
    }

    /// One invitation waiting in the shown week reads `1 to answer` in an
    /// orange pill after the week's; none shows no pill.
    #[test]
    fn the_calendar_counts_the_weeks_invitations_to_answer() {
        let t = crate::theme::active();
        let buffer = render_buffer(&mut week_with_invitations(1), WIDE, gf::HEIGHT);
        let row = gf::row_text(&buffer, gf::HEIGHT - 1);
        let week = row.find("[ week 32 ]").expect(&row);
        let at = row.find(&to_answer(1)).expect(&row);
        assert!(week < at, "{row}");
        let x = row[..at].chars().count() as u16 + 2;
        let cell = &buffer[(x, gf::HEIGHT - 1)];
        assert_eq!((cell.bg, cell.fg), (t.signal, t.ink), "{row}");

        let row = hint_row_at(&mut week_with_invitations(0), WIDE);
        assert!(row.contains("[ week 32 ]"), "{row}");
        assert!(!row.contains("to answer"), "{row}");

        let row = hint_row_at(&mut week_with_invitations(3), WIDE);
        assert!(row.contains(&to_answer(3)), "{row}");
    }

    /// The week and to-answer pills are the Calendar view's alone.
    #[test]
    fn the_mail_view_shows_no_week_or_to_answer_pill() {
        let mut app = week_with_invitations(3);
        app.view = View::Mail;
        let row = hint_row(&mut app);
        assert!(
            !row.contains("week ") && !row.contains("to answer"),
            "{row}"
        );
    }

    /// The week pill names the week the grid shows and follows `l` and `h`.
    #[test]
    fn the_week_pill_follows_h_and_l() {
        let mut app = gf::calendar_week_app();
        assert!(hint_row_at(&mut app, WIDE).contains("[ week 32 ]"));
        app.handle_key(KeyEvent::from(KeyCode::Char('l')));
        let row = hint_row_at(&mut app, WIDE);
        assert!(row.contains("[ week 33 ]"), "{row}");
        app.handle_key(KeyEvent::from(KeyCode::Char('h')));
        app.handle_key(KeyEvent::from(KeyCode::Char('h')));
        let row = hint_row_at(&mut app, WIDE);
        assert!(row.contains("[ week 31 ]"), "{row}");
    }

    /// On a short line the week pill gives way first, then the to-answer
    /// pill, then the sync pill, the reminders after it; the pills never
    /// run into the hints, and at 80 columns the view keys still close the
    /// line.
    #[test]
    fn the_calendar_pills_give_way_week_first() {
        use mp_core::sync_health::SyncHealth;
        let mut app = with_health(
            week_with_invitations(1),
            SyncHealth::Ok { at: at_0840_utc() },
        );
        app.calendar_view.zone = "Europe/Berlin".parse().unwrap();
        app.profile = Some("demo".to_string());
        app.reminders = vec![reminder(), reminder()];
        let reminders = format!("[ {} 2 (R) ]", glyphs::REMINDER.rich);
        let sync = format!("[ {} synced 09:40 ]", glyphs::SYNC_DONE.rich);
        let (mut answer_alone, mut sync_alone) = (false, false);
        for width in 40..=160 {
            let row = hint_row_at(&mut app, width);
            let week = row.contains("[ week 32 ]");
            let answer = row.contains(&to_answer(1));
            let synced = row.contains(&sync);
            assert!(!week || answer, "{width}: {row}");
            assert!(!answer || synced, "{width}: {row}");
            assert!(!synced || row.contains(&reminders), "{width}: {row}");
            answer_alone |= answer && !week;
            sync_alone |= synced && !answer;
            assert_eq!(row.chars().count(), usize::from(width), "{row}");
            if row.contains("Views") {
                assert!(hints_of(&row).starts_with("   "), "{width}: {row}");
            }
        }
        assert!(answer_alone && sync_alone, "each pill gives way on its own");
        let full = hint_row_at(&mut app, 200);
        assert!(full.contains("[ week 32 ]"), "{full}");
        let row = hint_row_at(&mut app, 80);
        assert!(row.ends_with(&format!("  {VIEW_KEYS} ")), "{row}");
        assert!(hints_of(&row).starts_with("   "), "{row}");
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
    /// others and the view keys still close the line at 80 columns, where
    /// the list card shows the mailbox and the position, and the most
    /// telling hint keeps its place between them.
    #[test]
    fn the_view_keys_stay_beside_the_profile_and_the_reminders() {
        let mut app = gf::mail_fixture();
        app.profile = Some("demo".to_string());
        app.reminders = vec![reminder(), reminder()];
        let row = hint_row_at(&mut app, 80);
        let clock = glyphs::REMINDER.rich;
        assert!(
            row.starts_with(&format!(" [ MAIL ] [ profile demo ] [ {clock} 2 (R) ]   ")),
            "{row}"
        );
        assert!(!row.contains("Inbox") && !row.contains("1/5"), "{row}");
        assert!(hints_of(&row).trim().starts_with("j/k Navigate  "), "{row}");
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

    /// The app with the active account's last sync gone through, so the
    /// status line carries its green pill.
    fn synced(mut app: App) -> App {
        let mut account = crate::app::AccountState::new(app.account_config.clone());
        account.sync_health = mp_core::sync_health::SyncHealth::Ok { at: at_0840_utc() };
        app.accounts = vec![account];
        app
    }

    /// On every tier, in every reading pane, with or without the profile
    /// and the reminders, each hint on the line is a whole `keys` + label
    /// pair: one that does not fit is left out entirely, and no marker
    /// stands in for it (PERSO-429). The line still ends on the view keys.
    #[test]
    fn no_hint_is_cut_at_80_120_or_160_columns() {
        use crate::app::{hint_bindings, Focus};
        let whole: Vec<String> = [KeyCtx::Sidebar, KeyCtx::List, KeyCtx::Headers]
            .into_iter()
            .chain([KeyCtx::Preview, KeyCtx::Message, KeyCtx::Global])
            .flat_map(hint_bindings)
            .map(|kb| format!("{} {}", kb.keys, kb.hint_label()))
            .chain([VIEW_KEYS.to_string()])
            .collect();
        let mut wrong = Vec::new();
        for focus in [Focus::Sidebar, Focus::List, Focus::Headers, Focus::Preview] {
            for crowded in [false, true] {
                for width in [80, 120, 160] {
                    let mut app = synced(gf::mail_fixture());
                    app.focus = focus;
                    if crowded {
                        app.profile = Some("demo".to_string());
                        app.reminders = vec![reminder(), reminder()];
                    }
                    let row = hint_row_at(&mut app, width);
                    let hints: Vec<&str> = hints_of(&row)
                        .split("  ")
                        .map(str::trim)
                        .filter(|hint| !hint.is_empty())
                        .collect();
                    let cut: Vec<&&str> = hints
                        .iter()
                        .filter(|hint| !whole.iter().any(|w| w == **hint))
                        .collect();
                    if !cut.is_empty() || hints.last() != Some(&VIEW_KEYS) {
                        wrong.push(format!("{focus:?} {crowded} {width}: {}", row.trim_end()));
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "cut hints:\n{}", wrong.join("\n"));
    }

    /// The narrow status line is the short one of the narrow figure
    /// (cards-05): the mode and the sync pill, the list card showing the
    /// mailbox and the position, then the keys that matter most on one
    /// card, moving, reading and the palette that finds the rest.
    #[test]
    fn the_narrow_status_line_is_short() {
        let (w, _) = gf::CARDS_NARROW;
        let row = hint_row_at(&mut synced(gf::mail_fixture()), w);
        let done = glyphs::SYNC_DONE.rich;
        assert!(
            row.starts_with(&format!(" [ MAIL ] [ {done} synced 09:40 ]   ")),
            "{row}"
        );
        assert_eq!(
            hints_of(&row).trim(),
            format!("j/k Navigate  Enter Read  : Palette  {VIEW_KEYS}"),
            "{row}"
        );
        assert_eq!(row.chars().count(), usize::from(w), "{row}");
    }

    /// Hints give way from the least telling: a wide line keeps moving,
    /// reading and the palette, and leaves out the keys of no rank from the
    /// end of the line first, in the order the line shows them.
    #[test]
    fn the_hints_give_way_from_the_least_telling() {
        let row = hint_row_at(&mut synced(gf::mail_fixture()), 160);
        let hints = hints_of(&row);
        for kept in [
            "j/k Navigate",
            "Enter Read",
            ": Palette",
            "r Reply",
            "a Archive",
        ] {
            assert!(hints.contains(kept), "{kept:?} kept: {row}");
        }
        assert!(
            !hints.contains("Esc Back"),
            "the last unranked goes first: {row}"
        );
        let at = |hint: &str| hints.find(hint).unwrap_or(usize::MAX);
        assert!(
            at("j/k") < at("Enter") && at("Enter") < at(": Palette"),
            "{row}"
        );
    }

    /// The help overlay's status line names its own keys beside its badge,
    /// undimmed like the palette's: scroll, filter, close, and while the
    /// filter takes the keys, keep it or clear it.
    #[test]
    fn the_help_overlay_names_its_own_keys() {
        let t = crate::theme::active();
        for width in [80, 120, 160] {
            let mut app = gf::help_overlay_app();
            let buffer = render_buffer(&mut app, width, gf::HEIGHT);
            let y = gf::HEIGHT - 1;
            let row = gf::row_text(&buffer, y);
            assert!(row.starts_with(" [ HELP ]"), "{row}");
            assert_eq!(
                hints_of(&row).trim(),
                "j/k Scroll  / Filter  Esc Close",
                "{width}: {row}"
            );
            let x = row.find("Esc Close").unwrap() as u16;
            let x = row[..usize::from(x)].chars().count() as u16;
            let key = &buffer[(x, y)];
            assert_eq!(key.fg, t.text, "{width}: a key is text");
            assert!(key.modifier.contains(Modifier::BOLD), "{width}: and bold");
            assert_eq!(
                buffer[(x + 4, y)].fg,
                t.text_muted,
                "{width}: a label is muted"
            );
        }
        let mut app = gf::help_overlay_app();
        app.handle_key(KeyEvent::from(KeyCode::Char('/')));
        let row = hint_row(&mut app);
        assert_eq!(hints_of(&row).trim(), "Enter Keep  Esc Clear", "{row}");
    }

    /// The list position repeats the list card's foot, so it gives way
    /// before any key hint: at 160 columns the open conversation keeps its
    /// `3/3` pill without it, and one column more brings `Esc Back` back.
    #[test]
    fn the_list_position_gives_way_before_a_hint() {
        let mut app = gf::conversation_app();
        let row = hint_row_at(&mut app, 160);
        assert!(row.contains("[ 3/3 ]"), "{row}");
        assert!(!row.contains("/8 ]"), "the position gives way: {row}");
        let row = hint_row_at(&mut app, 161);
        assert!(row.contains("[ 3/3 ]"), "{row}");
        assert!(hints_of(&row).contains("Esc Back  : Palette"), "{row}");
        assert!(!row.contains("/8 ]"), "{row}");
    }

    /// The week pill repeats the week card's title, so it gives way before
    /// any key hint, while the to-answer pill stays: at 140 columns every
    /// hint of the 160-column line stands.
    #[test]
    fn the_week_pill_gives_way_before_a_hint() {
        let mut app = gf::calendar_week_app();
        let full = hint_row_at(&mut app, 160);
        assert!(full.contains("[ week 32 ]"), "{full}");
        let row = hint_row_at(&mut app, 140);
        assert!(!row.contains("week 32"), "{row}");
        assert!(row.contains(&to_answer(3)), "{row}");
        assert_eq!(hints_of(&row).trim(), hints_of(&full).trim(), "{row}");
    }

    /// The icon of a pill stands one cell from its text, as in the mockup.
    #[test]
    fn a_pill_icon_stands_one_space_from_its_text() {
        let row = hint_row(&mut gf::calendar_week_app());
        let icon = glyphs::INVITE.rich;
        assert!(row.contains(&format!("[ {icon} 3 to answer ]")), "{row}");
        let row = hint_row(&mut gf::mail_fixture());
        assert!(
            row.contains(&format!("[ {} Inbox ]", glyphs::MAILBOX_INBOX.rich)),
            "{row}"
        );
    }

    /// On one card (below 100 columns) no activity card is drawn, so the
    /// latest status message stands on the status line while it lasts, in
    /// its level's colour, and leaves with it (PERSO-429).
    #[test]
    fn the_narrow_status_line_says_the_latest_message_while_it_lasts() {
        use crate::app::StatusLevel;
        let t = crate::theme::active();
        let mut app = synced(gf::mail_fixture());
        app.set_status_level("Archive failed: boom".to_string(), StatusLevel::Error);
        let buffer = render_buffer(&mut app, 80, 24);
        let row = gf::row_text(&buffer, 23);
        assert!(row.starts_with(" [ MAIL ]"), "{row}");
        let at = row.find("Archive failed: boom").expect(&row);
        let x = row[..at].chars().count() as u16;
        assert_eq!(buffer[(x, 23)].fg, t.error, "{row}");
        assert!(row.contains(VIEW_KEYS), "the view keys stay: {row}");
        // At 160 columns the activity card says it; the line keeps its keys.
        let row = hint_row_at(&mut app, 160);
        assert!(!row.contains("Archive failed"), "{row}");
        while app.status_ticks > 0 {
            app.tick_status();
        }
        let row = gf::row_text(&render_buffer(&mut app, 80, 24), 23);
        assert!(
            !row.contains("Archive failed"),
            "gone once it expires: {row}"
        );
    }

    /// `!` on one card, where no activity card is drawn, opens the activity
    /// log instead (PERSO-429); from 100 columns up it still toggles the
    /// card.
    #[test]
    fn bang_on_one_card_opens_the_activity_log() {
        let mut app = gf::mail_fixture();
        app.push_status("Synced".to_string(), crate::app::StatusLevel::Success);
        render_buffer(&mut app, 80, 24);
        app.handle_key(KeyEvent::from(KeyCode::Char('!')));
        assert!(matches!(app.overlay, Overlay::Activity));
        assert!(app.show_activity_log, "the card's flag is left alone");
        let text = gf::text_rows(&render_buffer(&mut app, 80, 24));
        assert!(text.contains("Activity Log (1)"), "{text}");
        let mut app = gf::mail_fixture();
        render_buffer(&mut app, 120, 40);
        app.handle_key(KeyEvent::from(KeyCode::Char('!')));
        assert!(matches!(app.overlay, Overlay::None));
        assert!(!app.show_activity_log);
    }

    /// A daemon health check landed as the drain lands it: in the activity
    /// log only, never on the status line.
    fn land(app: &mut App, status: mp_protocol::diagnostic::CheckStatus, detail: &str) {
        let check = mp_protocol::diagnostic::HealthCheck {
            name: "calendar:work".to_string(),
            status,
            detail: detail.to_string(),
        };
        crate::events::land_check(app, &check);
    }

    /// The narrow status line of `app` at 80 by 24, and the fill of its
    /// warning pill when one stands, read from its `(!)`.
    fn alert_pill(app: &mut App) -> (String, Option<ratatui::style::Color>) {
        let buffer = render_buffer(app, 80, 24);
        let row = gf::row_text(&buffer, 23);
        let fill = row.find("(!)").map(|at| {
            let x = row[..at].chars().count() as u16;
            buffer[(x, 23)].bg
        });
        (row, fill)
    }

    /// On one card no activity card is drawn, so a warning that went only
    /// to the log raises a pill in the theme's warning colour that names
    /// the key to read it, and its sentence stays off the line: a check the
    /// user did not ask for never takes the status line (PERSO-429).
    #[test]
    fn a_health_warning_on_one_card_raises_the_pill_and_says_nothing() {
        use mp_protocol::diagnostic::CheckStatus;
        let t = crate::theme::active();
        let mut app = synced(gf::mail_fixture());
        land(&mut app, CheckStatus::Warn, "calendar needs a re-login");
        assert_eq!(app.status_message, None);
        let (row, fill) = alert_pill(&mut app);
        let glyph = glyphs::ACTIVITY_ALERT.get();
        assert!(row.contains(&format!("[ {glyph} 1 (!) ]")), "{row}");
        assert_eq!(fill, Some(t.warning), "{row}");
        assert!(!row.contains("re-login"), "no message: {row}");
        assert!(row.contains(VIEW_KEYS), "{row}");
    }

    /// The pill stands at 80 columns beside the mode pill, the sync pill
    /// and a running status message, and a message too long for the line
    /// is cut before the pill gives way.
    #[test]
    fn the_alert_pill_stands_beside_the_sync_pill_and_a_message() {
        use mp_protocol::diagnostic::CheckStatus;
        let mut app = synced(gf::mail_fixture());
        land(&mut app, CheckStatus::Warn, "calendar needs a re-login");
        app.set_status("Archived 1 message".to_string());
        let (row, _) = alert_pill(&mut app);
        assert!(row.starts_with(" [ MAIL ]"), "{row}");
        assert!(row.contains("1 (!) ]"), "{row}");
        assert!(row.contains("synced 09:40"), "{row}");
        assert!(row.contains("Archived 1 message"), "{row}");
        assert!(row.contains(VIEW_KEYS), "{row}");
        app.set_status("Moved 12 messages to Archive and marked them read".repeat(2));
        let (row, _) = alert_pill(&mut app);
        assert!(row.contains("1 (!) ]"), "a long message is cut: {row}");
        assert!(row.contains("Moved 12"), "{row}");
    }

    /// From 66 to 76 columns a running message is cut so the mode pill, the
    /// warning pill and the sync pill all stand beside it and the view keys
    /// (PERSO-429). Narrower, where the message would keep less than a word
    /// or two, the sync pill gives way to it as before.
    #[test]
    fn a_running_message_is_cut_before_the_sync_pill_gives_way() {
        use mp_protocol::diagnostic::CheckStatus;
        let mut app = synced(gf::mail_fixture());
        land(&mut app, CheckStatus::Warn, "calendar needs a re-login");
        app.set_status("Synced poppins: 2 new".to_string());
        let mut wrong = Vec::new();
        for width in 66..=76 {
            let row = hint_row_at(&mut app, width);
            let whole = row.starts_with(" [ MAIL ]")
                && row.contains("1 (!) ]")
                && row.contains("synced 09:40")
                && row.contains("Synced po")
                && row.trim_end().ends_with(VIEW_KEYS);
            if !whole {
                wrong.push(format!("{width}: {}", row.trim_end()));
            }
        }
        assert!(wrong.is_empty(), "a pill gave way:\n{}", wrong.join("\n"));
        let row = hint_row_at(&mut app, 60);
        assert!(row.contains("1 (!) ]"), "{row}");
        assert!(row.contains("Synced poppins: 2 new"), "{row}");
        assert!(!row.contains("synced 09:40"), "{row}");
    }

    /// The message is cut for the sync pill only where every pill ranked
    /// ahead of it stands too: a profile pill too wide to stand beside them
    /// leaves the message whole from 66 to 76 columns, where cutting it
    /// would show no pill more (PERSO-429).
    #[test]
    fn a_message_is_not_cut_for_pills_that_cannot_stand() {
        use mp_protocol::diagnostic::CheckStatus;
        let mut app = synced(gf::mail_fixture());
        land(&mut app, CheckStatus::Warn, "calendar needs a re-login");
        app.set_status("Synced poppins: 2 new".to_string());
        app.profile = Some("personal".to_string());
        let mut wrong = Vec::new();
        for width in 66..=76 {
            let row = hint_row_at(&mut app, width);
            let whole = row.contains("1 (!) ]") && row.contains("Synced poppins: 2 new");
            if !whole {
                wrong.push(format!("{width}: {}", row.trim_end()));
            }
        }
        assert!(wrong.is_empty(), "cut for nothing:\n{}", wrong.join("\n"));
    }

    /// A waiting reminder or a short profile, ranked ahead of the sync pill,
    /// gets its room too when the message is cut: the line keeps both pills
    /// beside the warning pill and a message of a word or two (PERSO-429).
    #[test]
    fn a_message_is_cut_so_the_pills_ahead_of_sync_stand_too() {
        use mp_protocol::diagnostic::CheckStatus;
        let reminders = format!("[ {} 1 (R) ]", glyphs::REMINDER.rich);
        for (profile, reminded, width, pill) in [
            (None, true, 80, reminders.as_str()),
            (Some("demo"), false, 86, "[ profile demo ]"),
        ] {
            let mut app = synced(gf::mail_fixture());
            land(&mut app, CheckStatus::Warn, "calendar needs a re-login");
            app.set_status("Synced poppins: 2 new".to_string());
            app.profile = profile.map(str::to_string);
            if reminded {
                app.reminders = vec![reminder()];
            }
            let row = hint_row_at(&mut app, width);
            assert!(row.contains("1 (!) ]"), "{width}: {row}");
            assert!(row.contains(pill), "{width}: {row}");
            assert!(row.contains("synced 09:40"), "{width}: {row}");
            assert!(row.contains("Synced po"), "{width}: {row}");
            assert!(row.trim_end().ends_with(VIEW_KEYS), "{width}: {row}");
            let row = hint_row_at(&mut app, 70);
            assert!(row.contains("Synced poppins: 2 new"), "70, whole: {row}");
        }
    }

    /// `!` opens the activity log, which shows the warning, and the pill is
    /// gone once the log closes.
    #[test]
    fn bang_reads_the_log_and_clears_the_pill() {
        use mp_protocol::diagnostic::CheckStatus;
        let mut app = synced(gf::mail_fixture());
        land(&mut app, CheckStatus::Warn, "calendar needs a re-login");
        let (row, _) = alert_pill(&mut app);
        assert!(row.contains("1 (!)"), "{row}");
        app.handle_key(KeyEvent::from(KeyCode::Char('!')));
        assert!(matches!(app.overlay, Overlay::Activity));
        let text = gf::text_rows(&render_buffer(&mut app, 80, 24));
        assert!(text.contains("re-login"), "{text}");
        app.handle_key(KeyEvent::from(KeyCode::Esc));
        assert!(matches!(app.overlay, Overlay::None));
        let (row, fill) = alert_pill(&mut app);
        assert_eq!(fill, None, "seen: {row}");
    }

    /// Information, success and progress lines raise no pill: only a
    /// warning or an error asks to be read.
    #[test]
    fn an_info_line_raises_no_pill() {
        use crate::app::StatusLevel;
        let mut app = synced(gf::mail_fixture());
        for level in [
            StatusLevel::Info,
            StatusLevel::Success,
            StatusLevel::Progress,
        ] {
            app.push_status("Synced 3 messages".to_string(), level);
        }
        let (row, fill) = alert_pill(&mut app);
        assert_eq!(fill, None, "{row}");
        app.push_status("Sync is slow".to_string(), StatusLevel::Warning);
        let (row, fill) = alert_pill(&mut app);
        assert!(row.contains("1 (!)"), "a warning raises it: {row}");
        assert_eq!(fill, Some(crate::theme::active().warning), "{row}");
    }

    /// Below 100 columns the Calendar view says no status message, so an
    /// action that failed there raises the pill at once, in the error
    /// colour, and it still stands back in Mail once the message's time is
    /// up: the line never said it (PERSO-429).
    #[test]
    fn a_failed_calendar_action_on_one_card_raises_the_pill_there_and_in_mail() {
        use crate::app::StatusLevel;
        let t = crate::theme::active();
        let mut app = synced(gf::calendar_fixture());
        app.set_status_level(
            "Could not create the event; n reopens the event form".to_string(),
            StatusLevel::Error,
        );
        let (row, fill) = alert_pill(&mut app);
        assert!(row.contains("1 (!)"), "calendar: {row}");
        assert_eq!(fill, Some(t.error), "calendar: {row}");
        assert!(!row.contains("reopens"), "calendar says no message: {row}");
        app.status_ticks = 0;
        app.switch_view(View::Mail);
        let (row, fill) = alert_pill(&mut app);
        assert!(row.contains("1 (!)"), "mail: {row}");
        assert_eq!(fill, Some(t.error), "mail: {row}");
    }

    /// In the Mail view below 100 columns an error of the user's own action
    /// is said on the status line, with no pill beside it, and once the
    /// line has said it no pill follows when it fades.
    #[test]
    fn an_error_the_narrow_line_said_raises_no_pill_when_it_fades() {
        use crate::app::StatusLevel;
        let mut app = synced(gf::mail_fixture());
        app.set_status_level(
            "Could not archive: daemon unreachable".to_string(),
            StatusLevel::Error,
        );
        let (row, fill) = alert_pill(&mut app);
        assert!(row.contains("Could not archive"), "said: {row}");
        assert_eq!(fill, None, "no pill beside the message: {row}");
        app.status_ticks = 0;
        let (row, fill) = alert_pill(&mut app);
        assert!(!row.contains("Could not archive"), "faded: {row}");
        assert_eq!(fill, None, "seen on the line: {row}");
    }

    /// An overlay drawn over the status line hides the message it said: on
    /// a terminal of 16 rows the server-search panel's cleared margin takes
    /// the bottom row, so an error that lands then counts as unseen and
    /// raises the pill once the overlay closes and the message has faded.
    #[test]
    fn an_error_an_overlay_covered_on_the_line_raises_the_pill_when_it_fades() {
        use crate::app::{Overlay, StatusLevel};
        let t = crate::theme::active();
        let mut app = synced(gf::mail_fixture());
        app.overlay = Overlay::Search;
        app.set_status_level(
            "Could not archive: daemon unreachable".to_string(),
            StatusLevel::Error,
        );
        let buffer = render_buffer(&mut app, 80, 16);
        let bottom = gf::row_text(&buffer, 15);
        assert!(!bottom.contains("Could not archive"), "covered: {bottom}");
        app.overlay = Overlay::None;
        app.status_ticks = 0;
        let (row, fill) = alert_pill(&mut app);
        assert!(row.contains("1 (!)"), "{row}");
        assert_eq!(fill, Some(t.error), "{row}");
    }

    /// The pill stands in every view below 100 columns: a health check
    /// warning raises it in Contacts and Calendar as in Mail.
    #[test]
    fn a_health_warning_raises_the_pill_in_contacts_and_calendar() {
        use mp_protocol::diagnostic::CheckStatus;
        let t = crate::theme::active();
        for fixture in [gf::contacts_fixture(), gf::calendar_fixture()] {
            let mut app = synced(fixture);
            let view = app.view;
            land(&mut app, CheckStatus::Warn, "calendar needs a re-login");
            let (row, fill) = alert_pill(&mut app);
            assert!(row.contains("1 (!)"), "{view:?}: {row}");
            assert_eq!(fill, Some(t.warning), "{view:?}: {row}");
        }
    }

    /// `!` opens the activity log from each view below 100 columns, and the
    /// pill is gone once it closes.
    #[test]
    fn bang_clears_the_pill_in_every_view() {
        use mp_protocol::diagnostic::CheckStatus;
        for fixture in [
            gf::mail_fixture(),
            gf::contacts_fixture(),
            gf::calendar_fixture(),
        ] {
            let mut app = synced(fixture);
            let view = app.view;
            land(&mut app, CheckStatus::Warn, "calendar needs a re-login");
            let (row, _) = alert_pill(&mut app);
            assert!(row.contains("1 (!)"), "{view:?}: {row}");
            app.handle_key(KeyEvent::from(KeyCode::Char('!')));
            assert!(matches!(app.overlay, Overlay::Activity), "{view:?}");
            let text = gf::text_rows(&render_buffer(&mut app, 80, 24));
            assert!(text.contains("re-login"), "{view:?}: {text}");
            app.handle_key(KeyEvent::from(KeyCode::Esc));
            assert!(matches!(app.overlay, Overlay::None), "{view:?}");
            let (row, fill) = alert_pill(&mut app);
            assert_eq!(fill, None, "{view:?} seen: {row}");
        }
    }

    /// From 100 columns up the activity card shows the log, so no pill is
    /// drawn there, even with the card toggled off; a warning the card
    /// showed raises none once the terminal narrows.
    #[test]
    fn the_activity_card_shows_the_warning_so_no_pill_follows() {
        use mp_protocol::diagnostic::CheckStatus;
        let mut app = synced(gf::mail_fixture());
        app.show_activity_log = false;
        land(&mut app, CheckStatus::Warn, "calendar needs a re-login");
        for width in [100, 120, 160] {
            let row = hint_row_at(&mut app, width);
            assert!(!row.contains("(!)"), "{width}: {row}");
        }
        let (row, _) = alert_pill(&mut app);
        assert!(
            row.contains("1 (!)"),
            "the hidden card showed nothing: {row}"
        );
        app.show_activity_log = true;
        let text = gf::text_rows(&render_buffer(&mut app, 120, 40));
        assert!(text.contains("re-login"), "the card shows it: {text}");
        let (row, fill) = alert_pill(&mut app);
        assert_eq!(fill, None, "seen in the card: {row}");
    }

    /// The activity card marks seen only the entries it drew: a warning
    /// that scrolled above its rows before a frame showed it still raises
    /// the pill once the terminal narrows, while a newer one the card drew
    /// does not (PERSO-429).
    #[test]
    fn a_warning_above_the_activity_cards_rows_still_raises_the_pill() {
        use crate::app::StatusLevel;
        use mp_protocol::diagnostic::CheckStatus;
        let mut app = synced(gf::mail_fixture());
        app.show_activity_log = true;
        app.push_status(
            "Theme 'dusk' not found, using the default".to_string(),
            StatusLevel::Warning,
        );
        for n in 0..30 {
            app.push_status(format!("Synced {n} messages"), StatusLevel::Info);
        }
        land(&mut app, CheckStatus::Warn, "calendar needs a re-login");
        let text = gf::text_rows(&render_buffer(&mut app, 120, 30));
        assert!(text.contains("re-login"), "the card draws it: {text}");
        assert!(!text.contains("dusk"), "scrolled off the card: {text}");
        let (row, fill) = alert_pill(&mut app);
        assert!(row.contains("1 (!)"), "the theme warning only: {row}");
        assert_eq!(fill, Some(crate::theme::active().warning), "{row}");
    }

    /// The oldest entry the activity card takes counts as seen only when the
    /// card drew it whole: a warning that wraps over several rows and lost
    /// its first ones off the card's top still raises the pill once the
    /// terminal narrows, while the same warning drawn whole does not
    /// (PERSO-429).
    #[test]
    fn a_warning_cut_off_the_activity_cards_top_still_raises_the_pill() {
        use crate::app::StatusLevel;
        // Two rows on the card's four at 120 by 30, its first naming the
        // theme, its last ending in "colours".
        let warning = "Theme 'dusk' not found, using the default colours";
        let shown = |infos: usize| {
            let mut app = synced(gf::mail_fixture());
            app.show_activity_log = true;
            app.push_status(warning.to_string(), StatusLevel::Warning);
            for n in 0..infos {
                app.push_status(format!("Synced {n} messages"), StatusLevel::Info);
            }
            let text = gf::text_rows(&render_buffer(&mut app, 120, 30));
            let (_, fill) = alert_pill(&mut app);
            (text, fill)
        };
        let (text, fill) = shown(3);
        assert!(text.contains("colours"), "its last row is drawn: {text}");
        assert!(!text.contains("dusk"), "its first row is not: {text}");
        assert_eq!(fill, Some(crate::theme::active().warning), "{text}");
        let (text, fill) = shown(2);
        assert!(text.contains("dusk") && text.contains("colours"), "{text}");
        assert_eq!(fill, None, "drawn whole: {text}");
    }

    /// An unseen error turns the pill to the theme's error colour, and it
    /// counts the warnings beside it.
    #[test]
    fn an_unseen_error_takes_the_error_colour() {
        use mp_protocol::diagnostic::CheckStatus;
        let t = crate::theme::active();
        let mut app = synced(gf::mail_fixture());
        land(&mut app, CheckStatus::Warn, "calendar needs a re-login");
        land(&mut app, CheckStatus::Fail, "calendar unreachable");
        let (row, fill) = alert_pill(&mut app);
        assert!(row.contains("2 (!)"), "{row}");
        assert_eq!(fill, Some(t.error), "{row}");
    }

    /// A body whose reply quotes the letter it answers, past the fold.
    const QUOTING: &str = "Sounds good.\n\nOn Monday, Ada wrote:\n> one\n> two\n> three\n> four\n";

    /// `T Quotes` stands on the reader's line while its message has a quoted
    /// run to fold, folded or open; not on a body without one, nor while
    /// the list has focus.
    #[test]
    fn the_reader_hints_the_quote_fold_over_a_quoted_run() {
        use crate::app::Focus;
        let mut app = gf::mail_fixture();
        app.focus = Focus::Preview;
        app.prime_preview_body(QUOTING);
        let row = hint_row_at(&mut app, 220);
        assert!(hints_of(&row).contains("T Quotes"), "{row}");
        app.handle_key(KeyEvent::from(KeyCode::Char('T')));
        let row = hint_row_at(&mut app, 220);
        assert!(hints_of(&row).contains("T Quotes"), "open: {row}");
        app.focus = Focus::List;
        let row = hint_row_at(&mut app, 220);
        assert!(!row.contains("Quotes"), "list focus: {row}");
        let mut app = gf::mail_fixture();
        app.focus = Focus::Preview;
        app.prime_preview_body("No quote here.\n> one line\n");
        let row = hint_row_at(&mut app, 220);
        assert!(!row.contains("Quotes"), "nothing to fold: {row}");
    }
}
