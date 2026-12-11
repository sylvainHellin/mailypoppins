use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;

use super::super::app::{App, Focus, MailboxKind, NoteCounts, StatusLevel};
use super::super::{glyphs, theme};
use super::list::{paint_row_cursor, RowCursor};
use super::util::{display_width, take_width, truncate};
use super::widgets::card;

/// What the sidebar says under the mailboxes about the account it is showing:
/// a headline, the reason under it, and the rows the reason may wrap onto.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Alert {
    headline: String,
    reason: String,
    rows: usize,
}

/// The persistent alert for the account the sidebar is showing, or `None`
/// when there is nothing wrong with it: the first of [`account_alerts`].
#[cfg(test)]
pub(super) fn account_alert(app: &App) -> Option<Alert> {
    account_alerts(app).into_iter().next()
}

/// The persistent alerts for the account the sidebar is showing, in the order
/// they are drawn; empty when there is nothing wrong with it.
///
/// A login the server rejected (PERSO-296) comes first, with the sentence
/// the daemon's health check and the desktop app use, because it names the
/// way out; the failed sync it causes would only repeat the server's
/// refusal. Otherwise the last sync's failure (#0071), until a sync works.
///
/// Below either, the messages the sync has given up on (PERSO-334), shown
/// beside a failure as the desktop's sidebar shows them: the failure says
/// nothing about them, and they are still not downloaded.
///
/// This is the surface that does not depend on winning the status-line race:
/// it is rendered from the account's own state every frame, so it stays up
/// while other accounts sync successfully and disappears only when *this*
/// account's login is accepted or its sync works.
pub(super) fn account_alerts(app: &App) -> Vec<Alert> {
    let Some(acct) = app.accounts.get(app.active_account) else {
        return Vec::new();
    };
    let mut alerts = Vec::new();
    if let Some(login) = app.login_rejected(app.active_account) {
        alerts.push(Alert {
            headline: format!("{} login rejected", glyphs::WARNING.get()),
            reason: mp_core::mp_command::login_rejected_detail(
                &acct.account_config.name,
                login,
                acct.credentials.is_some_and(|c| c.shared_password),
                mp_core::config::EwsLogin::of(&acct.account_config)
                    .map(|ews| ews.password_from)
                    .or_else(|_| {
                        mp_core::config::CaldavLogin::of(&acct.account_config)
                            .map(|caldav| caldav.password_from)
                    })
                    .ok(),
            ),
            rows: LOGIN_REASON_ROWS,
        });
    } else if let Some((headline, reason)) = acct.sync_health.failure_lines() {
        alerts.push(Alert {
            headline,
            reason,
            rows: REASON_ROWS,
        });
    }
    // The messages the sync has given up on (PERSO-334): the first named in
    // the server's words, the count of the rest.
    if let Some(first) = acct.given_up.first() {
        let count = acct.given_up.len();
        let headline = if count == 1 {
            format!("{} 1 message not downloaded", glyphs::WARNING.get())
        } else {
            format!("{} {count} messages not downloaded", glyphs::WARNING.get())
        };
        let mut reason = mp_client::format::given_up_brief(first, chrono::Local::now());
        if count > 1 {
            reason.push_str(&format!(" And {} more.", count - 1));
        }
        alerts.push(Alert {
            headline,
            reason,
            rows: GIVEN_UP_ROWS,
        });
    }
    alerts
}

/// Rows a message given up on gets: four, for the mailbox and UID, the
/// server's words and the retry in a sidebar about thirty columns wide.
const GIVEN_UP_ROWS: usize = 4;

/// Rows a sync failure's reason gets under the headline. Two, because the
/// sidebar is about forty columns wide and the errors worth acting on are
/// longer than that: `IMAP login failed: no response: ... Some("no such
/// user")` is cut exactly where it stops being generic on one line.
const REASON_ROWS: usize = 2;

/// Rows a rejected login's sentence gets: three, so the command at its end
/// is not cut off a sidebar about thirty columns wide.
const LOGIN_REASON_ROWS: usize = 3;

/// Sidebar rows the alert block needs. The layout in [`super`] sizes the
/// sidebar from the mailbox count, so the block has to be paid for there or it
/// is clipped away. Fixed rather than measured, so the layout never disagrees
/// with the wrap about how tall the block is.
pub(super) fn alert_rows(app: &App) -> u16 {
    account_alerts(app)
        .iter()
        .map(|alert| 1 + alert.rows as u16)
        .sum()
}

/// Hard-wrap `text` on word boundaries into exactly `rows` lines of at most
/// `width` display cells, padding with empty lines and ellipsising the last one
/// when the text does not fit.
///
/// A word longer than `width` (a URL, a base64 blob in an error) is broken
/// rather than allowed to overflow. The measure is display width, not a char
/// count: a wide glyph in a server error would otherwise push the block past
/// the sidebar border.
fn wrap_to(text: &str, width: usize, rows: usize) -> Vec<String> {
    if width == 0 || rows == 0 {
        return vec![String::new(); rows];
    }
    let mut lines = wrap_words(text, width);
    let overflowed = lines.len() > rows;
    lines.truncate(rows);
    if overflowed {
        if let Some(last) = lines.last_mut() {
            let mut kept = last.clone();
            while display_width(&kept) + 1 > width {
                if kept.pop().is_none() {
                    break;
                }
            }
            kept.push_str(glyphs::ELLIPSIS.get());
            *last = kept;
        }
    }
    lines.resize(rows, String::new());
    lines
}

