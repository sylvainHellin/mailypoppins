use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

use super::super::app::{App, MailboxKind, View};
use super::super::{glyphs, theme};
use super::util::display_width;
use super::widgets;

/// Rows the top line takes: the line, and the gap row under it.
pub(super) const TOP_LINE_HEIGHT: u16 = 2;

/// The narrowest line that still shows the account's address.
const ADDRESS_MIN_WIDTH: u16 = 120;

/// The top line of the screen (PERSO-429): the three views as pills, the
/// current one in the link colour, and on the right the active account
/// with the count of unread mail in its Inbox as an orange pill.
pub(super) fn render_top_line(app: &App, frame: &mut Frame, area: Rect) {
    let t = theme::active();
    // One cell in from either edge, where the cards' frames stand.
    let line = Rect {
        x: area.x.saturating_add(1),
        width: area.width.saturating_sub(2),
        height: area.height.min(1),
        ..area
    };
    if line.width == 0 || line.height == 0 {
        return;
    }
    let total = usize::from(line.width);

    let views = [
        (View::Mail, glyphs::VIEW_MAIL, "mail"),
        (View::Contacts, glyphs::VIEW_CONTACTS, "contacts"),
        (View::Calendar, glyphs::VIEW_CALENDAR, "calendar"),
    ];
    let mut left: Vec<Span> = Vec::with_capacity(views.len() * 4);
    let mut left_width = 0;
    for (i, (view, glyph, name)) in views.into_iter().enumerate() {
        if i > 0 {
            left.push(Span::raw(" "));
            left_width += 1;
        }
        let text = format!(" {}{name} ", glyph.lead());
        left_width += display_width(&text) + 2;
        left.extend(if view == app.view {
            widgets::pill(text, t.accent, t.ink, true)
        } else {
            widgets::pill(text, t.soft, t.text_muted, false)
        });
    }

    // The right group, from its end: the unread pill, the address where the
    // line is wide, the name, the icon; the address and then the name give
    // way where they would reach the view pills.
    let unread = inbox_unread(app);
    let count = (unread > 0).then(|| format!(" {unread} "));
    let count_width = count.as_ref().map_or(0, |c| display_width(c) + 2);
    let name = app.account_config.name.as_str();
    let address = mp_core::parse::extract_email_address(&app.account_config.default_from);
    let show_address = area.width >= ADDRESS_MIN_WIDTH && !address.is_empty();
    let room = total.saturating_sub(left_width + 2);
    // The icon and the space after it, none where the plain set leaves the
    // icon out.
    let icon = glyphs::ACCOUNT.lead();
    let icon_width = display_width(&icon);
    let with_name = icon_width + display_width(name) + 1 + count_width;
    let with_address = with_name + 2 + display_width(&address);
    let (show_name, show_address) = if show_address && with_address <= room {
        (true, true)
    } else {
        (!name.is_empty() && with_name <= room, false)
    };

    let mut right: Vec<Span> = Vec::with_capacity(8);
    let mut right_width = 0;
    if show_name {
        if !icon.is_empty() {
            right.push(Span::styled(
                glyphs::ACCOUNT.get(),
                Style::default().fg(t.text_muted),
            ));
            right.push(Span::raw(" "));
        }
        right.push(Span::styled(
            name.to_string(),
            Style::default().fg(t.text).add_modifier(Modifier::BOLD),
        ));
        right_width += icon_width + display_width(name);
        if show_address {
            right.push(Span::styled(
                format!("  {address}"),
                Style::default().fg(t.text_faint),
            ));
            right_width += 2 + display_width(&address);
        }
    }
    if let Some(count) = count.filter(|_| count_width < room) {
        if right_width > 0 {
            right.push(Span::raw(" "));
            right_width += 1;
        }
        right_width += count_width;
        right.extend(widgets::pill(count, t.signal, t.ink, true));
    }

    let mut spans = left;
    if right_width > 0 {
        let pad = total.saturating_sub(left_width + right_width);
        spans.push(Span::raw(" ".repeat(pad)));
        spans.extend(right);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), line);
}

