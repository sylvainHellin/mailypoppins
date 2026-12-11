use chrono::{DateTime, Utc};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::super::app::{App, EmailEntry, Focus, MemberRecipients, Tz};
use super::super::glyphs;
use super::super::theme;
use super::util::{display_width, take_width, truncate};
use mp_core::parse::readable_recipients;
use mp_protocol::attachment::MessageAttachment;

/// Names a folded recipient list shows before it counts the rest.
const FOLDED_NAMES: usize = 2;

/// A `label: value` row, the label in bold `heading`: the search preview's
/// header rows.
pub(super) fn header_line<'a>(label: &'a str, value: &'a str) -> Line<'a> {
    Line::from(vec![
        Span::styled(
            format!(" {label}: "),
            Style::default()
                .fg(theme::active().heading)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(value, Style::default().fg(theme::active().text)),
    ])
}

/// The header section at the top of the reader card (PERSO-429), one
/// [`Line`] per row at `width` cells, or `None` with no message selected.
///
/// Folded, it is the subject, the sender with the date at the right edge,
/// `to ... · cc ...` with each list cut to a few names and a count, a row
/// for Reply-To and Bcc when the message has them, and the attachment
/// chips. When `Focus::Headers` holds the focus the section unfolds: every
/// recipient list is spelled in full, addresses included, on rows of its
/// own, which is what `headers_scroll` scrolls.
pub(super) fn header_section(app: &App, width: u16) -> Option<Vec<Line<'static>>> {
    let width = width.max(1) as usize;
    let email = app.selected_email()?;
    let now = crate::app::calendar_now();
    let fields = HeaderFields::from_entry(email, now, app.calendar_view.zone)
        .with_member_recipients(email, app.member_recipients().cloned());
    let theme = theme::active();
    let unfolded = app.focus == Focus::Headers;

    let subject = Style::default().fg(theme.text).add_modifier(Modifier::BOLD);
    let mut lines: Vec<Line<'static>> = wrap_cells(&fields.subject, width)
        .into_iter()
        .map(|row| Line::from(Span::styled(row, subject)))
        .collect();
    // In an open conversation (cards-02) the subject is the conversation's:
    // under it who wrote and where the members are, the members before the
    // open one a row each, then the open one's header indented under them,
    // its sender row marked with the cursor bar.
    let indent = match app.open_conversation() {
        Some((_, members, open)) => {
            lines.push(conversation_summary(app, &members, width));
            lines.push(Line::default());
            lines.extend(members[..open].iter().map(|m| member_row(app, m, width)));
            if open > 0 {
                lines.push(Line::default());
            }
            let mut row = vec![Span::styled(
                format!("{:<MEMBER_INDENT$}", glyphs::CURSOR_BAR.get()),
                Style::default().fg(theme.signal),
            )];
            row.extend(
                sender_row(
                    &fields.from,
                    &fields.date_status,
                    width.saturating_sub(MEMBER_INDENT),
                )
                .spans,
            );
            lines.push(Line::from(row).style(Style::default().bg(theme.surface)));
            MEMBER_INDENT
        }
        None => {
            lines.push(Line::default());
            lines.push(sender_row(&fields.from, &fields.date_status, width));
            0
        }
    };
    let indented_from = lines.len();
    let width = width.saturating_sub(indent).max(1);

    if unfolded {
        lines.extend(labelled_rows("to", &fields.to, width));
        for (label, value) in [
            ("cc", &fields.cc),
            ("bcc", &fields.bcc),
            ("reply to", &fields.reply_to),
        ] {
            if let Some(value) = present(value) {
                lines.extend(labelled_rows(label, &readable_recipients(value), width));
            }
        }
    } else {
        let mut first = vec![("to", fields.to.clone())];
        if let Some(cc) = present(&fields.cc) {
            first.push(("cc", folded_names(cc)));
        }
        lines.push(folded_row(&first, width));
        let second: Vec<(&str, String)> = [("reply to", &fields.reply_to), ("bcc", &fields.bcc)]
            .into_iter()
            .filter_map(|(label, value)| present(value).map(|v| (label, folded_names(v))))
            .collect();
        if !second.is_empty() {
            lines.push(folded_row(&second, width));
        }
    }

    if email.has_attachments {
        lines.push(Line::default());
        match app.preview_attachments.attachments() {
            Some(list) => lines.extend(attachment_chip_lines(list, width)),
            None => lines.push(Line::from(chip(
                glyphs::ATTACHMENT.get().to_string(),
                None,
                width,
            ))),
        }
    }
    if indent > 0 {
        for line in &mut lines[indented_from..] {
            line.spans.insert(0, Span::raw(" ".repeat(indent)));
        }
    }
    Some(lines)
}