/// Hard-wrap `text` on word boundaries into as many lines of at most `width`
/// display cells as it takes, breaking a word longer than `width`. A `width`
/// of zero yields no lines.
pub(super) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let mut word = word;
        loop {
            let sep = if current.is_empty() { 0 } else { 1 };
            let room = width.saturating_sub(display_width(&current) + sep);
            if display_width(word) <= room {
                if sep == 1 {
                    current.push(' ');
                }
                current.push_str(word);
                break;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                continue;
            }
            // An oversized word on an empty line: break it at the width. A
            // glyph that straddles the edge goes to the next line whole.
            let head = take_width(word, width);
            let consumed = head.len();
            if consumed == 0 {
                // `width` is narrower than the first glyph: emit it alone
                // rather than loop forever on a line that can never fit.
                let first = word
                    .chars()
                    .next()
                    .expect("split_whitespace yields non-empty words");
                lines.push(first.to_string());
                word = &word[first.len_utf8()..];
                if word.is_empty() {
                    break;
                }
                continue;
            }
            lines.push(head);
            word = &word[consumed..];
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

pub(super) fn render_sidebar(app: &App, frame: &mut Frame, area: Rect) {
    let sidebar_title = if app.accounts.len() > 1 {
        app.account_config.name.to_uppercase()
    } else {
        "mailboxes".to_string()
    };
    let focused = app.focus == Focus::Sidebar;
    let block = card(&sidebar_title, focused, None);

    let inner = block.inner(area);
    // The cursor's fill spans the padding columns too, as the list card's
    // does, so it is measured from the frame alone.
    let framed = Block::bordered().inner(area);
    frame.render_widget(block, area);

    // A sidebar taller than its pane scrolls (#0141): an account whose server
    // lists more folders than the terminal has rows keeps the highlighted
    // mailbox, or the open one, on screen rather than below the border.
    let rows = (inner.height as usize).saturating_sub(alert_rows(app) as usize);
    let anchor = if focused {
        app.sidebar_index
    } else {
        app.active_mailbox
    };
    let skip = (anchor + 1).saturating_sub(rows);

    // While the active account's store is still opening in the background
    // (#0003 two-phase startup) the counts are all zero and meaningless, so the
    // count column shows a loading marker rather than a wrong `0`.
    let opening = app
        .accounts
        .get(app.active_account)
        .is_some_and(|a| a.opening);

    let mut drawn = 0u16;
    for (i, mb) in app.mailboxes.iter().enumerate().skip(skip).take(rows) {
        let y = inner.y + drawn;
        drawn += 1;
        let cursor = if focused && i == app.sidebar_index {
            RowCursor::Focused
        } else if !focused && i == app.active_mailbox {
            RowCursor::Soft
        } else {
            RowCursor::Off
        };
        let row = MailboxRow {
            icon: mb.icon,
            label: &mb.label,
            count: mailbox_count(app, i, mb.kind, opening),
            open: i == app.active_mailbox,
        };
        let fill = Rect::new(framed.x, y, framed.width, 1);
        draw_mailbox_row(frame.buffer_mut(), fill, inner, &row, cursor);
    }

    // The agent notes under the mailboxes (PERSO-429), whole or not at all:
    // the rows left after the mailboxes and the alerts must hold it.
    let counts = app.note_counts();
    let left = inner
        .height
        .saturating_sub(drawn)
        .saturating_sub(alert_rows(app));
    if !counts.is_empty() && left >= NOTES_ROWS {
        let section = Rect {
            y: inner.y + drawn,
            height: NOTES_ROWS,
            ..inner
        };
        draw_agent_notes(frame.buffer_mut(), section, counts);
        drawn += NOTES_ROWS;
    }

    let mut lines: Vec<Line> = Vec::new();
    for alert in account_alerts(app) {
        let width = inner.width.saturating_sub(1) as usize;
        lines.push(Line::from(Span::styled(
            format!(" {}", truncate(&alert.headline, width)),
            Style::default()
                .fg(theme::active().error)
                .add_modifier(Modifier::BOLD),
        )));
        for row in wrap_to(&alert.reason, width, alert.rows) {
            lines.push(Line::from(Span::styled(
                format!(" {row}"),
                Style::default().fg(theme::active().error),
            )));
        }
    }

    let below = Rect {
        y: inner.y + drawn,
        height: inner.height.saturating_sub(drawn),
        ..inner
    };
    frame.render_widget(Paragraph::new(lines), below);

    // Today's timed events at the foot of the card (PERSO-429), in the rows
    // the mailboxes, the notes and the alerts leave: the first section to
    // give way.
    let room = inner
        .height
        .saturating_sub(drawn)
        .saturating_sub(alert_rows(app));
    draw_today(app, frame.buffer_mut(), inner, room);
}

/// The rows the agent notes take: a blank row, the heading and one row per
/// note state.
const NOTES_ROWS: u16 = 5;

/// The fewest rows today's agenda is drawn in: a blank row, the heading and
/// one event.
const TODAY_MIN_ROWS: u16 = 3;

/// A section's heading at `y` from `x`: `label` in `text_faint`, then a
/// `border` rule to `right`.
fn draw_heading(buf: &mut Buffer, x: u16, y: u16, right: u16, label: &str) {
    let theme = theme::active();
    let (after, _) = buf.set_stringn(
        x,
        y,
        label,
        usize::from(right.saturating_sub(x)),
        Style::default().fg(theme.text_faint),
    );
    if after + 1 < right {
        buf.set_string(
            after + 1,
            y,
            glyphs::RULE.get().repeat(usize::from(right - after - 1)),
            Style::default().fg(theme.border),
        );
    }
}

/// Today's agenda against the bottom of `inner`, in at most the `room` rows
/// above it, as the cards design draws it: the `today` heading, then one
/// row per timed event, a `▎` in its calendar's colour, its `HH:MM` in
/// `text_faint` and its title `text_muted`, struck through when cancelled.
/// Too many events for the rows: the last row says how many more, in
/// `text_faint`; a single row holds the first event alone. No room for a
/// blank row, the heading and one event, or no event: nothing. No row is a
/// mailbox, so the cursor never stops on one.
fn draw_today(app: &App, buf: &mut Buffer, inner: Rect, room: u16) {
    let events = app.today_events();
    let Some((_, day)) = &app.today.read_for else {
        return;
    };
    if events.is_empty() || room < TODAY_MIN_ROWS {
        return;
    }
    let theme = theme::active();
    let slots = usize::from(room - 2);
    let (shown, more) = if events.len() <= slots {
        (events.len(), 0)
    } else if slots == 1 {
        (1, 0)
    } else {
        (slots - 1, events.len() - (slots - 1))
    };
    let rows = (shown + usize::from(more > 0)) as u16;
    let right = inner.right();
    let heading_y = inner.bottom() - rows - 1;
    draw_heading(buf, inner.x, heading_y, right, "today");
    let faint = Style::default().fg(theme.text_faint);
    let title_x = inner.x + 7;
    let room = usize::from(right.saturating_sub(title_x));
    for (y, event) in (heading_y + 1..).zip(&events[..shown]) {
        let colour = app
            .today
            .calendars
            .iter()
            .find(|c| c.id == event.calendar)
            .and_then(|c| c.color.as_deref())
            .and_then(super::calendar::parse_hex)
            .unwrap_or(theme.accent);
        buf.set_string(
            inner.x,
            y,
            glyphs::CURSOR_BAR.get(),
            Style::default().fg(colour),
        );
        let mut text = Style::default().fg(theme.text_muted);
        let mut clock = faint;
        if event.cancelled {
            text = text.add_modifier(Modifier::CROSSED_OUT);
            clock = clock.add_modifier(Modifier::CROSSED_OUT);
        }
        let start = crate::app::day_part(event, *day, app.calendar_view.zone)
            .map(|part| part.start_clock())
            .unwrap_or_default();
        buf.set_stringn(inner.x + 1, y, start, 5, clock);
        buf.set_stringn(title_x, y, truncate(&event.summary, room), room, text);
    }
    if more > 0 {
        let y = heading_y + 1 + shown as u16;
        buf.set_stringn(title_x, y, format!("+{more} more"), room, faint);
    }
}

/// The agent notes in `area`, [`NOTES_ROWS`] rows of the card's content
/// columns, as the cards design draws them: after a blank row the heading in
/// `text_faint` with a `border` rule to the right edge, as a date group's in
/// the list, then open, handed off and done, each its icon and label muted
/// and its count `text_faint` against the right edge. None is a mailbox, so
/// the cursor never stops on one.
fn draw_agent_notes(buf: &mut Buffer, area: Rect, counts: NoteCounts) {
    let theme = theme::active();
    let width = usize::from(area.width);
    let right = area.right();
    let heading_y = area.y + 1;
    draw_heading(buf, area.x, heading_y, right, "agent notes");
    let muted = Style::default().fg(theme.text_muted);
    let rows = [
        (glyphs::NOTE_OPEN.get(), "open", counts.open),
        (
            glyphs::NOTE_HANDED_OFF.get(),
            "handed off",
            counts.handed_off,
        ),
        (glyphs::NOTE_DONE.get(), "done", counts.done),
    ];
    for (y, (icon, label, count)) in (heading_y + 1..).zip(rows) {
        let count = count.to_string();
        let count_x = right.saturating_sub(display_width(&count) as u16);
        let (after_icon, _) = buf.set_stringn(area.x, y, icon, width, muted);
        let label_x = after_icon + 1;
        let room = usize::from(count_x.saturating_sub(label_x)).saturating_sub(1);
        buf.set_stringn(label_x, y, truncate(label, room), room, muted);
        if count_x >= label_x {
            buf.set_string(count_x, y, count, Style::default().fg(theme.text_faint));
        }
    }
}

/// A mailbox's row in the sidebar card.
struct MailboxRow<'a> {
    icon: &'a str,
    label: &'a str,
    /// The count against the right edge and its style; `None` shows none.
    count: Option<(String, Style)>,
    /// The mailbox the list shows.
    open: bool,
}

