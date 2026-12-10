use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use ratatui::Frame;

use super::super::app::{App, Focus, StatusLevel};
use super::super::theme;
use super::util::{display_width, pane_border_style, take_width, truncate};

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
            headline: "\u{26a0} login rejected".to_string(),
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
            "\u{26a0} 1 message not downloaded".to_string()
        } else {
            format!("\u{26a0} {count} messages not downloaded")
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
            kept.push('\u{2026}');
            *last = kept;
        }
    }
    lines.resize(rows, String::new());
    lines
}

/// Hard-wrap `text` on word boundaries into as many lines of at most `width`
/// display cells as it takes, breaking a word longer than `width`. A `width`
/// of zero yields no lines.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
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
    let border_style = pane_border_style(app.focus, Focus::Sidebar);
    let sidebar_title = if app.accounts.len() > 1 {
        format!(" {} ", app.account_config.name.to_uppercase())
    } else {
        " Mail ".to_string()
    };
    let block = Block::default()
        .title(sidebar_title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border_style)
        .style(Style::default().bg(theme::active().bg));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();

    // A sidebar taller than its pane scrolls (#0141): an account whose server
    // lists more folders than the terminal has rows keeps the highlighted
    // mailbox, or the open one, on screen rather than below the border.
    let rows = (inner.height as usize).saturating_sub(alert_rows(app) as usize);
    let anchor = if app.focus == Focus::Sidebar {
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

    for (i, mb) in app.mailboxes.iter().enumerate().skip(skip).take(rows) {
        let is_selected = i == app.active_mailbox;
        let is_highlighted = app.focus == Focus::Sidebar && i == app.sidebar_index;
        let count = app.mailbox_counts.get(i).copied().unwrap_or(0);

        let marker = if is_selected { ">" } else { " " };

        let count_col = if opening {
            "··".to_string()
        } else {
            format!("{count:>2}")
        };
        let label = format!("{} {} {} {}", marker, mb.icon, mb.label, count_col);

        let style = if is_highlighted {
            Style::default()
                .fg(theme::active().selection)
                .add_modifier(Modifier::BOLD)
        } else if is_selected {
            Style::default().fg(theme::active().accent)
        } else {
            Style::default().fg(theme::active().text)
        };

        lines.push(Line::from(Span::styled(label, style)));
    }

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

    let sidebar_content = Paragraph::new(lines);
    frame.render_widget(sidebar_content, inner);
}

pub(super) fn render_activity_log(app: &App, frame: &mut Frame, area: Rect) {
    let block = Block::default()
        .title(" Activity ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        // The plain unfocused pane border, not `accent_alt`: in the terminal
        // theme `accent_alt` and `border_focused` are both Cyan, so the log
        // panel used to read as the focused pane.
        .border_style(Style::default().fg(theme::active().border))
        .style(Style::default().bg(theme::active().bg));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if app.status_log.is_empty() {
        let empty = Paragraph::new("  No activity yet")
            .style(Style::default().fg(theme::active().text_muted));
        frame.render_widget(empty, inner);
        return;
    }

    // An entry wraps over as many rows as it needs, its continuation rows
    // indented under the message, so a refusal that names the line of a draft
    // reads whole instead of ending in an ellipsis (PERSO-359); only an entry
    // taller than the pane is cut, after its first rows. The newest rows stay
    // at the bottom; the oldest scroll off the top.
    let visible = inner.height as usize;
    let width = inner.width.saturating_sub(7) as usize;
    let mut lines: Vec<Line> = Vec::new();
    for entry in app.status_log.iter().rev() {
        if lines.len() >= visible {
            break;
        }
        let time = entry.timestamp.format("%H:%M").to_string();
        let color = match entry.level {
            StatusLevel::Success => theme::active().success,
            StatusLevel::Error => theme::active().error,
            StatusLevel::Warning => theme::active().warning,
            StatusLevel::Info => theme::active().info,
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
                    format!(" {time} ")
                } else {
                    " ".repeat(7)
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
    let skip = lines.len().saturating_sub(visible);
    let lines: Vec<Line> = lines.into_iter().skip(skip).collect();

    let content = Paragraph::new(lines);
    frame.render_widget(content, inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_core::sync_health::SyncHealth;
    use ratatui::backend::TestBackend;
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

    /// The rendered Activity pane, one string per terminal row.
    fn render_activity(app: &App, width: u16, height: u16) -> Vec<String> {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render_activity_log(app, frame, frame.area()))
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
        // 30 wide leaves 28 inside the border and 21 beside the time; 7 tall
        // leaves 5 rows: the refusal takes four, `Synced` one, and the
        // oldest entry is pushed off the top.
        let rows = render_activity(&app, 30, 7);
        let inner: Vec<&str> = rows[1..6].iter().map(|r| r.as_str()).collect();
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
    /// at 80 and at 100 columns (PERSO-359).
    #[test]
    fn an_entry_taller_than_the_activity_pane_keeps_the_line_it_names() {
        for (width, height) in [(80, 24), (100, 30)] {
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
}