/// How far a conversation's member rows and the open member's header stand
/// in from the subject: the cursor bar's column and one cell.
const MEMBER_INDENT: usize = 2;

/// The width of a member row's sender column.
const MEMBER_SENDER_W: usize = 18;

/// The members after the open one, a row each, which close the
/// conversation card under its body (cards-02); empty outside an open
/// conversation or with the newest member open.
pub(super) fn conversation_foot(app: &App, width: u16) -> Vec<Line<'static>> {
    let Some((_, members, open)) = app.open_conversation() else {
        return Vec::new();
    };
    members[open + 1..]
        .iter()
        .map(|m| member_row(app, m, width.max(1) as usize))
        .collect()
}

/// Who wrote in the conversation and where its members are, muted under its
/// subject: `Anna Weber and me  ·  2 Inbox · 1 Sent`, cut to `width`.
fn conversation_summary(app: &App, members: &[&EmailEntry], width: usize) -> Line<'static> {
    let mut names: Vec<String> = Vec::new();
    let mut me = false;
    let mut places: Vec<(String, usize)> = Vec::new();
    for member in members {
        if member.member_own() || member.draft_id.is_some() {
            me = true;
        } else {
            let name = crate::app::extract_display_name(&member.from);
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        }
        let label = app.mailbox_label(member.member_mailbox().unwrap_or_default());
        match places.iter_mut().find(|(l, _)| *l == label) {
            Some((_, n)) => *n += 1,
            None => places.push((label, 1)),
        }
    }
    if me {
        names.push("me".to_string());
    }
    let who = match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    };
    let separator = glyphs::SEPARATOR.get();
    let places = places
        .iter()
        .map(|(label, n)| format!("{n} {label}"))
        .collect::<Vec<_>>()
        .join(&format!(" {separator} "));
    let text = format!("{who}  {separator}  {places}");
    Line::from(Span::styled(
        truncate(&text, width),
        Style::default().fg(theme::active().text_muted),
    ))
}

/// One member of an open conversation as a row of its card: the sender as
/// the list names it, the mailbox it lives in with its sidebar icon, a
/// mirrored draft's server state, and its date at the right edge.
fn member_row(app: &App, member: &EmailEntry, width: usize) -> Line<'static> {
    let theme = theme::active();
    let muted = Style::default().fg(theme.text_muted);
    let mailbox = member.member_mailbox().unwrap_or_default();
    let icon = app.mailbox_icon(mailbox);
    let mut place = if icon.is_empty() {
        app.mailbox_label(mailbox)
    } else {
        format!("{icon} {}", app.mailbox_label(mailbox))
    };
    if let Some(sync) = member.draft_sync.and_then(crate::app::draft_sync_word) {
        place = format!("{place}  {sync}");
    }
    // The day as the list names it (cards-02), the daemon's date when the
    // sort key does not parse.
    let date = &super::list::relative_date(
        &member.date_sort,
        crate::app::calendar_now(),
        app.calendar_view.zone,
    )
    .unwrap_or_else(|| member.date_display.clone());
    let room = width.saturating_sub(MEMBER_INDENT + display_width(date) + 1);
    let sender_w = MEMBER_SENDER_W.min(room);
    let sender = truncate(&super::list::member_sender(member), sender_w);
    let pad = sender_w.saturating_sub(display_width(&sender));
    let place = truncate(&place, room.saturating_sub(sender_w + 2));
    let used = MEMBER_INDENT + sender_w + 2 + display_width(&place);
    Line::from(vec![
        Span::raw(" ".repeat(MEMBER_INDENT)),
        Span::styled(
            format!("{sender}{}", " ".repeat(pad)),
            Style::default().fg(theme.text),
        ),
        Span::raw("  "),
        Span::styled(place, muted),
        Span::raw(" ".repeat(width.saturating_sub(used + display_width(date)))),
        Span::styled(date.clone(), muted),
    ])
}