/// The unread messages of the active account's Inbox, as the daemon's
/// `mailbox.list` last counted them: the whole mailbox, where the list in
/// memory may be a window of it. A flag change reaches the client as a
/// counts invalidate that asks `mailbox.list` again, so the count follows a
/// message read here or elsewhere.
fn inbox_unread(app: &App) -> usize {
    app.mailboxes
        .iter()
        .position(|m| m.kind == MailboxKind::Inbox)
        .and_then(|inbox| app.mailbox_unread.get(inbox).copied())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use ratatui::buffer::Buffer;
    use ratatui::style::Modifier;

    use super::super::golden_frames::{self as gf, render_buffer};
    use crate::app::{App, View};
    use crate::glyphs;

    const ADDRESS: &str = "mary@poppins.example";

    /// The Mail view's fixture on the account `poppins`.
    fn app() -> App {
        let mut app = gf::mail_fixture();
        app.account_config.name = "poppins".to_string();
        app.account_config.default_from = format!("Mary Poppins <{ADDRESS}>");
        app
    }

    fn top_row(app: &mut App, width: u16) -> (Buffer, String) {
        let buffer = render_buffer(app, width, gf::HEIGHT);
        let row = gf::row_text(&buffer, 0);
        (buffer, row)
    }

    /// The three views stand as pills from the line's second cell, one
    /// cell apart: the current one filled in the link colour with bold
    /// `ink` text, the others soft and muted.
    #[test]
    fn the_view_pills_highlight_the_current_view() {
        let t = crate::theme::active();
        let (mail, contacts, calendar) = (
            glyphs::VIEW_MAIL.rich,
            glyphs::VIEW_CONTACTS.rich,
            glyphs::VIEW_CALENDAR.rich,
        );
        let pills = format!(" [ {mail} mail ] [ {contacts} contacts ] [ {calendar} calendar ]");
        // The first letter of each name: x of `mail`, `contacts`, `calendar`.
        let names = [
            (View::Mail, 5, "m"),
            (View::Contacts, 16, "c"),
            (View::Calendar, 31, "c"),
        ];
        for (view, _, _) in names {
            let mut app = app();
            app.view = view;
            let (buffer, row) = top_row(&mut app, gf::WIDTH);
            assert!(row.starts_with(&pills), "{view:?}: {row}");
            for (other, x, letter) in names {
                let cell = &buffer[(x, 0)];
                assert_eq!(cell.symbol(), letter, "{view:?}: {other:?} at {x}");
                let (fill, fg, bold) = if other == view {
                    (t.accent, t.ink, true)
                } else {
                    (t.soft, t.text_muted, false)
                };
                assert_eq!((cell.bg, cell.fg), (fill, fg), "{view:?}: {other:?}");
                assert_eq!(
                    cell.modifier.contains(Modifier::BOLD),
                    bold,
                    "{view:?}: {other:?}"
                );
                let cap = &buffer[(x - 4, 0)];
                assert_eq!(cap.symbol(), glyphs::PILL_LEFT.rich, "{other:?} cap");
                assert_eq!(cap.fg, fill, "{view:?}: {other:?} cap colour");
            }
        }
    }

    /// On the right, one cell from the edge: the account icon, its name in
    /// bold, its address where the line is wide enough, and the unread
    /// count of its Inbox as an orange pill.
    #[test]
    fn the_account_and_its_unread_count_close_the_line() {
        let t = crate::theme::active();
        let icon = glyphs::ACCOUNT.rich;
        let (buffer, row) = top_row(&mut app(), gf::WIDTH);
        assert!(
            row.ends_with(&format!("{icon} poppins  {ADDRESS} [ 2 ] ")),
            "{row}"
        );
        let w = gf::WIDTH;
        let count = &buffer[(w - 4, 0)];
        assert_eq!(count.symbol(), "2");
        assert_eq!((count.bg, count.fg), (t.signal, t.ink), "the unread pill");
        let at = |text: &str| row[..row.find(text).unwrap()].chars().count() as u16;
        let name = &buffer[(at("poppins"), 0)];
        assert_eq!(name.fg, t.text, "the name is text");
        assert!(name.modifier.contains(Modifier::BOLD), "and bold");
        assert_eq!(
            buffer[(at(ADDRESS), 0)].fg,
            t.text_faint,
            "the address is faint"
        );
        assert_eq!(buffer[(at(icon), 0)].fg, t.text_muted, "the icon is muted");
    }

    /// The unread count is the Inbox's, whichever mailbox the list shows,
    /// and the pill is gone where nothing is unread.
    #[test]
    fn the_unread_pill_counts_the_inbox_and_hides_at_zero() {
        let mut app = app();
        app.mailbox_unread = vec![2, 0, 0, 9];
        app.active_mailbox = 3;
        app.emails = Default::default();
        app.visible.clear();
        let (_, row) = top_row(&mut app, gf::WIDTH);
        assert!(row.ends_with(&format!("{ADDRESS} [ 2 ] ")), "{row}");

        let mut app = self::app();
        app.mailbox_unread = vec![0, 0, 0, 9];
        let (_, row) = top_row(&mut app, gf::WIDTH);
        assert!(row.ends_with(&format!("poppins  {ADDRESS} ")), "{row}");
        assert!(!row.contains("[ 0 ]"), "{row}");
    }

    /// The pill shows the Inbox's unread count as `mailbox.list` answers
    /// it, not the unread rows of the list in memory: a list loaded as a
    /// window of a longer Inbox holds fewer of them.
    #[test]
    fn the_unread_pill_is_the_daemons_count() {
        struct Daemon;
        impl crate::queries::Queries for Daemon {
            fn call(
                &self,
                method: &str,
                _: serde_json::Value,
            ) -> anyhow::Result<serde_json::Value> {
                // The open row's conversation, asked beside its body, has
                // nothing to do with the count.
                if method == "message.thread" {
                    anyhow::bail!("no conversation");
                }
                assert_eq!(method, "mailbox.list");
                Ok(serde_json::json!({"mailboxes": [
                    {"role": "inbox", "slug": "inbox", "label": "Inbox", "total": 240, "unread": 42},
                    {"role": "drafts", "slug": "drafts", "label": "Drafts", "total": 2},
                    {"role": "sent", "slug": "sent", "label": "Sent", "total": 41},
                    {"role": "archive", "slug": "archive", "label": "Archive", "total": 128, "unread": 7},
                ]}))
            }
        }
        let mut app = app();
        app.session = Some(crate::session::Session::serving(|| Daemon));
        app.recount_all_mailboxes();
        let (_, row) = top_row(&mut app, gf::WIDTH);
        assert!(row.ends_with(&format!("{ADDRESS} [ 42 ] ")), "{row}");
    }

    /// At 80 columns the address gives way and the rest still fits: the
    /// view pills, the account's name and the unread pill.
    #[test]
    fn an_80_column_line_drops_the_address() {
        let (_, row) = top_row(&mut app(), 80);
        let icon = glyphs::ACCOUNT.rich;
        assert!(row.starts_with(" [ "), "{row}");
        assert!(row.ends_with(&format!("{icon} poppins [ 2 ] ")), "{row}");
        assert!(!row.contains(ADDRESS), "{row}");
        assert_eq!(row.chars().count(), 80, "{row}");
    }

    /// The gap row under the top line stays empty.
    #[test]
    fn the_row_under_the_top_line_is_a_gap() {
        let buffer = render_buffer(&mut app(), gf::WIDTH, gf::HEIGHT);
        assert_eq!(gf::row_text(&buffer, 1).trim(), "");
    }
}