/// The count a mailbox's row shows, as the desktop sidebar shows it: the
/// drafts' own number, muted; elsewhere the unread, `signal` and bold in the
/// inbox and a folder, muted in the sent and the archive; nothing at zero.
/// While the account's store is opening every count is a muted `··`.
fn mailbox_count(
    app: &App,
    index: usize,
    kind: MailboxKind,
    opening: bool,
) -> Option<(String, Style)> {
    let theme = theme::active();
    let muted = Style::default().fg(theme.text_muted);
    if opening {
        return Some((glyphs::SEPARATOR.get().repeat(2), muted));
    }
    let of = |counts: &[usize]| counts.get(index).copied().unwrap_or(0);
    let (count, style) = match kind {
        MailboxKind::Drafts => (of(&app.mailbox_counts), muted),
        MailboxKind::Inbox | MailboxKind::Extra => (
            of(&app.mailbox_unread),
            Style::default()
                .fg(theme.signal)
                .add_modifier(Modifier::BOLD),
        ),
        MailboxKind::Sent | MailboxKind::Archive => (of(&app.mailbox_unread), muted),
    };
    (count > 0).then(|| (count.to_string(), style))
}

/// Draw `row` on the line of `fill`, the card's inner width with its padding
/// columns, its content inside `content`'s columns: the icon, the name two
/// cells on, cut by display width to leave a gap before the count, and the
/// count against the right edge. The open mailbox's name is bold.
fn draw_mailbox_row(
    buf: &mut Buffer,
    fill: Rect,
    content: Rect,
    row: &MailboxRow,
    cursor: RowCursor,
) {
    let theme = theme::active();
    paint_row_cursor(buf, fill, cursor);
    let y = fill.y;
    let right = content.right();
    let icon_style = Style::default().fg(if row.open || cursor == RowCursor::Focused {
        theme.text
    } else {
        theme.text_muted
    });
    let (after_icon, _) = buf.set_stringn(
        content.x,
        y,
        row.icon,
        usize::from(content.width),
        icon_style,
    );
    let name_x = after_icon + u16::from(display_width(row.icon) > 0);
    let count_w = row
        .count
        .as_ref()
        .map_or(0, |(count, _)| display_width(count) + 1);
    let room = usize::from(right.saturating_sub(name_x)).saturating_sub(count_w);
    let mut name_style = Style::default().fg(theme.text);
    if row.open {
        name_style = name_style.add_modifier(Modifier::BOLD);
    }
    buf.set_stringn(name_x, y, truncate(row.label, room), room, name_style);
    if let Some((count, style)) = &row.count {
        let x = right.saturating_sub(display_width(count) as u16);
        if x >= name_x {
            buf.set_string(x, y, count, *style);
        }
    }
}