/// The sender row: the name in bold on the left and its address muted beside
/// it, `right` (the date, and a draft's or a conversation member's status
/// before it) at the right edge. The address goes first when room runs out,
/// then the name is cut by display width so `right` keeps its place.
pub(super) fn sender_row(sender: &str, right: &str, width: usize) -> Line<'static> {
    /// The fewest cells an address is shown in; narrower, it is left out.
    const ADDRESS_MIN: usize = 4;
    let theme = theme::active();
    let muted = Style::default().fg(theme.text_muted);
    let right_width = display_width(right);
    let room = width.saturating_sub(right_width + 2);
    let (name, address) = name_and_address(sender);
    let name = truncate(&name, room);
    let mut used = display_width(&name);
    let mut spans = vec![Span::styled(
        name,
        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
    )];
    let address_room = room.saturating_sub(used + 2);
    if let Some(address) = address.filter(|_| address_room >= ADDRESS_MIN) {
        let address = truncate(&address, address_room);
        used += 2 + display_width(&address);
        spans.push(Span::raw("  "));
        spans.push(Span::styled(address, muted));
    }
    spans.push(Span::raw(
        " ".repeat(width.saturating_sub(used + right_width)),
    ));
    spans.push(Span::styled(right.to_string(), muted));
    Line::from(spans)
}

/// A `Name <address>` sender split into its name, quotes dropped, and its
/// address; a bare address or a bare name is the name alone.
fn name_and_address(sender: &str) -> (String, Option<String>) {
    let sender = sender.trim();
    let Some(open) = sender.rfind('<').filter(|_| sender.ends_with('>')) else {
        return (sender.to_string(), None);
    };
    let address = sender[open + 1..sender.len() - 1].trim().to_string();
    let name = sender[..open].trim().trim_matches('"').trim();
    if name.is_empty() {
        (address, None)
    } else {
        (name.to_string(), Some(address))
    }
}

/// The attachment chips, as many to a row as fit in `width` with one cell
/// between them, a chip wider than the row cut to it. A chip is its name and
/// size behind the paperclip on the soft tone, its pill caps its padding.
pub(super) fn attachment_chip_lines(
    attachments: &[MessageAttachment],
    width: usize,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    for attachment in attachments {
        let name = format!("{}{}", glyphs::ATTACHMENT.lead(), attachment.name);
        let spans = chip(name, Some(human_size(attachment.size)), width);
        let chip_width: usize = spans.iter().map(|s| display_width(&s.content)).sum();
        if !row.is_empty() && used + 1 + chip_width > width {
            lines.push(Line::from(std::mem::take(&mut row)));
            used = 0;
        }
        if !row.is_empty() {
            row.push(Span::raw(" "));
            used += 1;
        }
        row.extend(spans);
        used += chip_width;
    }
    if !row.is_empty() {
        lines.push(Line::from(row));
    }
    lines
}

