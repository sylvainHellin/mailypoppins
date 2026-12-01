use std::borrow::Cow;

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

use super::super::app::{
    hint_bindings, view_switch_bindings, App, Chord, KeyAction, KeyCtx, Overlay, View,
};
use super::super::theme;
use super::util::display_width;

/// Rows the hint bar occupies: one line without a box, so the rows above
/// it are the panes'.
pub(super) const HINT_BAR_HEIGHT: u16 = 1;

/// A `keys` + label pair of the hint bar; a label is owned when it is not a
/// `KEYMAP` row's own (the event card's, PERSO-270).
type Hint = (&'static str, Cow<'static, str>);

/// herdr-style mode/hint bar (#0032): a single line showing an accent-bg mode
/// badge plus the next valid keystrokes for the current context, all derived
/// from `KEYMAP`. When a leader prefix is pending it shows that prefix's
/// continuations instead, making the previously-invisible leader
/// discoverable (Space -> the `m/c/a` view switch; `g` -> `gm`, `gt`). The
/// event card's keys depend on its event, so they come from the card rather
/// than `KEYMAP` (PERSO-270). Overlay contexts with their own inline chips
/// (confirm, pickers, compose, ...) render no hint bar (`key_context()`
/// returns `None`), and neither does a text input that holds the keyboard
/// (the mail filter, a prompt of the list, the contacts search). The line
/// ends on the keys that change the view ([`view_hint`]), the only place the
/// other views are named.
pub(super) fn render_hint_bar(app: &App, frame: &mut Frame, area: Rect) {
    let bg = theme::active().bg;
    // The panes' background, so the bottom of the screen does not read as a
    // foreign slab of colour.
    frame.render_widget(Block::default().style(Style::default().bg(bg)), area);
    // The line starts where a pane's text does, one cell inside the column
    // the pane borders stand in, and ends as far from the other side.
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
    let profile = app.profile.as_ref().map(|name| {
        let text = format!("profile {name} ");
        let width = display_width(&text) + 1;
        let spans = [
            Span::styled(
                text,
                Style::default()
                    .fg(theme::active().warning)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ", Style::default().bg(bg)),
        ];
        (spans, width)
    });

    // Only the profile, or an empty line, when there is nothing contextual
    // to show, so the panes above keep their height.
    let Some(ctx) = app.key_context() else {
        if let Some((spans, _)) = profile {
            let bar = Paragraph::new(Line::from(spans.to_vec())).style(Style::default().bg(bg));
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

    let badge_text = format!(" {} ", badge);
    let mut spans: Vec<Span> = Vec::with_capacity(hints.len() * 4 + 3);
    // Mode badge: bold, accent background, contrasting fg.
    let mut used = display_width(&badge_text) + 2;
    spans.push(Span::styled(
        badge_text,
        Style::default()
            .fg(theme::active().bg)
            .bg(theme::active().accent)
            .add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled("  ", Style::default().bg(bg)));
    if let Some((profile_spans, width)) = profile {
        used += width;
        spans.extend(profile_spans);
    }
    // The waiting calendar reminders (PERSO-255), from every view: the count
    // and the key that opens them, ahead of the hints it may crowd out, so it
    // stays short and lets the clock glyph say what the count is.
    if !app.reminders.is_empty() {
        let badge = format!("\u{25f7} {} (R) ", app.reminders.len());
        used += display_width(&badge) + 1;
        spans.push(Span::styled(
            badge,
            Style::default()
                .fg(theme::active().warning)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(" ", Style::default().bg(bg)));
    }

    let key_style = Style::default()
        .fg(theme::active().accent)
        .bg(bg)
        .add_modifier(Modifier::BOLD);
    let label_style = Style::default().fg(theme::active().text_muted).bg(bg);
    let total = usize::from(inner.width);

    // The view keys close the line where Space changes the view: in a pane,
    // with no leader pending. A text input, which takes Space as a character,
    // has no hint row at all (`key_context`). The hints give way to the view
    // keys, and a line too short for them beside the badge shows none, where
    // a clipped one would name half a view.
    let view = view_hint(app)
        .filter(|_| pending.is_none() && matches!(app.overlay, Overlay::None))
        .map(|(keys, label)| {
            let width = display_width(&keys) + 1 + display_width(&label);
            (keys, label, width)
        })
        .filter(|(_, _, width)| used + width <= total);
    // The room of the hints: the line, less the view keys and the two cells
    // that set them apart.
    let room = match &view {
        Some((_, _, width)) => total.saturating_sub(width + 2),
        None => total,
    };

    // Drop whole `keys` + label pairs that do not fit and mark the cut with an
    // ellipsis, rather than letting ratatui clip the last one mid-word
    // (#0078). The help overlay (`?`) still lists every binding in full, so
    // nothing dropped here is unreachable.
    let mut truncated = false;
    for (i, (keys, label)) in hints.iter().enumerate() {
        let sep = usize::from(i > 0) * 2;
        let width = sep + display_width(keys) + 1 + display_width(label);
        // The ellipsis needs a cell of its own unless this is the last pair.
        let reserve = if i + 1 == hints.len() { 0 } else { 2 };
        if used + width + reserve > room {
            truncated = true;
            break;
        }
        used += width;
        if i > 0 {
            spans.push(Span::styled("  ", Style::default().bg(bg)));
        }
        spans.push(Span::styled(*keys, key_style));
        spans.push(Span::styled(" ", Style::default().bg(bg)));
        spans.push(Span::styled(label.clone(), label_style));
    }
    // No hint before it reserved the ellipsis its cells when the first one
    // is the one cut.
    if truncated && used + 2 <= room {
        used += 2;
        spans.push(Span::styled(" …", label_style));
    }
    if let Some((keys, label, width)) = view {
        let gap = total.saturating_sub(used + width);
        spans.push(Span::styled(" ".repeat(gap), Style::default().bg(bg)));
        spans.push(Span::styled(keys, key_style));
        spans.push(Span::styled(" ", Style::default().bg(bg)));
        spans.push(Span::styled(label, label_style));
    }

    let bar = Paragraph::new(Line::from(spans)).style(Style::default().bg(bg));
    frame.render_widget(bar, inner);
}

/// The keys that change the view, as the one hint the bar ends on: the
/// `KEYMAP` rows of the views the user is not in, merged behind the leader
/// they share as `h/l Day/week` merges two keys (`Space c/a
/// Contacts/Calendar` in the Mail view).
fn view_hint(app: &App) -> Option<(String, String)> {
    let current = Chord::Char(app.view.switch_key());
    let rows: Vec<_> = view_switch_bindings()
        .filter(|kb| kb.chord != current)
        .collect();
    let (leader, _) = rows.first()?.keys.rsplit_once(' ')?;
    let keys: Vec<&str> = rows
        .iter()
        .map(|kb| kb.keys.rsplit_once(' ').map_or(kb.keys, |(_, key)| key))
        .collect();
    let labels: Vec<&str> = rows.iter().map(|kb| kb.hint_label()).collect();
    Some((format!("{leader} {}", keys.join("/")), labels.join("/")))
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

    use super::super::golden_frames::{self as gf, render_buffer};
    use crate::app::{App, KeyCtx, Overlay, TextInput, View};

    /// The hint bar at the golden width.
    fn hint_row(app: &mut App) -> String {
        hint_row_at(app, gf::WIDTH)
    }

    /// The hint bar on a terminal of `width` columns: the last row inside
    /// the outer frame.
    fn hint_row_at(app: &mut App, width: u16) -> String {
        let buffer = render_buffer(app, width, gf::HEIGHT);
        let y = gf::HEIGHT - 2;
        (0..width).map(|x| buffer[(x, y)].symbol()).collect()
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
            let hints = row
                .split_once(" G ")
                .unwrap_or_else(|| panic!("{view}: no G badge: {row}"))
                .1;
            let Some((first, _)) = popup.first() else {
                assert_eq!(hints.trim(), "│", "{view}: the badge alone: {row}");
                continue;
            };
            assert!(
                hints.starts_with(&format!("  {first} ")),
                "{view}: the first hint follows the badge: {row}"
            );
            let mut rest = hints;
            for (keys, _) in &popup {
                let at = rest
                    .find(&format!("  {keys} "))
                    .unwrap_or_else(|| panic!("{view}: {keys:?} missing or out of order: {row}"));
                rest = &rest[at + 2 + keys.len()..];
            }
            assert!(
                !hints.contains("  ga "),
                "{view}: ga runs nothing with one account: {row}"
            );
        }
    }

    type Fixture = fn() -> App;

    /// A view with what its hint bar ends on, the keys to the other two
    /// views, and where each of those keys leads.
    type ViewKeys = (Fixture, &'static str, [(char, View); 2]);

    const VIEW_KEYS: [ViewKeys; 3] = [
        (
            gf::mail_fixture,
            "Space c/a Contacts/Calendar",
            [('c', View::Contacts), ('a', View::Calendar)],
        ),
        (
            gf::contacts_fixture,
            "Space m/a Mail/Calendar",
            [('m', View::Mail), ('a', View::Calendar)],
        ),
        (
            gf::calendar_fixture,
            "Space m/c Mail/Contacts",
            [('m', View::Mail), ('c', View::Contacts)],
        ),
    ];

    /// The hint bar ends on the keys that change the view (PERSO-361), the
    /// only place the other views are named: one hint for the two views the
    /// user is not in, at the right end of the line, at every width that has
    /// room for it, the zoom included.
    #[test]
    fn the_hint_bar_ends_on_the_keys_to_the_other_views() {
        for (fixture, keys, _) in VIEW_KEYS {
            for width in [300, gf::WIDTH, 100, 80] {
                let row = hint_row_at(&mut fixture(), width);
                assert!(row.ends_with(&format!("  {keys} │")), "{width}: {row}");
            }
        }
        let row = hint_row(&mut gf::mail_view_zoomed_preview_app());
        assert!(row.contains(" BODY ZOOM "), "{row}");
        assert!(row.ends_with("  Space c/a Contacts/Calendar │"), "{row}");
    }

    /// The keys the bar names lead where it says.
    #[test]
    fn the_view_keys_of_the_hint_bar_switch_the_view() {
        for (fixture, keys, targets) in VIEW_KEYS {
            for (key, target) in targets {
                let mut app = fixture();
                app.handle_key(KeyEvent::from(KeyCode::Char(' ')));
                app.handle_key(KeyEvent::from(KeyCode::Char(key)));
                assert_eq!(app.view, target, "Space {key} of {keys:?}");
            }
        }
    }

    /// The hint bar without the frame, the pad and the view keys it ends on.
    fn before_the_view_keys(row: &str, keys: &str) -> String {
        row.strip_suffix(&format!("{keys} │"))
            .unwrap_or_else(|| panic!("{keys:?} is not at the end: {row}"))
            .trim_end()
            .to_string()
    }

    /// The context's hints give way to the view keys: where the line is too
    /// short for both, whole hints are dropped from its end and marked with
    /// `…`, and the view keys stay.
    #[test]
    fn the_hints_are_cut_before_the_view_keys() {
        for (fixture, keys, _) in VIEW_KEYS {
            let whole = before_the_view_keys(&hint_row_at(&mut fixture(), 300), keys);
            assert!(!whole.contains('…'), "300 columns hold every hint: {whole}");
            for width in [gf::WIDTH, 100, 80] {
                let row = hint_row_at(&mut fixture(), width);
                let shown = before_the_view_keys(&row, keys);
                let Some(kept) = shown.strip_suffix(" …") else {
                    assert_eq!(shown, whole, "{width}: nothing is cut");
                    continue;
                };
                assert!(
                    whole
                        .strip_prefix(kept)
                        .is_some_and(|rest| rest.starts_with("  ")),
                    "{width}: cut between two hints: {row}"
                );
            }
            let narrow = hint_row_at(&mut fixture(), 80);
            assert!(
                before_the_view_keys(&narrow, keys).ends_with(" …"),
                "80 columns cut the hints: {narrow}"
            );
        }
    }

    /// The profile and the waiting reminders stand ahead of the hints and
    /// the view keys still close the line at 80 columns.
    #[test]
    fn the_view_keys_stay_beside_the_profile_and_the_reminders() {
        let mut app = gf::mail_fixture();
        app.profile = Some("demo".to_string());
        let reminder: mp_protocol::reminder::CalendarReminder =
            serde_json::from_value(serde_json::json!({
                "account": "poppins", "event": "e1", "summary": "Tea",
                "start": "2026-11-30T10:00:00Z", "minutes_before": 15,
            }))
            .expect("a reminder");
        app.reminders = vec![reminder.clone(), reminder];
        let row = hint_row_at(&mut app, 80);
        assert!(
            row.starts_with("│  MAIL   profile demo  \u{25f7} 2 (R)  j/k Navigate …  "),
            "{row}"
        );
        assert!(row.ends_with("  Space c/a Contacts/Calendar │"), "{row}");
    }

    /// A line too short for the view keys beside the badge shows none of
    /// them, where a clipped one would name half a view.
    #[test]
    fn a_line_too_short_for_the_view_keys_shows_none_of_them() {
        let row = hint_row_at(&mut gf::mail_fixture(), 30);
        assert!(row.starts_with("│  MAIL   j/k Navigate …"), "{row}");
        assert!(!row.contains("Space") && !row.contains("Contacts"), "{row}");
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
        assert!(
            row.starts_with("│  SPACE   Space m Mail  Space c Contacts  Space a Calendar  "),
            "{row}"
        );
        assert!(!row.contains("c/a"), "{row}");

        let mut app = gf::mail_fixture();
        app.handle_key(KeyEvent::from(KeyCode::Char('g')));
        let row = hint_row(&mut app);
        assert!(row.contains(" G   gm "), "{row}");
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
        let inside = |row: String| row.trim_matches('│').trim().to_string();
        let mut wrong = Vec::new();
        for (name, _, mut app) in text_inputs() {
            let row = inside(hint_row(&mut app));
            if !row.is_empty() {
                wrong.push(format!("{name}: {row}"));
            }
            app.profile = Some("demo".to_string());
            let row = inside(hint_row(&mut app));
            if row != "profile demo" {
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
        assert!(row.contains(" EVENT "), "badge: {row}");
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