/// The Activity card, newest entry at the bottom. Returns how many of the
/// newest entries it drew from their first row, the ones that count as
/// seen (PERSO-429): an entry whose start scrolled off the top is not.
pub(super) fn render_activity_log(app: &App, frame: &mut Frame, area: Rect) -> usize {
    // Never focused, so always the plain card: an `accent_alt` frame read
    // as the focused pane in the terminal theme, where it and
    // `border_focused` are both Cyan.
    let block = card("activity", false, None);

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if app.status_log.is_empty() {
        let empty = Paragraph::new("No activity yet")
            .style(Style::default().fg(theme::active().text_muted));
        frame.render_widget(empty, inner);
        return 0;
    }

    // An entry wraps over as many rows as it needs, its continuation rows
    // indented under the message, so a refusal that names the line of a draft
    // reads whole instead of ending in an ellipsis (PERSO-359); only an entry
    // taller than the pane is cut, after its first rows. The newest rows stay
    // at the bottom; the oldest scroll off the top.
    // The time stands at the padding, the message a cell after it.
    const GUTTER: usize = "HH:MM ".len();
    let visible = inner.height as usize;
    let width = (inner.width as usize).saturating_sub(GUTTER);
    let mut lines: Vec<Line> = Vec::new();
    let mut taken = 0;
    for entry in app.status_log.iter().rev() {
        if lines.len() >= visible {
            break;
        }
        taken += 1;
        let time = entry.timestamp.format("%H:%M").to_string();
        let color = match entry.level {
            StatusLevel::Success => theme::active().success,
            StatusLevel::Error => theme::active().error,
            StatusLevel::Warning => theme::active().warning,
            StatusLevel::Info => theme::active().text,
            StatusLevel::Progress => theme::active().accent_alt,
        };
        let mut rows = wrap_words(&entry.message, width);
        if rows.len() > visible {
            // An entry taller than the pane keeps its start, which names
            // what failed, and ends in an ellipsis.
            rows = wrap_to(&entry.message, width, visible);
        }
        if rows.is_empty() {
            rows.push(String::new());
        }
        let mut entry_lines: Vec<Line> = rows
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let gutter = if i == 0 {
                    format!("{time} ")
                } else {
                    " ".repeat(GUTTER)
                };
                Line::from(vec![
                    Span::styled(gutter, Style::default().fg(theme::active().text_faint)),
                    Span::styled(row, Style::default().fg(color)),
                ])
            })
            .collect();
        entry_lines.extend(lines);
        lines = entry_lines;
    }
    // Only the oldest entry taken can lose rows off the top: the loop stops
    // once the rows fill the card.
    let skip = lines.len().saturating_sub(visible);
    let lines: Vec<Line> = lines.into_iter().skip(skip).collect();

    let content = Paragraph::new(lines);
    frame.render_widget(content, inner);
    taken - usize::from(skip > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_core::sync_health::SyncHealth;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;
    use ratatui::Terminal;

    /// A minimal `AccountState`, built as a struct literal rather than through
    /// `AccountState::new`, which reads the user's config and keyring.
    fn account(name: &str, sync_health: SyncHealth) -> crate::app::AccountState {
        crate::app::AccountState {
            account_config: mp_core::config::AccountConfig {
                name: name.to_string(),
                ..Default::default()
            },
            credentials: None,
            archive_server_name: "Archive".to_string(),
            drafts_dir: None,
            mailboxes: Vec::new(),
            mailbox_counts: Vec::new(),
            mailbox_unread: Vec::new(),
            email_cache: Vec::new(),
            sidebar_index: 0,
            active_mailbox: 0,
            list_index: 0,
            cursor_ref: None,
            headers_scroll: 0,
            preview_scroll: 0,
            selection: std::collections::HashSet::new(),
            search_query: String::new(),
            opening: false,
            blocked: false,
            has_unseen: false,
            sync_health,
            given_up: Vec::new(),
        }
    }

    fn app_with(accounts: Vec<crate::app::AccountState>, active: usize) -> App {
        let mut app = App::default_for_tests();
        app.accounts = accounts;
        app.active_account = active;
        app
    }

    // -----------------------------------------------------------------------
    // wrap_to
    // -----------------------------------------------------------------------

    #[test]
    fn wrap_to_breaks_on_words_and_pads_to_the_row_count() {
        assert_eq!(
            wrap_to("IMAP login failed: no such user", 20, 2),
            vec!["IMAP login failed:".to_string(), "no such user".to_string()]
        );
        assert_eq!(
            wrap_to("short", 20, 2),
            vec!["short".to_string(), String::new()],
            "the block is a fixed height, so a short reason pads"
        );
    }

    #[test]
    fn wrap_to_marks_a_reason_that_does_not_fit() {
        let wrapped = wrap_to("one two three four five six seven eight", 10, 2);
        assert_eq!(wrapped.len(), 2);
        assert!(
            wrapped[1].ends_with('\u{2026}'),
            "the cut must be visible: {wrapped:?}"
        );
        assert!(wrapped.iter().all(|l| l.chars().count() <= 10));
    }

    /// A word longer than the sidebar (a URL, a base64 blob inside an error)
    /// is broken instead of overflowing, and broken on a character boundary so
    /// a multi-byte error cannot panic.
    #[test]
    fn wrap_to_breaks_an_oversized_word_on_a_character_boundary() {
        assert_eq!(
            wrap_to("üüüüüüü", 4, 2),
            vec!["üüüü".to_string(), "üüü".to_string()]
        );
        assert_eq!(
            wrap_to("anything", 0, 2),
            vec![String::new(), String::new()]
        );
    }

    /// The wrap is measured in display cells: a width-2 glyph fills two of
    /// them, so half as many fit as a char count would have allowed.
    #[test]
    fn wrap_to_measures_display_cells() {
        let wrapped = wrap_to("\u{65e5}\u{672c}\u{8a9e}\u{306e}", 4, 2);
        assert_eq!(
            wrapped,
            vec![
                "\u{65e5}\u{672c}".to_string(),
                "\u{8a9e}\u{306e}".to_string()
            ]
        );
        assert!(wrapped.iter().all(|l| display_width(l) <= 4));
    }

    fn failed_at(hour: u32, minute: u32) -> SyncHealth {
        use chrono::TimeZone;
        let at = chrono::Local
            .with_ymd_and_hms(2026, 8, 6, hour, minute, 0)
            .single()
            .expect("unambiguous local time");
        SyncHealth::default().updated(Err("IMAP login failed: no such user"), at)
    }

    /// The rendered sidebar text, rows joined by newlines.
    fn render(app: &App, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_sidebar(app, frame, frame.area()))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The sidebar drawn alone on a `width` x `height` buffer.
    fn render_buffer(app: &App, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| render_sidebar(app, frame, frame.area()))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn mailbox(
        label: &str,
        icon: &'static str,
        kind: crate::app::MailboxKind,
    ) -> crate::app::MailboxInfo {
        crate::app::MailboxInfo {
            label: label.to_string(),
            icon,
            id: label.to_lowercase(),
            kind,
            server_name: None,
        }
    }

    /// Inbox, Drafts, Sent, Archive and the folder Nursery, with their
    /// totals and unread counts: the inbox holds 12 with 3 unread, the
    /// drafts 2, the folder 58 with 4 unread.
    fn mailboxes_app() -> App {
        use crate::app::MailboxKind;
        use crate::glyphs;
        let mut app = app_with(vec![account("perso", SyncHealth::default())], 0);
        app.mailboxes = vec![
            mailbox("Inbox", glyphs::MAILBOX_INBOX.rich, MailboxKind::Inbox),
            mailbox("Drafts", glyphs::DRAFTS.rich, MailboxKind::Drafts),
            mailbox("Sent", glyphs::MAILBOX_SENT.rich, MailboxKind::Sent),
            mailbox(
                "Archive",
                glyphs::MAILBOX_ARCHIVE.rich,
                MailboxKind::Archive,
            ),
            mailbox("Nursery", glyphs::MAILBOX_OTHER.rich, MailboxKind::Extra),
        ];
        app.mailbox_counts = vec![12, 2, 366, 1284, 58];
        app.mailbox_unread = vec![3, 0, 0, 0, 4];
        app
    }

    /// Row `y` as it reads on screen: the cell a wide glyph covers is
    /// skipped, so a cut that split a glyph would show as a missing cell.
    fn row_text(buffer: &ratatui::buffer::Buffer, y: u16) -> String {
        let mut text = String::new();
        let mut x = 0;
        while x < buffer.area.width {
            let symbol = buffer[(x, y)].symbol();
            text.push_str(symbol);
            x += display_width(symbol).max(1) as u16;
        }
        text
    }

    /// A row is the mailbox's icon, its name two cells on, and its count
    /// against the right padding: the unread count, `signal` and bold in
    /// the inbox and a folder; the drafts' own count, muted; nothing where
    /// none is unread. The inbox icon is the design's tray, U+F0687.
    #[test]
    fn a_row_has_its_icon_and_its_count_against_the_right_edge() {
        let theme = theme::active();
        let app = mailboxes_app();
        // 30 wide: the frame and the padding leave columns 2 to 27.
        let buffer = render_buffer(&app, 30, 9);
        assert_eq!(buffer[(2, 2)].symbol(), "\u{f0687}", "the inbox tray");
        assert_eq!(&row_text(&buffer, 2)[..], {
            let mut want = "\u{2502} \u{f0687} Inbox".to_string();
            want.push_str(&" ".repeat(27 - 9));
            want.push_str("3 \u{2502}");
            want
        });
        assert_eq!(buffer[(27, 2)].fg, theme.signal, "the unread count");
        assert!(buffer[(27, 2)].modifier.contains(Modifier::BOLD));
        assert_eq!(buffer[(27, 3)].symbol(), "2", "the drafts' count");
        assert_eq!(buffer[(27, 3)].fg, theme.text_muted);
        assert!(
            !row_text(&buffer, 4).contains("366"),
            "nothing unread in Sent"
        );
        assert!(!row_text(&buffer, 5).contains("1284"));
        assert_eq!(buffer[(27, 6)].symbol(), "4", "the folder's unread count");
        assert_eq!(buffer[(27, 6)].fg, theme.signal);
        assert_eq!(buffer[(4, 6)].symbol(), "N");
        assert_eq!(buffer[(4, 6)].fg, theme.text);
    }

    /// The cursor is drawn only while the sidebar has the focus, as the list
    /// card draws its own: the `surface` fill across the row and its padding
    /// with the orange bar in the left padding column. Without the focus the
    /// open mailbox keeps a `soft` fill and no bar, and no `>` marks it.
    #[test]
    fn the_cursor_shows_only_while_the_sidebar_has_the_focus() {
        use crate::glyphs;
        let theme = theme::active();
        let mut app = mailboxes_app();
        let unfocused = render_buffer(&app, 30, 9);
        for y in 0..9 {
            assert!(
                !row_text(&unfocused, y).contains(glyphs::CURSOR_BAR.rich),
                "no bar without the focus: {}",
                row_text(&unfocused, y)
            );
            assert!(!row_text(&unfocused, y).contains('>'));
        }
        for x in 1..=28 {
            assert_eq!(unfocused[(x, 2)].bg, theme.soft, "the open inbox at {x}");
            assert_eq!(unfocused[(x, 3)].bg, Color::Reset, "drafts at {x}");
        }
        assert!(
            unfocused[(4, 2)].modifier.contains(Modifier::BOLD),
            "the open name"
        );

        app.focus = Focus::Sidebar;
        app.sidebar_index = 2;
        let focused = render_buffer(&app, 30, 9);
        assert_eq!(focused[(1, 4)].symbol(), glyphs::CURSOR_BAR.rich);
        assert_eq!(focused[(1, 4)].fg, theme.signal);
        for x in 1..=28 {
            assert_eq!(focused[(x, 4)].bg, theme.surface, "the cursor row at {x}");
            assert_eq!(focused[(x, 2)].bg, Color::Reset, "the open inbox at {x}");
        }
        assert!(
            focused[(4, 2)].modifier.contains(Modifier::BOLD),
            "still the open one"
        );
    }

    /// A name of wide characters is cut by display cells on a whole glyph,
    /// before the count, never through the middle of a two-cell glyph.
    #[test]
    fn a_wide_mailbox_name_is_cut_on_a_whole_cell() {
        use crate::app::MailboxKind;
        let mut app = app_with(vec![account("perso", SyncHealth::default())], 0);
        app.mailboxes = vec![mailbox(
            "\u{65e5}\u{672c}\u{8a9e}\u{306e}\u{30d5}\u{30a9}\u{30eb}\u{30c0}",
            "*",
            MailboxKind::Extra,
        )];
        app.mailbox_counts = vec![9];
        app.mailbox_unread = vec![5];
        // 16 wide leaves 12 inside: the icon and its space take 2, the count
        // and its gap 2, so the name gets 8 cells: three glyphs and `…`.
        let buffer = render_buffer(&app, 16, 5);
        let row = row_text(&buffer, 2);
        assert!(
            row.contains("* \u{65e5}\u{672c}\u{8a9e}\u{2026}"),
            "cut after three whole glyphs: {row}"
        );
        assert_eq!(buffer[(13, 2)].symbol(), "5", "{row}");
        assert_eq!(
            buffer[(11, 2)].symbol(),
            " ",
            "a gap before the count: {row}"
        );
    }

    /// The Activity card in the cards tones: the time `text_faint`, an
    /// information entry `text`, a success `success`; the padding replaces
    /// the typed leading space.
    #[test]
    fn the_activity_rows_take_the_cards_tones() {
        let theme = theme::active();
        let mut app = App::default_for_tests();
        app.push_status("Synced".to_string(), StatusLevel::Success);
        app.push_status("Opened".to_string(), StatusLevel::Info);
        let mut terminal = Terminal::new(TestBackend::new(32, 6)).unwrap();
        terminal
            .draw(|frame| {
                render_activity_log(&app, frame, frame.area());
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        assert_eq!(
            buffer[(2, 2)].fg,
            theme.text_faint,
            "the time at the padding"
        );
        assert_ne!(buffer[(2, 2)].symbol(), " ");
        assert_eq!(buffer[(8, 2)].symbol(), "S");
        assert_eq!(buffer[(8, 2)].fg, theme.success);
        assert_eq!(buffer[(8, 3)].symbol(), "O");
        assert_eq!(buffer[(8, 3)].fg, theme.text);
    }

    /// The rendered Activity pane, one string per terminal row.
    fn render_activity(app: &App, width: u16, height: u16) -> Vec<String> {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| {
                render_activity_log(app, frame, frame.area());
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    /// An entry longer than the pane wraps under its message instead of being
    /// cut, and the newest rows stay at the bottom while the oldest scroll off
    /// the top (PERSO-359).
    #[test]
    fn the_activity_pane_wraps_an_entry_and_keeps_the_newest_at_the_bottom() {
        let mut app = App::default_for_tests();
        app.push_status("oldest entry".to_string(), StatusLevel::Info);
        app.push_status("Synced".to_string(), StatusLevel::Success);
        app.push_status(
            "Approve failed: line 12: the key attachments is written twice".to_string(),
            StatusLevel::Error,
        );
        // 31 wide leaves 27 inside the frame and its padding and 21 beside
        // the time; 9 tall leaves 5 rows: the refusal takes four, `Synced`
        // one, and the oldest entry is pushed off the top.
        let rows = render_activity(&app, 31, 9);
        let inner: Vec<&str> = rows[2..7].iter().map(|r| r.as_str()).collect();
        let text = inner.join("\n");
        assert!(
            !text.contains("oldest"),
            "the oldest row scrolls off: {text}"
        );
        assert!(inner[0].contains("Synced"), "{text}");
        assert!(inner[1].contains("Approve failed: line"), "{text}");
        assert!(inner[2].contains("12: the key"), "{text}");
        assert!(inner[3].contains("attachments is"), "{text}");
        assert!(inner[4].contains("written twice"), "{text}");
        assert!(
            inner[2..]
                .iter()
                .all(|row| row.starts_with(&format!("\u{2502}{}", " ".repeat(7)))),
            "continuation rows are indented under the message: {text}"
        );
        assert!(!text.contains('\u{2026}'), "nothing is cut: {text}");
    }

    /// The whole Mail view with the Activity pane open, rows joined by
    /// newlines.
    fn render_view(app: &mut App, width: u16, height: u16) -> String {
        app.terminal_width = width;
        app.show_activity_log = true;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        crate::ui::prepare(app);
        app.settle_preview();
        terminal.draw(|frame| crate::ui::view(app, frame)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// An entry taller than the Activity pane keeps its start, which names
    /// the line that stops the draft, and ends its last row in an ellipsis,
    /// at the narrowest width that draws the sidebar, 24 and 30 rows tall
    /// (PERSO-359). Below 100 columns the Mail view is one card and has no
    /// Activity pane.
    #[test]
    fn an_entry_taller_than_the_activity_pane_keeps_the_line_it_names() {
        for (width, height) in [(100, 24), (100, 30)] {
            let mut app = App::default_for_tests();
            app.push_status("Synced".to_string(), StatusLevel::Success);
            app.push_status(
                "Approve failed: line 12: Failed to parse frontmatter: the key \
                 \"attachments\" is written more than once"
                    .to_string(),
                StatusLevel::Error,
            );
            let screen = render_view(&mut app, width, height);
            assert!(
                screen.contains("Approve failed:"),
                "{width}x{height}: {screen}"
            );
            assert!(screen.contains("line 12"), "{width}x{height}: {screen}");
            assert!(
                !screen.contains("more than once"),
                "the tail gives way to the start: {width}x{height}: {screen}"
            );
        }
    }

    /// A sidebar shorter than its mailboxes scrolls to keep the open one, or
    /// the highlighted one while the sidebar has the focus, on screen (#0141).
    #[test]
    fn a_short_sidebar_scrolls_to_the_open_mailbox() {
        let mut app = app_with(vec![account("tum", SyncHealth::default())], 0);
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
        app.active_mailbox = 10;
        let shown = render(&app, 30, 7);
        assert!(shown.contains("Folder10"), "{shown}");
        assert!(!shown.contains("Folder00"), "{shown}");

        app.focus = Focus::Sidebar;
        app.sidebar_index = 1;
        let shown = render(&app, 30, 7);
        assert!(shown.contains("Folder01"), "{shown}");
        assert!(!shown.contains("Folder10"), "{shown}");
    }

    /// The persistent surface (#0071): the failing account's reason is drawn
    /// into the sidebar from its own state, with no sync running and no status
    /// line involved, so it cannot be raced away by another account.
    #[test]
    fn the_sidebar_draws_the_active_accounts_sync_failure() {
        let app = app_with(vec![account("perso", failed_at(15, 42))], 0);
        let frame = render(&app, 40, 6);
        assert!(
            frame.contains("sync failed 15:42"),
            "the sidebar must carry the failure; got:\n{frame}"
        );
        assert!(
            frame.contains("IMAP login failed: no such"),
            "and its reason, wrapped rather than cut at the preamble:\n{frame}"
        );
        assert!(frame.contains("user"), "including its tail:\n{frame}");
        assert_eq!(alert_rows(&app), 3, "the block is paid for in the layout");
    }

    /// PERSO-334: a message the sync has given up on is warned about in the
    /// sidebar, by mailbox and UID, in the server's words, with when mp asks
    /// again and that the server still holds it; the warning goes with the
    /// list.
    #[test]
    fn the_sidebar_warns_about_a_message_given_up_on_in_the_servers_words() {
        let mut acct = account(
            "perso",
            SyncHealth::Ok {
                at: chrono::Local::now(),
            },
        );
        let retry = chrono::Local::now() + chrono::Duration::hours(20);
        acct.given_up = vec![mp_protocol::events::GivenUpMessage {
            mailbox: "inbox".to_string(),
            uid: Some(3),
            kind: mp_protocol::events::GivenUpKind::Refused,
            reason: "the server answered NO: Some messages could not be FETCHed".to_string(),
            retry_at: Some(retry.to_rfc3339()),
        }];
        let mut app = app_with(vec![acct], 0);
        let alert = account_alert(&app).expect("an alert");
        assert_eq!(alert.headline, "\u{26a0} 1 message not downloaded");
        assert_eq!(
            alert.reason,
            format!(
                "inbox UID 3, still on the server: the server answered NO: Some messages could \
                 not be FETCHed. mp asks again {}.",
                retry.format("%Y-%m-%d %H:%M")
            )
        );
        let frame = render(&app, 40, 10);
        assert!(frame.contains("1 message not downloaded"), "{frame}");
        assert!(frame.contains("inbox UID 3"), "{frame}");
        assert_eq!(alert_rows(&app), 5);

        app.accounts[0].given_up.clear();
        assert_eq!(
            account_alert(&app),
            None,
            "the list emptied, so did the alert"
        );
    }

    /// A failed sync does not hide the messages given up on: the sidebar
    /// carries both blocks, as the desktop's sidebar carries its badge and
    /// its given-up line, and pays for both in the layout.
    #[test]
    fn a_sync_failure_and_messages_given_up_on_are_both_shown() {
        let mut acct = account("perso", failed_at(15, 42));
        acct.given_up = vec![mp_protocol::events::GivenUpMessage {
            mailbox: "inbox".to_string(),
            uid: Some(3),
            kind: mp_protocol::events::GivenUpKind::Refused,
            reason: "the server answered NO".to_string(),
            retry_at: None,
        }];
        let app = app_with(vec![acct], 0);
        let frame = render(&app, 40, 14);
        assert!(frame.contains("sync failed 15:42"), "{frame}");
        assert!(frame.contains("1 message not downloaded"), "{frame}");
        assert_eq!(alert_rows(&app), 3 + 5);
    }

    /// A healthy account, and an account that has not synced yet, add nothing.
    #[test]
    fn a_healthy_sidebar_says_nothing_about_sync_health() {
        for health in [
            SyncHealth::Unknown,
            SyncHealth::Ok {
                at: chrono::Local::now(),
            },
        ] {
            let app = app_with(vec![account("tum", health)], 0);
            assert_eq!(account_alert(&app), None);
            assert_eq!(alert_rows(&app), 0);
            assert!(!render(&app, 40, 6).contains("sync failed"));
        }
    }

    /// The line follows the account the sidebar is showing, not whichever
    /// account failed last: switching to a healthy account clears it, and the
    /// broken one still carries its own mark.
    #[test]
    fn the_line_follows_the_active_account() {
        let accounts = vec![
            account("perso", failed_at(15, 42)),
            account(
                "tum",
                SyncHealth::Ok {
                    at: chrono::Local::now(),
                },
            ),
        ];
        let mut app = app_with(accounts, 0);
        assert!(account_alert(&app).is_some());
        app.active_account = 1;
        assert_eq!(account_alert(&app), None);
        assert!(app.accounts[0].sync_health.is_failed());
    }

    // -----------------------------------------------------------------------
    // Agent notes (PERSO-429)
    // -----------------------------------------------------------------------

    /// [`mailboxes_app`] with two open, one handed off and three done notes
    /// on its account.
    fn noted_app() -> App {
        let mut app = mailboxes_app();
        app.account_config.name = "perso".to_string();
        app.note_tally.insert(
            "perso".to_string(),
            crate::app::NoteCounts {
                open: 2,
                handed_off: 1,
                done: 3,
            },
        );
        app
    }

    /// Under the mailboxes, after a blank row: the `agent notes` heading in
    /// `text_faint` with a `border` rule to the right padding, then one row
    /// per state, its icon and label muted and its count `text_faint`
    /// against the right padding, in the order open, handed off, done.
    #[test]
    fn the_agent_notes_follow_the_mailboxes_with_a_count_per_state() {
        use crate::glyphs;
        let theme = theme::active();
        // 30 x 14: the five mailboxes on rows 2 to 6, the section on 7 to 11.
        let buffer = render_buffer(&noted_app(), 30, 14);
        assert_eq!(row_text(&buffer, 7).trim_matches(['\u{2502}', ' ']), "");
        assert_eq!(buffer[(2, 8)].symbol(), "a");
        assert!(row_text(&buffer, 8).contains("agent notes \u{2500}"));
        assert_eq!(buffer[(2, 8)].fg, theme.text_faint, "the heading");
        assert_eq!(buffer[(14, 8)].symbol(), "\u{2500}");
        assert_eq!(buffer[(14, 8)].fg, theme.border, "the rule");
        assert_eq!(buffer[(27, 8)].symbol(), "\u{2500}", "to the padding");
        assert_eq!(buffer[(28, 8)].symbol(), " ");
        for (y, icon, label, count) in [
            (9, glyphs::NOTE_OPEN.rich, "open", "2"),
            (10, glyphs::NOTE_HANDED_OFF.rich, "handed off", "1"),
            (11, glyphs::NOTE_DONE.rich, "done", "3"),
        ] {
            let row = row_text(&buffer, y);
            assert_eq!(buffer[(2, y)].symbol(), icon, "{row}");
            assert_eq!(buffer[(2, y)].fg, theme.text_muted, "{row}");
            assert!(row.contains(&format!("{icon} {label} ")), "{row}");
            assert_eq!(buffer[(4, y)].fg, theme.text_muted, "{row}");
            assert_eq!(buffer[(27, y)].symbol(), count, "{row}");
            assert_eq!(buffer[(27, y)].fg, theme.text_faint, "{row}");
        }
    }

    /// No note in any state draws no section at all.
    #[test]
    fn the_agent_notes_are_absent_when_every_count_is_zero() {
        let mut app = noted_app();
        app.note_tally.clear();
        let shown = render(&app, 30, 14);
        assert!(!shown.contains("agent notes"), "{shown}");
        assert!(!shown.contains("handed off"), "{shown}");
    }

    /// A card a row too short for the section drops all of it, never its
    /// heading alone or the first rows.
    #[test]
    fn a_card_too_short_for_the_agent_notes_drops_the_whole_section() {
        let shown = render(&noted_app(), 30, 13);
        assert!(shown.contains("Nursery"), "{shown}");
        assert!(!shown.contains("agent notes"), "{shown}");
        assert!(!shown.contains("open"), "{shown}");
    }

    /// The notes rows are not mailboxes: `j` stops on the last mailbox, a
    /// digit past the mailboxes jumps nowhere, and no notes row is ever
    /// drawn as the cursor.
    #[test]
    fn the_cursor_never_lands_on_an_agent_notes_row() {
        use crate::glyphs;
        use crossterm::event::{KeyCode, KeyEvent};
        let theme = theme::active();
        let mut app = noted_app();
        app.focus = Focus::Sidebar;
        for _ in 0..8 {
            app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        }
        assert_eq!(app.sidebar_index, 4, "the last mailbox");
        let buffer = render_buffer(&app, 30, 14);
        assert_eq!(buffer[(1, 6)].symbol(), glyphs::CURSOR_BAR.rich);
        for y in 7..=11 {
            assert_ne!(buffer[(1, y)].symbol(), glyphs::CURSOR_BAR.rich, "{y}");
            assert_ne!(buffer[(4, y)].bg, theme.surface, "{y}");
        }
        app.handle_key(KeyEvent::from(KeyCode::Char('7')));
        assert_eq!(app.sidebar_index, 4, "no seventh mailbox to jump to");
        assert_eq!(app.focus, Focus::Sidebar);
    }

    // -----------------------------------------------------------------------
    // Today's agenda (PERSO-429)
    // -----------------------------------------------------------------------

    use crate::ui::golden_frames::{calendar_event, timed};
    use mp_protocol::calendar::{CalendarEvent, CalendarEventTime, CalendarInfo};

    /// The calendar `cal` of `perso`, coloured `#3A8DDE`.
    fn blue_calendar() -> CalendarInfo {
        CalendarInfo {
            account: "perso".into(),
            id: "cal".into(),
            name: "Family".into(),
            color: Some("#3A8DDE".into()),
            is_default: true,
            can_edit: true,
            visible: true,
            backend: "graph".into(),
            features: Vec::new(),
        }
    }

    /// `app` in Europe/Berlin holding `events` as read for `perso` on
    /// Thursday 2026-12-10.
    fn with_today(mut app: App, events: Vec<CalendarEvent>) -> App {
        app.account_config.name = "perso".to_string();
        app.calendar_view.zone = "Europe/Berlin".parse().unwrap();
        app.land_today(
            "perso",
            chrono::NaiveDate::from_ymd_opt(2026, 12, 10).unwrap(),
            events,
            vec![blue_calendar()],
        );
        app
    }

    /// A timed event of `cal` on the Thursday from `hour` (UTC, an hour
    /// behind Berlin) for half an hour.
    fn at_hour(id: &str, summary: &str, hour: u32) -> CalendarEvent {
        calendar_event(
            "perso",
            "cal",
            id,
            summary,
            timed(
                &format!("2026-12-10T{hour:02}:00:00Z"),
                &format!("2026-12-10T{hour:02}:30:00Z"),
            ),
        )
    }

    /// Three timed events of the day and an all-day one.
    fn three_and_all_day() -> Vec<CalendarEvent> {
        vec![
            at_hour("e3", "Chalk pictures", 13),
            at_hour("e1", "Q3 ledger with George and the auditors", 9),
            calendar_event(
                "perso",
                "cal",
                "all",
                "Fair day",
                CalendarEventTime::AllDay {
                    start: "2026-12-10".into(),
                    end: "2026-12-11".into(),
                },
            ),
            at_hour("e2", "Chimney sweep", 10),
        ]
    }

    /// At the foot of the card, after a blank row: the `today` heading in
    /// `text_faint` with a `border` rule, then one row per timed event in
    /// start order, a `▎` in its calendar's colour, its Berlin `HH:MM` in
    /// `text_faint` and its title `text_muted`, cut with an ellipsis. The
    /// all-day event has no row.
    #[test]
    fn todays_timed_events_close_the_mail_card() {
        let theme = theme::active();
        // 30 x 14: the five mailboxes on rows 2 to 6, the agenda on 7 to 11.
        let buffer = render_buffer(&with_today(mailboxes_app(), three_and_all_day()), 30, 14);
        assert_eq!(row_text(&buffer, 7).trim_matches(['\u{2502}', ' ']), "");
        assert!(row_text(&buffer, 8).contains("today \u{2500}"));
        assert_eq!(buffer[(2, 8)].symbol(), "t");
        assert_eq!(buffer[(2, 8)].fg, theme.text_faint, "the heading");
        assert_eq!(buffer[(8, 8)].fg, theme.border, "the rule");
        assert_eq!(buffer[(27, 8)].symbol(), "\u{2500}", "to the padding");
        for (y, clock, title) in [
            (9, "10:00", "Q3 ledger with Geo\u{2026}"),
            (10, "11:00", "Chimney sweep"),
            (11, "14:00", "Chalk pictures"),
        ] {
            let row = row_text(&buffer, y);
            assert_eq!(buffer[(2, y)].symbol(), "\u{258e}", "{row}");
            assert_eq!(buffer[(2, y)].fg, Color::Rgb(0x3A, 0x8D, 0xDE), "{row}");
            assert!(row.contains(&format!("\u{258e}{clock} {title}")), "{row}");
            assert_eq!(buffer[(3, y)].fg, theme.text_faint, "{row}");
            assert_eq!(buffer[(9, y)].fg, theme.text_muted, "{row}");
        }
        assert!(!row_text(&buffer, 12).contains("Fair"));
        let shown = render(&with_today(mailboxes_app(), three_and_all_day()), 30, 14);
        assert!(!shown.contains("Fair day"), "{shown}");
    }

    /// A taller card keeps the agenda against its bottom, the rows between
    /// the mailboxes and the heading empty.
    #[test]
    fn the_agenda_stands_at_the_foot_of_a_tall_card() {
        let buffer = render_buffer(&with_today(mailboxes_app(), three_and_all_day()), 30, 18);
        assert!(row_text(&buffer, 12).contains("today \u{2500}"));
        assert!(row_text(&buffer, 15).contains("14:00 Chalk pictures"));
        for y in 7..12 {
            assert_eq!(
                row_text(&buffer, y).trim_matches(['\u{2502}', ' ']),
                "",
                "{y}"
            );
        }
    }

    /// Five events and room for three rows: two events, then `+3 more` in
    /// `text_faint` on the last row.
    #[test]
    fn an_agenda_cut_short_says_how_many_more() {
        let theme = theme::active();
        let events = (0..5)
            .map(|i| at_hour(&format!("e{i}"), &format!("Errand {i}"), 8 + i))
            .collect();
        let buffer = render_buffer(&with_today(mailboxes_app(), events), 30, 14);
        assert!(row_text(&buffer, 9).contains("09:00 Errand 0"));
        assert!(row_text(&buffer, 10).contains("10:00 Errand 1"));
        let last = row_text(&buffer, 11);
        assert!(last.contains("+3 more"), "{last}");
        assert!(!last.contains("Errand"), "{last}");
        let x = (0..30)
            .find(|&x| buffer[(x, 11)].symbol() == "+")
            .expect("the count");
        assert_eq!(buffer[(x, 11)].fg, theme.text_faint);
    }

    /// No timed event today, or none read, draws no section.
    #[test]
    fn a_day_without_timed_events_draws_no_agenda() {
        let all_day: Vec<CalendarEvent> = three_and_all_day()
            .into_iter()
            .filter(|event| event.id == "all")
            .collect();
        let shown = render(&with_today(mailboxes_app(), all_day), 30, 14);
        assert!(!shown.contains("today"), "{shown}");
        let shown = render(&mailboxes_app(), 30, 14);
        assert!(!shown.contains("today"), "{shown}");
    }

    /// Events read for another account are not this one's.
    #[test]
    fn the_agenda_belongs_to_the_account_it_was_read_for() {
        let mut app = with_today(mailboxes_app(), three_and_all_day());
        app.account_config.name = "work".to_string();
        let shown = render(&app, 30, 14);
        assert!(!shown.contains("today"), "{shown}");
    }

    /// The agenda gives way first: a card with room for the notes but not
    /// for both keeps the notes whole; with three rows more it adds the
    /// heading and one event, never the heading alone.
    #[test]
    fn the_agenda_gives_way_before_the_agent_notes() {
        let app = with_today(noted_app(), three_and_all_day());
        let shown = render(&app, 30, 14);
        assert!(shown.contains("handed off"), "{shown}");
        assert!(!shown.contains("today"), "{shown}");
        let shown = render(&app, 30, 16);
        assert!(shown.contains("done"), "{shown}");
        assert!(!shown.contains("today"), "the heading alone: {shown}");
        let buffer = render_buffer(&app, 30, 17);
        assert!(row_text(&buffer, 11).contains("done"));
        assert!(row_text(&buffer, 13).contains("today \u{2500}"));
        assert!(row_text(&buffer, 14).contains("10:00 Q3 ledger"));
    }

    /// The agenda rows are not mailboxes: `j` stops on the last mailbox and
    /// no agenda row is ever drawn as the cursor.
    #[test]
    fn the_cursor_never_lands_on_an_agenda_row() {
        use crate::glyphs;
        use crossterm::event::{KeyCode, KeyEvent};
        let theme = theme::active();
        let mut app = with_today(mailboxes_app(), three_and_all_day());
        app.focus = Focus::Sidebar;
        for _ in 0..8 {
            app.handle_key(KeyEvent::from(KeyCode::Char('j')));
        }
        assert_eq!(app.sidebar_index, 4, "the last mailbox");
        let buffer = render_buffer(&app, 30, 14);
        assert_eq!(buffer[(1, 6)].symbol(), glyphs::CURSOR_BAR.rich);
        for y in 7..=11 {
            assert_ne!(buffer[(1, y)].symbol(), glyphs::CURSOR_BAR.rich, "{y}");
            assert_ne!(buffer[(4, y)].bg, theme.surface, "{y}");
        }
        app.handle_key(KeyEvent::from(KeyCode::Char('8')));
        assert_eq!(app.sidebar_index, 4, "no eighth mailbox to jump to");
    }
}