/// One chip: `name`, then `size` muted, on the soft tone between the pill
/// caps, the name cut so the chip fits in `width`.
fn chip(name: String, size: Option<String>, width: usize) -> Vec<Span<'static>> {
    let theme = theme::active();
    let caps = 2;
    let size = size.map(|s| format!(" {s}"));
    let size_width = size.as_deref().map_or(0, display_width);
    let name = truncate(&name, width.saturating_sub(caps + size_width).max(1));
    let mut spans = vec![
        super::widgets::pill_cap(glyphs::PILL_LEFT, theme.soft),
        Span::styled(name, Style::default().fg(theme.text).bg(theme.soft)),
    ];
    if let Some(size) = size {
        spans.push(Span::styled(
            size,
            Style::default().fg(theme.text_muted).bg(theme.soft),
        ));
    }
    spans.push(super::widgets::pill_cap(glyphs::PILL_RIGHT, theme.soft));
    spans
}

/// `bytes` the way a chip names a size: `B`, `KB`, `MB` or `GB` in steps
/// of 1024, one decimal below ten (`1.2 MB`), none from ten on (`248 KB`).
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// A recipient list folded to its first [`FOLDED_NAMES`] names and a count
/// of the rest (`Eve, Fay +1`), each name as the list shows a sender.
fn folded_names(list: &str) -> String {
    let names: Vec<String> = mp_core::addresses::split_addresses(list)
        .iter()
        .map(|address| crate::app::extract_display_name(address))
        .filter(|name| !name.is_empty())
        .collect();
    let shown = names
        .iter()
        .take(FOLDED_NAMES)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    match names.len().saturating_sub(FOLDED_NAMES) {
        0 => shown,
        rest => format!("{shown} +{rest}"),
    }
}

/// One folded row, `label value` pairs apart by a separator, cut to `width`.
fn folded_row(parts: &[(&str, String)], width: usize) -> Line<'static> {
    let theme = theme::active();
    let muted = Style::default().fg(theme.text_muted);
    let text = Style::default().fg(theme.text);
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut left = width;
    for (i, (label, value)) in parts.iter().enumerate() {
        let lead = if i == 0 {
            format!("{label} ")
        } else {
            format!("  {}  {label} ", glyphs::SEPARATOR.get())
        };
        if display_width(&lead) >= left {
            break;
        }
        left -= display_width(&lead);
        spans.push(Span::styled(lead, muted));
        let value = truncate(value, left);
        left -= display_width(&value);
        spans.push(Span::styled(value, text));
    }
    Line::from(spans)
}

/// An unfolded header: `label` muted, then `value` wrapped under it at
/// `width`, its continuation rows indented past the label.
fn labelled_rows(label: &str, value: &str, width: usize) -> Vec<Line<'static>> {
    let theme = theme::active();
    let lead = format!("{label} ");
    let indent = display_width(&lead).min(width / 2);
    wrap_cells(value, width.saturating_sub(indent).max(1))
        .into_iter()
        .enumerate()
        .map(|(i, row)| {
            let head = if i == 0 {
                Span::styled(lead.clone(), Style::default().fg(theme.text_muted))
            } else {
                Span::raw(" ".repeat(indent))
            };
            Line::from(vec![
                head,
                Span::styled(row, Style::default().fg(theme.text)),
            ])
        })
        .collect()
}

/// `text` broken into rows of at most `width` display cells at spaces, a
/// word wider than the row cut where it overflows; at least one row.
fn wrap_cells(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows: Vec<String> = Vec::new();
    let mut row = String::new();
    for word in text.split_whitespace() {
        let needed = display_width(&row) + usize::from(!row.is_empty()) + display_width(word);
        if needed > width && !row.is_empty() {
            rows.push(std::mem::take(&mut row));
        }
        if !row.is_empty() {
            row.push(' ');
        }
        row.push_str(word);
        while display_width(&row) > width {
            let head = take_width(&row, width);
            let head = if head.is_empty() {
                row.chars().take(1).collect()
            } else {
                head
            };
            row = row[head.len()..].to_string();
            rows.push(head);
        }
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }
    rows
}

/// A header value worth a line: `Some` only when the field is present and not
/// blank, so an empty `Cc`/`Bcc`/`Reply-To` never draws an empty row.
fn present(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

/// The owned header strings one message contributes, copied out of the
/// selected [`crate::app::EmailEntry`]. `cc`, `bcc` and `reply_to` keep the
/// header's own text, quoted names and all, so a folded list splits at the
/// right commas; an unfolded one reads them through `readable_recipients`.
struct HeaderFields {
    from: String,
    reply_to: Option<String>,
    to: String,
    cc: Option<String>,
    bcc: Option<String>,
    subject: String,
    date_status: String,
}

impl HeaderFields {
    fn from_entry(email: &EmailEntry, now: DateTime<Utc>, zone: Tz) -> Self {
        // The date as the list names the day, with the time of day after it
        // (cards-01), in the list's zone; the daemon's date when the sort
        // key does not parse.
        let date = super::list::relative_date_time(&email.date_sort, now, zone)
            .unwrap_or_else(|| email.date_display.clone());
        // The date alone for a message of the mailbox in view; a draft and a
        // conversation member from another mailbox name where they are, and
        // a mirrored draft its server state (#0143).
        let status = match email.draft_sync.and_then(crate::app::draft_sync_word) {
            Some(sync) => Some(format!("{}, {sync}", email.status)),
            None => (email.status == "draft"
                || email.draft_id.is_some()
                || email.member_mailbox().is_some())
            .then(|| email.status.clone()),
        };
        HeaderFields {
            from: email.from.clone(),
            reply_to: email.reply_to.clone(),
            to: email.to.clone(),
            cc: email.cc.clone(),
            bcc: email.bcc.clone(),
            subject: email.subject.clone(),
            date_status: match status {
                Some(status) => format!("{status}  {}  {date}", glyphs::SEPARATOR.get()),
                None => date,
            },
        }
    }

    /// An expanded conversation member's recipients, which its thread row
    /// does not carry, from the preview's read of it (PERSO-146); a draft
    /// member has its own from its file, and any other row its listing's.
    fn with_member_recipients(
        mut self,
        email: &EmailEntry,
        recipients: Option<MemberRecipients>,
    ) -> Self {
        if email.member_mailbox().is_none() || email.draft_id.is_some() || !self.to.is_empty() {
            return self;
        }
        if let Some(recipients) = recipients {
            self.to = recipients.to;
            self.cc = self.cc.or(recipients.cc);
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_clock::PinnedNow;
    use crate::app::MessageRef;
    use mp_protocol::attachment::MessageAttachment;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::Terminal;
    use std::sync::Arc;

    /// An `App` whose selected message is `entry`, so the reader has a
    /// message to draw.
    fn app_showing(entry: EmailEntry) -> App {
        let mut app = App::default_for_tests();
        app.emails = Arc::new(vec![entry]);
        app.visible = vec![0];
        app.list_index = 0;
        app
    }

    fn entry(reply_to: Option<&str>, bcc: Option<&str>, has_attachments: bool) -> EmailEntry {
        EmailEntry {
            draft_sync: None,
            msg: Some(MessageRef::new(1)),
            draft_id: None,
            skip: None,
            selector: None,
            from: "Alice".to_string(),
            to: "Bob".to_string(),
            cc: None,
            reply_to: reply_to.map(str::to_string),
            bcc: bcc.map(str::to_string),
            subject: "Subject line".to_string(),
            status: "inbox".to_string(),
            date_display: "2026-08-14".to_string(),
            date_sort: "2026-08-14T09:00:00".to_string(),
            has_attachments,
            read: true,
            answered: false,
            forwarded: false,
            flagged: false,
            is_invite: false,
            note: None,
            conv: None,
        }
    }

    fn attachment(name: &str, size: u64) -> MessageAttachment {
        MessageAttachment {
            part: 0,
            name: name.to_string(),
            size,
            inline: false,
        }
    }

    /// The reader card's rendered glyphs as one string (rows joined by
    /// `\n`), the header section at its top.
    fn render_text(app: &mut App, w: u16, h: u16) -> String {
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| super::super::preview::render_reader(app, frame, Rect::new(0, 0, w, h)))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..h)
            .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn line_text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    /// `app` reading its dates in Europe/Berlin, as the list does.
    fn berlin(mut app: App) -> App {
        app.calendar_view.zone = "Europe/Berlin".parse().unwrap();
        app
    }

    /// The header's date is the list's relative day with the time of day
    /// after it, in the list's zone against now (cards-01): `Today 11:00`
    /// for a letter of 09:00 UTC today, the day and month with the year for
    /// another year's; the daemon's ISO `date_display` when the sort key
    /// does not parse.
    #[test]
    fn the_header_date_reads_relative_with_the_time_of_day() {
        let _now = PinnedNow::set("2026-08-14T12:00:00Z".parse().unwrap());
        let sender_row_end = |mail: EmailEntry| {
            let text = render_text(&mut berlin(app_showing(mail)), 70, 20);
            text.lines()
                .find(|row| row.contains("Alice"))
                .unwrap_or_else(|| panic!("no sender row:\n{text}"))
                .trim_end_matches(['│', ' '])
                .to_string()
        };
        let today = sender_row_end(entry(None, None, false));
        assert!(today.ends_with("  Today 11:00"), "{today:?}");
        let mut old = entry(None, None, false);
        old.date_sort = "2025-03-02T16:30:00".to_string();
        old.date_display = "2025-03-02".to_string();
        let old = sender_row_end(old);
        assert!(old.ends_with("  2 Mar 2025 17:30"), "{old:?}");
        let mut bare = entry(None, None, false);
        bare.date_sort = String::new();
        let bare = sender_row_end(bare);
        assert!(bare.ends_with("  2026-08-14"), "{bare:?}");
    }

    /// The collapsed header (PERSO-429): the subject, then the sender with
    /// the date at the right edge, then `to ... · cc ...`, with no
    /// `From:`/`To:`/`Subj:` labels; a long Cc folds to two names and a
    /// count.
    #[test]
    fn the_collapsed_header_names_sender_date_and_recipients() {
        let _now = PinnedNow::set("2026-08-14T12:00:00Z".parse().unwrap());
        let mut mail = entry(None, None, false);
        mail.cc = Some("Eve <e@x.com>, Fay <f@x.com>, Gus <g@x.com>".to_string());
        let text = render_text(&mut berlin(app_showing(mail)), 70, 20);
        for label in ["From:", "To:", "Subj:", "Cc:", "Date:"] {
            assert!(!text.contains(label), "old label {label}:\n{text}");
        }
        assert!(text.contains("Subject line"), "{text}");
        let sender = text
            .lines()
            .find(|row| row.contains("Alice"))
            .unwrap_or_else(|| panic!("no sender row:\n{text}"));
        assert!(
            sender.trim_end_matches(['│', ' ']).ends_with("Today 11:00"),
            "the date sits at the right edge of the sender row: {sender:?}"
        );
        let to_row = text
            .lines()
            .find(|row| row.contains("to Bob"))
            .unwrap_or_else(|| panic!("no recipients row:\n{text}"));
        assert!(
            to_row.contains(&format!("{}  cc Eve, Fay +1", glyphs::SEPARATOR.rich)),
            "{to_row:?}"
        );
    }

    /// Two chips share one line at 70 cells and wrap onto a second at 50,
    /// each chip its name and size between the pill caps (NOTES.md,
    /// "Reading card").
    #[test]
    fn two_chips_share_a_line_at_70_cells_and_wrap_at_50() {
        let chips = [
            attachment("Q3-household-ledger.pdf", 248 * 1024),
            attachment("cabinet-receipt.jpg", 1_258_291),
        ];
        let wide = attachment_chip_lines(&chips, 70);
        assert_eq!(
            wide.len(),
            1,
            "{:?}",
            wide.iter().map(line_text).collect::<Vec<_>>()
        );
        let row = line_text(&wide[0]);
        assert!(row.contains("Q3-household-ledger.pdf 248 KB"), "{row:?}");
        assert!(row.contains("cabinet-receipt.jpg 1.2 MB"), "{row:?}");
        assert_eq!(row.matches(glyphs::PILL_LEFT.rich).count(), 2, "{row:?}");

        let narrow = attachment_chip_lines(&chips, 50);
        assert_eq!(narrow.len(), 2);
        for line in &narrow {
            assert!(display_width(&line_text(line)) <= 50);
        }
        assert!(line_text(&narrow[1]).contains("cabinet-receipt.jpg"));
    }

    /// A sender in wide characters is cut by display width, not by chars,
    /// so the date keeps its place at the right edge.
    #[test]
    fn a_wide_sender_is_cut_by_display_width() {
        let row = sender_row("山田花子山田花子山田花子", "2026-08-14", 20);
        let text = line_text(&row);
        assert_eq!(display_width(&text), 20, "{text:?}");
        assert!(text.ends_with("2026-08-14"), "{text:?}");
        assert!(text.starts_with("山田花\u{2026}"), "{text:?}");
    }

    /// A `Name <address>` sender reads as the name in bold and the address
    /// muted beside it (cards-07); the address gives way first when the row
    /// is narrow.
    #[test]
    fn the_sender_shows_its_name_then_its_address_muted() {
        let theme = theme::active();
        let row = sender_row("\"Banks, George\" <george@banks.example>", "2026-11-30", 60);
        let text = line_text(&row);
        assert!(
            text.starts_with("Banks, George  george@banks.example "),
            "{text:?}"
        );
        let address = row
            .spans
            .iter()
            .find(|s| s.content.contains("george@"))
            .unwrap();
        assert_eq!(address.style.fg, Some(theme.text_muted));
        assert!(!address.style.add_modifier.contains(Modifier::BOLD));

        let narrow = line_text(&sender_row(
            "George Banks <george@banks.example>",
            "2026-11-30",
            26,
        ));
        assert!(narrow.starts_with("George Banks "), "{narrow:?}");
        assert!(!narrow.contains('<'), "{narrow:?}");
        assert_eq!(display_width(&narrow), 26, "{narrow:?}");

        let bare = line_text(&sender_row("<scanner@example.net>", "Tue", 30));
        assert!(bare.starts_with("scanner@example.net "), "{bare:?}");
    }

    /// Reply-To and Bcc each show when the message carries them (#0096
    /// acceptance 1), on a row of their own under the recipients.
    #[test]
    fn reply_to_and_bcc_show_when_present() {
        let mut app = app_showing(entry(
            Some("noreply@example.com"),
            Some("blind@example.com"),
            false,
        ));
        let text = render_text(&mut app, 60, 20);
        assert!(
            text.contains("reply to noreply@example.com"),
            "missing Reply-To:\n{text}"
        );
        assert!(
            text.contains("bcc blind@example.com"),
            "missing Bcc:\n{text}"
        );
    }

    /// A quoted display name shows unquoted and unescaped, in the sender row
    /// the list's name feeds and in a Cc read off the header; the folded Cc
    /// names, the header section under the focus spells the addresses.
    #[test]
    fn a_quoted_display_name_shows_unquoted() {
        let mut quoted = entry(None, None, false);
        quoted.from = crate::app::extract_display_name(r#""Doe, \"JJ\" Jane" <jane@x.com>"#);
        quoted.cc = Some(r#""Roe, Rob" <rob@x.com>, "c@x.com" <c@x.com>"#.to_string());
        let text = render_text(&mut app_showing(quoted.clone()), 80, 20);
        assert!(text.contains(r#"Doe, "JJ" Jane"#), "{text}");
        assert!(text.contains("cc Roe, Rob, c@x.com"), "{text}");
        assert!(!text.contains('\\'), "{text}");

        let mut app = app_showing(quoted);
        app.focus = Focus::Headers;
        let text = render_text(&mut app, 80, 20);
        assert!(text.contains("cc Roe, Rob <rob@x.com>, c@x.com"), "{text}");
    }

    /// A message without those headers draws neither: no empty rows (#0096,
    /// `present` filter).
    #[test]
    fn reply_to_and_bcc_absent_when_missing() {
        let mut app = app_showing(entry(None, Some("   "), false));
        let text = render_text(&mut app, 60, 20);
        assert!(!text.contains("reply to"), "unexpected Reply-To:\n{text}");
        // A blank Bcc is treated as absent, not drawn as an empty row.
        assert!(!text.contains("bcc"), "blank Bcc must not draw:\n{text}");
    }

    /// A mirrored draft's date names its server state beside its status
    /// (#0143); a draft that is not mirrored reads as before.
    #[test]
    fn a_mirrored_drafts_date_line_names_its_server_state() {
        let mut draft = entry(None, None, false);
        draft.status = "draft".to_string();
        draft.draft_sync = Some(mp_protocol::state::DraftSyncState::Conflict);
        let text = render_text(&mut app_showing(draft.clone()), 60, 20);
        assert!(text.contains("draft, conflict"), "{text}");
        draft.draft_sync = Some(mp_protocol::state::DraftSyncState::Local);
        let text = render_text(&mut app_showing(draft), 60, 20);
        assert!(text.contains("draft") && !text.contains("local"), "{text}");
    }

    /// A message with attachments shows its chips (#0096 acceptance 2): the
    /// names and sizes the daemon listed, or one chip saying so before the
    /// list is known; a message without shows none.
    #[test]
    fn attachment_chips_show_when_the_message_has_attachments() {
        let mut app = app_showing(entry(None, None, true));
        let text = render_text(&mut app, 70, 20);
        assert!(text.contains(glyphs::ATTACHMENT.rich), "no chip:\n{text}");

        app.prime_preview_attachments(vec![attachment("ledger.pdf", 2048)]);
        let text = render_text(&mut app, 70, 20);
        assert!(text.contains("ledger.pdf 2.0 KB"), "{text}");

        let mut plain = app_showing(entry(None, None, false));
        let plain_text = render_text(&mut plain, 70, 20);
        assert!(
            !plain_text.contains(glyphs::ATTACHMENT.rich),
            "chip on plain mail:\n{plain_text}"
        );
    }

    /// Header scroll is clamped to the content: when everything fits, `j` at
    /// the bottom cannot push the metadata into an empty void, so the offset
    /// is pinned back to zero (#0096 acceptance 3, the `saturating_add` defect).
    #[test]
    fn scroll_is_clamped_to_the_content_height() {
        let mut app = app_showing(entry(Some("r@example.com"), None, true));
        app.focus = Focus::Headers;
        // Pretend the user held `j` far past the bottom.
        app.headers_scroll = 50;
        // A tall reader the few header rows fit inside: max_scroll is zero.
        let _ = render_text(&mut app, 60, 30);
        assert_eq!(
            app.headers_scroll, 0,
            "scroll must not run past the content"
        );

        // A short reader holds part of the header section: the scroll
        // stops at its last row, above zero.
        app.headers_scroll = 50;
        let _ = render_text(&mut app, 60, 10);
        assert!(
            (1..50).contains(&app.headers_scroll),
            "{}",
            app.headers_scroll
        );
    }

    /// With no message selected the scroll offset is reset rather than left
    /// pointing into a pane that now shows only the placeholder.
    #[test]
    fn scroll_resets_when_no_message_is_selected() {
        let mut app = App::default_for_tests();
        app.headers_scroll = 7;
        let _ = render_text(&mut app, 60, 10);
        assert_eq!(app.headers_scroll, 0);
    }
}
