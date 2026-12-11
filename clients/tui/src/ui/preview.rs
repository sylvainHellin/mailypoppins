use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Padding, Paragraph, Wrap};
use ratatui::Frame;

use mp_client::format::cancelled_instances_line;
use mp_core::types::EventFrontmatter;

use super::super::app::{App, Focus, MailboxKind};
use super::super::glyphs;
use super::super::theme;
use super::headers;
use super::widgets::{card_title, card_titled};

/// The reader card of the Mail view (PERSO-429): one card holding the header
/// section, a rule, and under it the invitation and note blocks and the body.
///
/// `Focus::Headers` and `Focus::Preview` are both stops on this card
/// (question 3, option A): the title pill names the one that holds the
/// focus, `headers` laying the cursor tone over the header section,
/// `message` otherwise. `headers_scroll` scrolls the header section and
/// `preview_scroll` the body, each on its own.
///
/// While the cursor stands in an open conversation the card is the
/// conversation card (cards-02): its title counts the messages, the header
/// section lists the members before the open one above the open one's
/// header, and the members after it close the card under a rule of their
/// own.
pub(super) fn render_reader(app: &mut App, frame: &mut Frame, area: Rect) {
    let theme = theme::active();
    let headers_focused = app.focus == Focus::Headers;
    let focused = headers_focused || app.focus == Focus::Preview;
    let rule_colour = if focused {
        theme.border_focused
    } else {
        theme.border
    };
    // The title counts what the place pill counts: the letters, the drafts
    // apart (`conversation_position` leaves them out).
    let count = app.open_conversation().map(|(_, members, _)| {
        let letters = members.iter().filter(|e| e.msg.is_some()).count();
        conversation_count(letters, members.len() - letters)
    });
    let name = match (headers_focused, &count) {
        (true, _) => "headers",
        (false, Some(_)) => "conversation",
        (false, None) => "message",
    };
    let muted = |text: String| vec![Span::styled(text, Style::default().fg(theme.text_muted))];
    let after = match (count, app.conversation_position()) {
        (Some(count), _) => muted(count),
        // A message of a flat list names its place in its conversation
        // (PERSO-429), shortened to what fits between the corners: first
        // without ` in conversation`, then without the place at all.
        (None, Some((at, total))) if name == "message" => {
            let room = usize::from(area.width.saturating_sub(2));
            [
                format!("{at} of {total} in conversation"),
                format!("{at} of {total}"),
            ]
            .into_iter()
            .map(muted)
            .find(|after| card_title(name, after.clone(), focused).width() <= room)
            .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let block = card_titled(name, after, focused, None);
    let mut inner = block.inner(area);
    frame.render_widget(block, area);

    // The members after the open one at the foot of the card, under a rule
    // and a blank row, at most a quarter of the card; the header section and
    // the body share what is left.
    let foot = headers::conversation_foot(app, inner.width);
    if !foot.is_empty() && inner.height >= FOOT_MIN_CARD {
        let foot_rows = u16::try_from(foot.len())
            .unwrap_or(u16::MAX)
            .min((inner.height / 4).max(1));
        inner.height -= foot_rows + 2;
        draw_rule(frame, area, inner.bottom(), rule_colour);
        let foot_area = Rect {
            y: inner.bottom() + 2,
            height: foot_rows,
            ..inner
        };
        frame.render_widget(Paragraph::new(foot), foot_area);
    }

    let Some(header) = headers::header_section(app, inner.width) else {
        app.headers_scroll = 0;
        frame.render_widget(
            Paragraph::new("No email selected").style(Style::default().fg(theme.text_muted)),
            inner,
        );
        return;
    };
    if inner.height == 0 || inner.width == 0 {
        return;
    }

    // The header section takes its rows, at most half the card so the body
    // keeps the rest; `headers_scroll` is bounded here, the one place that
    // knows both heights, so `j` at the bottom cannot scroll into a void
    // (#0096).
    let total = u16::try_from(header.len()).unwrap_or(u16::MAX);
    let header_rows = total.clamp(1, (inner.height / 2).max(1));
    app.headers_scroll = app.headers_scroll.min(total.saturating_sub(header_rows));
    let header_area = Rect {
        height: header_rows,
        ..inner
    };
    let rule_y = header_area.bottom().saturating_add(1);
    if headers_focused {
        // The cursor tone over the whole section, the padding included, from
        // under the top border to the row above the rule.
        let tone = Rect {
            x: area.x.saturating_add(1),
            y: area.y.saturating_add(1),
            width: area.width.saturating_sub(2),
            height: rule_y.min(area.bottom()).saturating_sub(area.y + 1),
        };
        frame
            .buffer_mut()
            .set_style(tone, Style::default().bg(theme.surface));
    }
    frame.render_widget(
        Paragraph::new(header).scroll((app.headers_scroll, 0)),
        header_area,
    );

    // The rule under the header section meets both sides of the frame.
    if rule_y < area.bottom().saturating_sub(1) {
        draw_rule(frame, area, rule_y, rule_colour);
    }

    // Under the rule, one blank row, then the invitation and the note as
    // soft-tone blocks and the body, all at most `BODY_MAX_WIDTH` cells wide.
    let top = rule_y.saturating_add(2).min(inner.bottom());
    let width = inner.width.min(BODY_MAX_WIDTH);
    let mut rest = Rect {
        x: inner.x,
        y: top,
        width,
        height: inner.bottom() - top,
    };

    // The parsed event comes from the memo the render pass just refreshed,
    // not from the list entry: the entry carries only the invite flag, and
    // the ics blob is parsed for the selected message alone (#0038 item 6).
    if let Some(event) = app.preview_invite.event() {
        let is_sent = app.active_kind() == MailboxKind::Sent;
        let title = format!("{}Invitation", glyphs::INVITE.lead());
        rest = render_soft_block(title, event_card_lines(event, is_sent), frame, rest);
    }

    // The note on the mail (PERSO-315): what was asked and, once the agent
    // closed it, its result. Read with `note.get` for the cursor row by
    // `App::refresh_preview_note`, so a row with no note costs no call and
    // shows no block.
    if let Some((title, lines)) =
        note_band_lines(app, rest.width.saturating_sub(SOFT_CHROME_WIDTH) as usize)
    {
        rest = render_soft_block(title.trim().to_string(), lines, frame, rest);
    }

    // The body is not part of the entry: it is loaded from the blob store for
    // the selected message only and memoised in `App::preview_body`, refreshed
    // at the top of the render pass (#0038 scope item 5).
    //
    // The wrapped/styled `Vec<Line>` product is memoised too (#0093): before
    // this, `wrap_and_style_body` re-parsed inline markdown and re-wrapped the
    // whole body on every frame -- every scroll keystroke and every idle tick.
    // The cache rebuilds only when the body content, the body width or the
    // theme moved; a scroll then costs one clone of the visible window instead of an
    // O(body length) re-wrap.
    let epoch = app.preview_body.epoch();
    let colours = theme::revision();
    if !app.preview_lines.holds(epoch, rest.width, colours) {
        // One path for every message (#0111, reversing #0091): the stored
        // plain body, which ingest already flattened out of the HTML through
        // `parse::html_to_plain`. The rich html2text render that used to take
        // HTML-dominant mail cost a store open, a raw-RFC822 MIME walk and a
        // span-dense re-render on every cursor move; links, emphasis and
        // tables now collapse into a wrapped block, and `b` / `tb` opens the
        // sender's own markup in the browser when that is not enough.
        //
        // Drop the signature sentinel comments (#0106) so they never show in
        // the preview; `wrap_and_style_body` draws the quote marker as a rule.
        let body = mp_core::draft::strip_signature_sentinels(app.preview_body.text());
        let lines = wrap_and_style_body(&body, rest.width as usize, app.preview_body.quotes_open());
        app.preview_lines.fill(epoch, rest.width, colours, lines);
        if let Some(row) = app.preview_lines.take_place() {
            app.preview_scroll = u16::try_from(row).unwrap_or(u16::MAX);
        }
    }

    // Render just the scrolled window. The lines are pre-wrapped (one `Line`
    // per screen row), so slicing here is exactly what `.scroll()` did over the
    // full vector, at O(visible height) instead of O(body length).
    let visible = app
        .preview_lines
        .visible_slice(app.preview_scroll as usize, rest.height as usize);
    frame.render_widget(Paragraph::new(visible), rest);
}

/// The conversation card's count: `3 messages`, and the drafts apart when
/// there are any, `3 messages · 2 drafts`; singular for one.
fn conversation_count(letters: usize, drafts: usize) -> String {
    let plural = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    let mut count = plural(letters, "message");
    if drafts > 0 {
        count.push_str(&format!(" {} ", glyphs::SEPARATOR.get()));
        count.push_str(&plural(drafts, "draft"));
    }
    count
}

/// The fewest inner rows a reader card needs to give the conversation's
/// later members a foot block; a shorter card leaves them to the list.
const FOOT_MIN_CARD: u16 = 12;

/// A rule across the card `area` at row `y` that meets both sides of its
/// frame.
fn draw_rule(frame: &mut Frame, area: Rect, y: u16, colour: ratatui::style::Color) {
    if area.width < 2 {
        return;
    }
    let line = symbols::line::NORMAL;
    let rule = format!(
        "{}{}{}",
        line.vertical_right,
        line.horizontal.repeat(usize::from(area.width - 2)),
        line.vertical_left
    );
    frame
        .buffer_mut()
        .set_string(area.x, y, rule, Style::default().fg(colour));
}

/// Memoised wrapped/styled preview body (#0093).
///
/// [`wrap_and_style_body`] walks the whole body, parses inline markdown and
/// word-wraps it into one [`Line`] per screen row. Before #0093 that ran on
/// every frame, so every scroll keystroke and every idle tick re-did O(body
/// length) work. This slot holds the product and rebuilds it only when the
/// body content or the pane width changed. Rendering then clones just the
/// visible window, so a scroll costs O(visible height), not O(body length).
///
/// The key is `(body epoch, width, theme revision)`, all compared in O(1):
/// - **body content** -- `PreviewBody::epoch` bumps whenever the previewed
///   text or its identity changes, which covers a selection move, an async
///   body arrival (`prime_preview_body`), and a re-ingest under the same
///   cursor (the `mailbox_load_generation` inside the body key moves).
/// - **width** -- a terminal resize changes `inner_width` and forces a
///   re-wrap.
/// - **theme revision** -- [`theme::revision`] moves on every switch from the
///   command palette (PERSO-440), so no line keeps the old theme's colours.
#[derive(Default)]
pub(crate) struct PreviewLinesCache {
    epoch: u64,
    width: u16,
    colours: u64,
    lines: Vec<Line<'static>>,
    /// The body line each row came from ([`WrappedBody`]).
    sources: Vec<usize>,
    /// The body line the top row showed when the quoted runs were folded or
    /// unfolded (PERSO-429), kept until the refill puts the scroll back on it.
    anchor: Option<usize>,
}

impl PreviewLinesCache {
    /// True when the cache already answers for this `(epoch, width, theme
    /// revision)` key, so the render pass can skip the re-wrap.
    pub(crate) fn holds(&self, epoch: u64, width: u16, colours: u64) -> bool {
        self.epoch == epoch && self.width == width && self.colours == colours
    }

    /// Replace the cached product wholesale.
    fn fill(&mut self, epoch: u64, width: u16, colours: u64, body: WrappedBody) {
        self.epoch = epoch;
        self.width = width;
        self.colours = colours;
        self.lines = body.lines;
        self.sources = body.sources;
    }

    /// Note the body line the row `scroll` shows, so the next refill can
    /// scroll back to it: the quoted runs are about to fold or unfold and
    /// every row below a run moves.
    pub(crate) fn keep_place(&mut self, scroll: usize) {
        self.anchor = self
            .sources
            .get(scroll.min(self.sources.len().saturating_sub(1)))
            .copied();
    }

    /// The scroll that shows the kept body line at the top, taken once: the
    /// first row of the last line at or above it, which is the fold row when
    /// the line went into a folded run.
    fn take_place(&mut self) -> Option<usize> {
        let line = self.anchor.take()?;
        let after = self.sources.partition_point(|&s| s <= line);
        let source = *self.sources.get(after.checked_sub(1)?)?;
        Some(self.sources.partition_point(|&s| s < source))
    }

    /// The `height` rows starting at `scroll`, cloned. The lines are
    /// pre-wrapped, so one line is one row and this is exactly the window
    /// `Paragraph::scroll` would have shown over the full vector.
    fn visible_slice(&self, scroll: usize, height: usize) -> Vec<Line<'static>> {
        let total = self.lines.len();
        let start = scroll.min(total);
        let end = start.saturating_add(height).min(total);
        self.lines[start..end].to_vec()
    }

    #[cfg(test)]
    fn line_count(&self) -> usize {
        self.lines.len()
    }

    #[cfg(test)]
    fn cached_epoch(&self) -> u64 {
        self.epoch
    }

    #[cfg(test)]
    fn cached_width(&self) -> u16 {
        self.width
    }
}

/// The note band's title and lines for the cursor row, wrapped to `width`,
/// or `None` when the row has no note (PERSO-315). The instruction is its
/// preset's label and the text typed; a done note adds its result.
fn note_band_lines(app: &App, width: usize) -> Option<(String, Vec<Line<'static>>)> {
    use mp_protocol::note::NoteState;
    app.selected_email().filter(|e| e.note.is_some())?;
    let note = app.preview_note.note.as_ref()?;
    let (glyph, _) = super::list::note_glyph(note.state);
    let words = match note.state {
        NoteState::Open => "Note",
        NoteState::HandedOff => "Note, handed to the agent",
        NoteState::Done => "Note, done",
    };
    let title = format!(" {glyph} {words} ");
    let instruction = match (app.preview_note.label.as_deref(), note.text.trim()) {
        (Some(label), "") => label.to_string(),
        (Some(label), text) => format!("{label}: {text}"),
        (None, text) => text.to_string(),
    };
    let width = width.max(10);
    let text = Style::default().fg(theme::active().text);
    let mut lines: Vec<Line<'static>> = wrap_words(&instruction, width)
        .into_iter()
        .map(|line| Line::from(Span::styled(line, text)))
        .collect();
    if let Some(result) = note.result.as_deref().filter(|r| !r.trim().is_empty()) {
        let style = Style::default().fg(theme::active().success);
        for (i, line) in wrap_words(&format!("Result: {result}"), width)
            .into_iter()
            .enumerate()
        {
            let style = if i == 0 {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            };
            lines.push(Line::from(Span::styled(line, style)));
        }
    }
    if note.orphaned {
        lines.push(Line::from(Span::styled(
            "Its mail is gone".to_string(),
            Style::default().fg(theme::active().text_faint),
        )));
    }
    Some((title, lines))
}

/// `text` broken into lines of at most `width` columns at spaces, a word
/// longer than the width cut where it overflows; at most eight lines, the
/// band giving way to the body after that.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    const MAX_LINES: usize = 8;
    let mut lines: Vec<String> = Vec::new();
    for paragraph in text.lines() {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let next = if line.is_empty() {
                word.chars().count()
            } else {
                line.chars().count() + 1 + word.chars().count()
            };
            if next > width && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
            while line.chars().count() > width {
                let head: String = line.chars().take(width).collect();
                line = line.chars().skip(width).collect();
                lines.push(head);
            }
        }
        lines.push(line);
    }
    if lines.len() > MAX_LINES {
        lines.truncate(MAX_LINES);
        if let Some(last) = lines.last_mut() {
            last.push_str(glyphs::ELLIPSIS.get());
        }
    }
    lines
}

/// The widest the body runs, in cells, however wide the reader is (NOTES.md,
/// "Reading card"): a line any longer is hard to follow back.
const BODY_MAX_WIDTH: u16 = 84;

/// Columns a soft block spends around its text: two cells of padding on
/// each side.
const SOFT_CHROME_WIDTH: u16 = 4;

/// Rows the body keeps under the soft blocks above it, the gap included, so
/// it never shrinks below two lines of text.
const BODY_KEEPS_ROWS: u16 = 3;

/// Draw a soft-tone block at the top of `area`: `title` in bold, then
/// `lines` wrapped, on the `soft` ground with a row of padding above and
/// below and two cells at each side. It is as tall as its wrapped text but
/// leaves the body [`BODY_KEEPS_ROWS`]; the rest of `area`, one gap row
/// under the block, is returned for what follows.
fn render_soft_block(
    title: String,
    lines: Vec<Line<'static>>,
    frame: &mut Frame,
    area: Rect,
) -> Rect {
    let theme = theme::active();
    let mut text = vec![Line::from(Span::styled(
        title,
        Style::default()
            .fg(theme.heading)
            .add_modifier(Modifier::BOLD),
    ))];
    text.extend(lines);
    let paragraph = Paragraph::new(text).wrap(Wrap { trim: false });
    let rows = paragraph.line_count(area.width.saturating_sub(SOFT_CHROME_WIDTH));
    let height = u16::try_from(rows)
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height.saturating_sub(BODY_KEEPS_ROWS));
    if height == 0 {
        return area;
    }
    let block = Block::default()
        .style(Style::default().bg(theme.soft))
        .padding(Padding::new(2, 2, 1, 1));
    frame.render_widget(paragraph.block(block), Rect { height, ..area });
    let used = height.saturating_add(1).min(area.height);
    Rect {
        y: area.y + used,
        height: area.height - used,
        ..area
    }
}

/// Build the event summary card content (unit-testable): title, time range,
/// location, organizer, own RSVP state, per-attendee statuses, recurrence, and
/// the honest "not synced to Exchange" caveat. `is_sent` flips the framing for
/// our own sent invites (we are the organizer there).
pub fn event_card_lines(event: &EventFrontmatter, is_sent: bool) -> Vec<Line<'static>> {
    let label_style = Style::default()
        .fg(theme::active().heading)
        .add_modifier(Modifier::BOLD);
    let value_style = Style::default().fg(theme::active().text);
    let muted = Style::default().fg(theme::active().text_muted);

    let field = |label: &str, value: String| -> Line<'static> {
        Line::from(vec![
            Span::styled(format!("{label}: "), label_style),
            Span::styled(value, value_style),
        ])
    };

    let mut lines: Vec<Line> = Vec::new();

    if let Some(summary) = event.summary.as_deref() {
        lines.push(Line::from(Span::styled(
            summary.to_string(),
            Style::default()
                .fg(theme::active().accent)
                .add_modifier(Modifier::BOLD),
        )));
    }

    // Cancellation and supersession first: they change what every line below
    // them means (#0031). A cancelled invite is kept and shown, tombstoned --
    // never deleted out from under the user.
    if event.cancelled {
        lines.push(Line::from(Span::styled(
            "Cancelled by the organizer.".to_string(),
            Style::default()
                .fg(theme::active().error)
                .add_modifier(Modifier::BOLD),
        )));
    } else if event.superseded {
        lines.push(Line::from(Span::styled(
            "Superseded: a newer version of this invitation has arrived.".to_string(),
            Style::default()
                .fg(theme::active().warning)
                .add_modifier(Modifier::BOLD),
        )));
    }
    if !event.cancelled && !event.cancelled_instances.is_empty() {
        lines.push(Line::from(Span::styled(
            cancelled_instances_line(&event.cancelled_instances),
            Style::default().fg(theme::active().warning),
        )));
    }

    let when = match (event.start.as_deref(), event.end.as_deref()) {
        (Some(s), Some(e)) => Some(format!("{s}  {}  {e}", glyphs::ARROW_RIGHT.get())),
        (Some(s), None) => Some(s.to_string()),
        _ => None,
    };
    if let Some(when) = when {
        lines.push(field("When", when));
    }
    if !event.recurrence.is_empty() {
        lines.push(field("Repeats", event.recurrence.clone()));
    }
    if let Some(loc) = event.location.as_deref().filter(|s| !s.is_empty()) {
        lines.push(field("Where", loc.to_string()));
    }
    if let Some(org) = event.organizer.as_deref().filter(|s| !s.is_empty()) {
        lines.push(field("Organizer", org.to_string()));
    }

    // Own RSVP state (received invites only; on our sent invite we are the
    // organizer, so own-RSVP is not meaningful).
    if !is_sent {
        lines.push(Line::from(vec![
            Span::styled("Your RSVP: ", label_style),
            Span::styled(humanize_status(&event.rsvp), rsvp_style(&event.rsvp)),
        ]));
    }

    if !event.attendees.is_empty() {
        lines.push(Line::from(Span::styled(
            "Attendees:".to_string(),
            label_style,
        )));
        for att in &event.attendees {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {} {} ", att.address, glyphs::SEPARATOR.get()),
                    value_style,
                ),
                Span::styled(humanize_status(&att.status), rsvp_style(&att.status)),
            ]));
        }
    }

    // Honest caveat (D4): iMIP-only, no Exchange server-calendar sync in v1.
    let caveat = if event.cancelled {
        // No RSVP prompt on a dead version: `V` refuses it (#0031).
        "Cancelled invitations take no response; nothing was sent to Exchange (no Graph in v1)."
    } else if is_sent {
        "Not synced to your Exchange calendar (no Graph in v1)."
    } else {
        "RSVP is emailed to the organizer; not synced to Exchange (no Graph in v1). Press V to respond."
    };
    lines.push(Line::from(Span::styled(caveat.to_string(), muted)));

    lines
}

/// Title-case a lowercase status vocabulary word for display.
fn humanize_status(status: &str) -> String {
    match status {
        "accepted" => "Accepted".to_string(),
        "declined" => "Declined".to_string(),
        "tentative" => "Tentative".to_string(),
        "needs-action" | "" => "No response yet".to_string(),
        other => other.to_string(),
    }
}

fn rsvp_style(status: &str) -> Style {
    match status {
        "accepted" => Style::default().fg(theme::active().success),
        "declined" => Style::default().fg(theme::active().error),
        "tentative" => Style::default().fg(theme::active().warning),
        _ => Style::default().fg(theme::active().text_muted),
    }
}

fn parse_quote_depth(line: &str) -> (usize, &str) {
    let trimmed = line.trim_start();
    let mut depth = 0;
    let mut pos = 0;
    let bytes = trimmed.as_bytes();
    while pos < bytes.len() && bytes[pos] == b'>' {
        depth += 1;
        pos += 1;
        if pos < bytes.len() && bytes[pos] == b' ' {
            pos += 1;
        }
    }
    (depth, &trimmed[pos..])
}

fn parse_inline_markdown(text: &str, base_style: Style) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut i = 0;
    let mut plain = String::new();

    while i < len {
        if i + 1 < len && chars[i] == '*' && chars[i + 1] == '*' {
            if let Some(end) = find_closing(&chars, i + 2, &['*', '*']) {
                if !plain.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut plain), base_style));
                }
                let inner: String = chars[i + 2..end].iter().collect();
                spans.push(Span::styled(inner, base_style.add_modifier(Modifier::BOLD)));
                i = end + 2;
                continue;
            }
        }

        if chars[i] == '*' && (i + 1 >= len || chars[i + 1] != '*') {
            if let Some(end) = find_closing_single(&chars, i + 1, '*') {
                if !plain.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut plain), base_style));
                }
                let inner: String = chars[i + 1..end].iter().collect();
                spans.push(Span::styled(
                    inner,
                    base_style.add_modifier(Modifier::ITALIC),
                ));
                i = end + 1;
                continue;
            }
        }

        if chars[i] == '`' {
            if let Some(end) = find_closing_single(&chars, i + 1, '`') {
                if !plain.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut plain), base_style));
                }
                let inner: String = chars[i + 1..end].iter().collect();
                spans.push(Span::styled(
                    inner,
                    Style::default()
                        .fg(theme::active().code)
                        .bg(theme::active().surface),
                ));
                i = end + 1;
                continue;
            }
        }

        if chars[i] == '[' {
            if let Some((link_text, end)) = parse_markdown_link(&chars, i) {
                if !plain.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut plain), base_style));
                }
                spans.push(Span::styled(
                    link_text,
                    Style::default()
                        .fg(theme::active().accent)
                        .add_modifier(Modifier::UNDERLINED),
                ));
                i = end;
                continue;
            }
        }

        plain.push(chars[i]);
        i += 1;
    }

    if !plain.is_empty() {
        spans.push(Span::styled(plain, base_style));
    }

    if spans.is_empty() {
        spans.push(Span::styled(String::new(), base_style));
    }

    spans
}

fn find_closing(chars: &[char], start: usize, delim: &[char; 2]) -> Option<usize> {
    let len = chars.len();
    let mut i = start;
    while i + 1 < len {
        if chars[i] == delim[0] && chars[i + 1] == delim[1] && i > start {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_closing_single(chars: &[char], start: usize, delim: char) -> Option<usize> {
    (start..chars.len()).find(|&i| chars[i] == delim && i > start)
}

fn parse_markdown_link(chars: &[char], start: usize) -> Option<(String, usize)> {
    let len = chars.len();
    let mut i = start + 1;
    while i < len && chars[i] != ']' {
        i += 1;
    }
    if i >= len {
        return None;
    }
    let text: String = chars[start + 1..i].iter().collect();
    i += 1;
    if i >= len || chars[i] != '(' {
        return None;
    }
    let _paren_start = i + 1;
    while i < len && chars[i] != ')' {
        i += 1;
    }
    if i >= len {
        return None;
    }
    if text.is_empty() {
        return None;
    }
    Some((text, i + 1))
}

fn parse_heading(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start();
    let mut level = 0;
    for ch in trimmed.chars() {
        if ch == '#' {
            level += 1;
        } else {
            break;
        }
    }
    if level > 0 && level <= 6 {
        let rest = trimmed[level..].trim_start();
        if !rest.is_empty() || trimmed.len() > level {
            return Some((level, rest));
        }
    }
    None
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < 3 {
        return false;
    }
    let ch = trimmed.chars().next().unwrap();
    if ch == '-' || ch == '*' || ch == '_' {
        return trimmed.chars().all(|c| c == ch || c == ' ');
    }
    false
}

fn parse_list_item(line: &str) -> Option<(String, &str)> {
    let trimmed = line.trim_start();
    let indent = line.len() - trimmed.len();
    let pad: String = " ".repeat(indent);

    if trimmed.len() >= 2 {
        let first = trimmed.as_bytes()[0];
        if (first == b'-' || first == b'+') && trimmed.as_bytes()[1] == b' ' {
            return Some((format!("{pad}{} ", glyphs::BULLET.get()), &trimmed[2..]));
        }
    }

    let mut num_end = 0;
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            num_end += 1;
        } else {
            break;
        }
    }
    if num_end > 0 && trimmed.len() > num_end + 1 {
        let rest = &trimmed[num_end..];
        if let Some(stripped) = rest.strip_prefix(". ") {
            let number = &trimmed[..num_end];
            return Some((format!("{}{}. ", pad, number), stripped));
        }
    }

    None
}

/// The fewest `>` lines a quoted run needs before the reader folds it.
const QUOTE_FOLD_MIN: usize = 3;

/// A quoted run of body lines the reader folds into one line (PERSO-429):
/// the body lines `start..end`, `quoted` of them `>` lines. The run opens at
/// its attribution line when one stands directly above the first `>` line,
/// and closes on its last `>` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct QuoteRun {
    start: usize,
    end: usize,
    quoted: usize,
}

fn is_fence(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with("```") || trimmed.starts_with("~~~")
}

fn is_quoted(line: &str) -> bool {
    line.trim_start().starts_with('>')
}

/// The quoted runs of `lines` long enough to fold, in order.
///
/// A run starts at an attribution line ("On ... wrote:", "Am ... schrieb
/// ...:") directly followed by a `>` line, or at a `>` line, and takes every
/// `>` line after it, nested ones (`> >`) included. Blank lines between two
/// `>` lines join them into one run; anything else ends it. A run folds only
/// with [`QUOTE_FOLD_MIN`] `>` lines or more, so a line or two quoted inside
/// prose stays in place. Lines inside a code fence are code, never quotes.
fn quote_runs(lines: &[&str]) -> Vec<QuoteRun> {
    let mut runs = Vec::new();
    let mut in_code = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if is_fence(line) {
            in_code = !in_code;
            i += 1;
            continue;
        }
        let attribution = !is_quoted(line)
            && is_attribution(line.trim())
            && lines.get(i + 1).is_some_and(|next| is_quoted(next));
        if in_code || !(attribution || is_quoted(line)) {
            i += 1;
            continue;
        }
        let start = i;
        let mut j = if attribution { i + 1 } else { i };
        let mut end = j;
        let mut quoted = 0;
        while j < lines.len() {
            if is_quoted(lines[j]) {
                quoted += 1;
                j += 1;
                end = j;
            } else if lines[j].trim().is_empty() {
                let next = (j..lines.len())
                    .find(|&k| !lines[k].trim().is_empty())
                    .unwrap_or(lines.len());
                if next < lines.len() && is_quoted(lines[next]) {
                    j = next;
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        if quoted >= QUOTE_FOLD_MIN {
            runs.push(QuoteRun { start, end, quoted });
        }
        i = end;
    }
    runs
}

/// Whether `body` has a quoted run the reader folds, which `T` folds and
/// opens.
pub(crate) fn has_quote_runs(body: &str) -> bool {
    !quote_runs(&body.lines().collect::<Vec<_>>()).is_empty()
}

/// The body as the reader draws it: one [`Line`] per screen row, and for
/// each row the body line it came from (a folded run names its first line),
/// so the reader keeps its place when the quoted runs fold or unfold.
pub(crate) struct WrappedBody {
    lines: Vec<Line<'static>>,
    sources: Vec<usize>,
}

/// Wrap and style `body` to `width`, the quoted runs of [`quote_runs`]
/// folded into one faint `▸ N quoted lines` row each unless `quotes_open`.
fn wrap_and_style_body(body: &str, width: usize, quotes_open: bool) -> WrappedBody {
    let lines: Vec<&str> = body.lines().collect();
    let runs = if quotes_open {
        Vec::new()
    } else {
        quote_runs(&lines)
    };
    let mut runs = runs.into_iter().peekable();
    let mut out = WrappedBody {
        lines: Vec::new(),
        sources: Vec::new(),
    };
    let mut in_code_block = false;
    let mut i = 0;
    while i < lines.len() {
        if let Some(run) = runs.next_if(|run| run.start == i) {
            let faint = Style::default().fg(theme::active().text_faint);
            out.lines.push(Line::from(vec![
                Span::styled(format!("{} ", glyphs::FOLDED.get()), faint),
                Span::styled(format!("{} quoted lines", run.quoted), faint),
            ]));
            out.sources.push(i);
            i = run.end;
            continue;
        }
        push_body_line(lines[i], width, &mut in_code_block, &mut out.lines);
        out.sources.resize(out.lines.len(), i);
        i += 1;
    }
    out
}

/// Append the rows of one body `line` to `result`, wrapped to `width`;
/// `in_code_block` carries the code-fence state from line to line.
fn push_body_line(
    line: &str,
    width: usize,
    in_code_block: &mut bool,
    result: &mut Vec<Line<'static>>,
) {
    // The quote boundary of a reply/forward draft, new or legacy
    // (PERSO-114). It carries no signature; the signature is the body text
    // above it.
    if mp_core::draft::is_quote_marker_line(line) {
        result.push(Line::from(Span::styled(
            "  -- quoted message --".to_string(),
            Style::default().fg(theme::active().text_faint),
        )));
        return;
    }

    if is_fence(line) {
        *in_code_block = !*in_code_block;
        result.push(Line::from(Span::styled(
            line.to_string(),
            Style::default().fg(theme::active().text_faint),
        )));
        return;
    }

    if *in_code_block {
        result.push(Line::from(Span::styled(
            line.to_string(),
            Style::default()
                .fg(theme::active().code)
                .bg(theme::active().surface),
        )));
        return;
    }

    let (depth, content) = parse_quote_depth(line);

    if depth == 0 {
        if is_horizontal_rule(content) {
            let rule: String = glyphs::RULE.get().repeat(width.min(40));
            result.push(Line::from(Span::styled(
                rule,
                Style::default().fg(theme::active().text_faint),
            )));
            return;
        }

        if let Some((level, heading_text)) = parse_heading(content) {
            let style = match level {
                1 => Style::default()
                    .fg(theme::active().heading)
                    .add_modifier(Modifier::BOLD),
                2 => Style::default()
                    .fg(theme::active().accent)
                    .add_modifier(Modifier::BOLD),
                _ => Style::default()
                    .fg(theme::active().accent_alt)
                    .add_modifier(Modifier::BOLD),
            };
            for wrapped in word_wrap(heading_text, width) {
                result.push(Line::from(parse_inline_markdown(&wrapped, style)));
            }
            return;
        }

        if let Some((prefix, item_content)) = parse_list_item(content) {
            let prefix_width = prefix.chars().count();
            let text_width = width.saturating_sub(prefix_width);
            let base_style = Style::default().fg(theme::active().text);
            if text_width < 5 {
                let mut spans = vec![Span::styled(
                    prefix,
                    Style::default().fg(theme::active().accent),
                )];
                spans.extend(parse_inline_markdown(item_content, base_style));
                result.push(Line::from(spans));
            } else {
                let wrapped_lines = word_wrap(item_content, text_width);
                for (i, wrapped) in wrapped_lines.iter().enumerate() {
                    let line_prefix = if i == 0 {
                        prefix.clone()
                    } else {
                        " ".repeat(prefix_width)
                    };
                    let mut spans = vec![Span::styled(
                        line_prefix,
                        Style::default().fg(theme::active().accent),
                    )];
                    spans.extend(parse_inline_markdown(wrapped, base_style));
                    result.push(Line::from(spans));
                }
            }
            return;
        }

        if is_attribution(content.trim()) {
            let style = Style::default()
                .fg(theme::active().text_muted)
                .add_modifier(Modifier::ITALIC);
            for wrapped in word_wrap(content, width) {
                result.push(Line::from(Span::styled(wrapped, style)));
            }
        } else {
            let base_style = Style::default().fg(theme::active().text);
            for wrapped in word_wrap(content, width) {
                result.push(Line::from(parse_inline_markdown(&wrapped, base_style)));
            }
        }
    } else {
        let prefix = format!("{} ", glyphs::VERTICAL_RULE.get()).repeat(depth);
        let prefix_width = depth * 2;
        let text_width = width.saturating_sub(prefix_width);

        let is_attr = is_attribution(content.trim());
        let text_style = if is_attr {
            Style::default()
                .fg(theme::active().text_muted)
                .add_modifier(Modifier::ITALIC)
        } else {
            match depth {
                1 => Style::default().fg(theme::active().text_faint),
                _ => Style::default().fg(theme::active().surface),
            }
        };

        if text_width < 5 {
            let mut spans = vec![Span::styled(
                prefix,
                Style::default().fg(theme::active().accent),
            )];
            if is_attr {
                spans.push(Span::styled(content.to_string(), text_style));
            } else {
                spans.extend(parse_inline_markdown(content, text_style));
            }
            result.push(Line::from(spans));
        } else {
            for wrapped in word_wrap(content, text_width) {
                let mut spans = vec![Span::styled(
                    prefix.clone(),
                    Style::default().fg(theme::active().accent),
                )];
                if is_attr {
                    spans.push(Span::styled(wrapped, text_style));
                } else {
                    spans.extend(parse_inline_markdown(&wrapped, text_style));
                }
                result.push(Line::from(spans));
            }
        }
    }
}

/// Whether `line` introduces a quote: "On ... wrote:" or the German
/// "Am ... schrieb ...:".
fn is_attribution(line: &str) -> bool {
    (line.starts_with("On ") && line.ends_with("wrote:"))
        || (line.starts_with("Am ") && line.contains(" schrieb ") && line.ends_with(':'))
}

fn word_wrap(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![text.to_string()];
    }
    if text.is_empty() {
        return vec![String::new()];
    }

    let mut lines = Vec::new();
    let mut remaining = text;

    while !remaining.is_empty() {
        let char_count = remaining.chars().count();
        if char_count <= width {
            lines.push(remaining.to_string());
            break;
        }

        let byte_at_width: usize = remaining
            .char_indices()
            .nth(width)
            .map_or(remaining.len(), |(i, _)| i);

        let break_at = remaining[..byte_at_width]
            .rfind(' ')
            .map(|i| i + 1)
            .unwrap_or(byte_at_width);

        let (chunk, rest) = remaining.split_at(break_at);
        lines.push(chunk.trim_end().to_string());
        remaining = rest.trim_start();
    }

    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

#[cfg(test)]
mod event_card_tests {
    use super::*;
    use mp_core::types::{EventAttendee, EventFrontmatter};

    pub(super) fn line_text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn sample_event() -> EventFrontmatter {
        EventFrontmatter {
            uid: Some("u@x".to_string()),
            method: Some("REQUEST".to_string()),
            sequence: 0,
            summary: Some("LOC Day planning".to_string()),
            start: Some("2026-07-20T14:00:00+02:00".to_string()),
            end: Some("2026-07-20T15:00:00+02:00".to_string()),
            location: Some("Room 4.12".to_string()),
            organizer: Some("chair@tum.de".to_string()),
            rsvp: "accepted".to_string(),
            recurrence: "Weekly on Monday".to_string(),
            attendees: vec![
                EventAttendee {
                    address: "a@example.com".to_string(),
                    status: "accepted".to_string(),
                },
                EventAttendee {
                    address: "b@example.com".to_string(),
                    status: "needs-action".to_string(),
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn received_card_shows_all_fields_and_rsvp_and_caveat() {
        let text: String = event_card_lines(&sample_event(), false)
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("LOC Day planning"));
        assert!(text.contains("2026-07-20T14:00:00+02:00"));
        assert!(text.contains("Room 4.12"));
        assert!(text.contains("chair@tum.de"));
        assert!(text.contains("Repeats: Weekly on Monday"));
        assert!(text.contains("Your RSVP: Accepted"), "text=\n{text}");
        assert!(text.contains("a@example.com"));
        assert!(text.contains("No response yet")); // b@ needs-action
        assert!(
            text.to_lowercase().contains("not synced to exchange"),
            "caveat missing:\n{text}"
        );
        assert!(text.contains("Press V to respond"));
    }

    #[test]
    fn sent_card_omits_own_rsvp_and_uses_organizer_framing() {
        let text: String = event_card_lines(&sample_event(), true)
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        // On our own sent invite, own-RSVP is not shown (we are organizer).
        assert!(!text.contains("Your RSVP"), "text=\n{text}");
        assert!(text.contains("Not synced to your Exchange calendar"));
        assert!(!text.contains("Press V to respond"));
    }

    /// #0031: the cancellation banner is part of the shared card, so the mail
    /// preview and the Calendar detail say the same thing, and the rest of the
    /// invite is still rendered below it (tombstone, not deletion).
    #[test]
    fn cancelled_card_leads_with_the_banner_and_keeps_the_event() {
        let mut ev = sample_event();
        ev.cancelled = true;
        let text: String = event_card_lines(&ev, false)
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("Cancelled by the organizer."),
            "text=\n{text}"
        );
        assert!(
            text.contains("LOC Day planning"),
            "the event is still shown"
        );
        assert!(text.contains("Room 4.12"));
        assert!(
            !text.contains("Press V to respond"),
            "a cancelled invite takes no RSVP:\n{text}"
        );
    }

    /// A superseded copy says so instead of pretending to be current, and the
    /// cancellation banner wins when both apply.
    #[test]
    fn superseded_card_says_a_newer_version_arrived() {
        let mut ev = sample_event();
        ev.superseded = true;
        let text: String = event_card_lines(&ev, false)
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Superseded"), "text=\n{text}");

        ev.cancelled = true;
        let text: String = event_card_lines(&ev, false)
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Cancelled by the organizer."));
        assert!(!text.contains("Superseded"), "one banner, not two:\n{text}");
    }

    /// A recurring series with individually cancelled occurrences lists them
    /// (truncated) instead of tombstoning the whole series.
    #[test]
    fn cancelled_occurrences_are_listed_on_the_series_card() {
        let mut ev = sample_event();
        ev.cancelled_instances = vec![
            "2026-07-27T12:00:00Z".into(),
            "2026-08-03T12:00:00Z".into(),
            "2026-08-10T12:00:00Z".into(),
            "2026-08-17T12:00:00Z".into(),
        ];
        let text: String = event_card_lines(&ev, false)
            .iter()
            .map(line_text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("4 occurrence(s) cancelled"), "text=\n{text}");
        assert!(text.contains("2026-07-27T12:00:00Z"));
        assert!(text.contains("+1 more"), "the list is truncated:\n{text}");
        assert!(!text.contains("Cancelled by the organizer."));
    }

    #[test]
    fn card_handles_minimal_event() {
        let ev = EventFrontmatter {
            uid: None,
            method: Some("REQUEST".to_string()),
            sequence: 0,
            summary: None,
            start: None,
            end: None,
            location: None,
            organizer: None,
            rsvp: "needs-action".to_string(),
            recurrence: String::new(),
            attendees: vec![],
            ..Default::default()
        };
        let lines = event_card_lines(&ev, false);
        // Own RSVP + caveat still render even with no other fields.
        let text: String = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
        assert!(text.contains("Your RSVP: No response yet"));
        assert!(!lines.is_empty());
    }
}

/// The wrapped-body memo (#0093): the styled lines are built once per
/// `(body epoch, width)` and rendered as a scrolled window, so a
/// scroll or an unrelated keypress no longer re-parses the whole body. What is
/// testable offline is the wrap product, the cache-key discipline, and the
/// windowing; all three are here.
#[cfg(test)]
mod preview_cache_tests {
    use super::event_card_tests::line_text;
    use super::*;

    #[test]
    fn wrapped_lines_are_owned_and_respect_the_width() {
        let body = "the quick brown fox jumps over the lazy dog";
        let lines = wrap_and_style_body(body, 10, false).lines;
        assert!(lines.len() > 1, "a long line wraps to several rows");
        for line in &lines {
            let width: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
            assert!(width <= 10, "row wider than the pane: {width}");
        }
    }

    /// PERSO-114: the quote boundary, new or legacy, is drawn as one faint
    /// rule and never as the raw marker text.
    #[test]
    fn both_quote_markers_render_as_the_quoted_message_rule() {
        for marker in [
            mp_core::draft::QUOTE_MARKER,
            mp_core::draft::LEGACY_QUOTE_MARKER,
        ] {
            let body = format!("My reply\n{marker}\n> quoted");
            let rows: Vec<String> = wrap_and_style_body(&body, 40, false)
                .lines
                .iter()
                .map(line_text)
                .collect();
            assert_eq!(rows.len(), 3, "{rows:?}");
            assert_eq!(rows[1].trim(), "-- quoted message --", "{rows:?}");
            assert!(!rows.iter().any(|r| r.contains(marker)), "{rows:?}");
        }
    }

    #[test]
    fn cache_hits_only_on_matching_epoch_width_and_theme() {
        let mut cache = PreviewLinesCache::default();
        let lines = wrap_and_style_body("hello world", 40, false);
        let n = lines.lines.len();
        cache.fill(7, 40, 3, lines);

        assert!(cache.holds(7, 40, 3), "same key hits");
        assert!(!cache.holds(8, 40, 3), "a new body epoch misses");
        assert!(!cache.holds(7, 41, 3), "a resize misses");
        assert!(!cache.holds(7, 40, 4), "a theme switch misses");
        assert_eq!(cache.line_count(), n);
        assert_eq!(cache.cached_epoch(), 7);
        assert_eq!(cache.cached_width(), 40);
    }

    #[test]
    fn visible_slice_is_the_scrolled_window_and_clamps() {
        let mut cache = PreviewLinesCache::default();
        let body = (0..10)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let lines = wrap_and_style_body(&body, 40, false);
        assert_eq!(lines.lines.len(), 10, "ten short lines, one row each");
        cache.fill(1, 40, 0, lines);

        let window = cache.visible_slice(2, 3);
        assert_eq!(window.len(), 3);
        assert_eq!(line_text(&window[0]), "line 2");
        assert_eq!(line_text(&window[2]), "line 4");

        // Scrolled past the end: an empty window, not a panic.
        assert!(cache.visible_slice(50, 5).is_empty());
        // A window taller than what remains is clamped to the remainder.
        assert_eq!(cache.visible_slice(8, 10).len(), 2);
    }
}

/// The quoted-lines fold (PERSO-429): which runs fold, and how a folded run
/// is drawn.
#[cfg(test)]
mod quote_fold_tests {
    use super::event_card_tests::line_text;
    use super::*;

    fn runs(body: &str) -> Vec<QuoteRun> {
        quote_runs(&body.lines().collect::<Vec<_>>())
    }

    fn rows(body: &str, open: bool) -> Vec<String> {
        wrap_and_style_body(body, 80, open)
            .lines
            .iter()
            .map(line_text)
            .collect()
    }

    const REPLY: &str = "Sounds good, see you then.\n\
        \n\
        On Tue, 8 Dec 2026 at 10:00, Alice <alice@example.com> wrote:\n\
        > Hi Bob,\n\
        > could we move the meeting\n\
        > to Thursday?\n\
        >\n\
        > Best,\n\
        > Alice";

    #[test]
    fn an_attribution_and_six_quoted_lines_fold_into_one_line() {
        assert_eq!(
            runs(REPLY),
            vec![QuoteRun {
                start: 2,
                end: 9,
                quoted: 6
            }]
        );
        let rows = rows(REPLY, false);
        assert_eq!(
            rows,
            ["Sounds good, see you then.", "", "\u{25B8} 6 quoted lines"],
            "{rows:?}"
        );
        let fold = &wrap_and_style_body(REPLY, 80, false).lines[2];
        for span in &fold.spans {
            assert_eq!(span.style.fg, Some(theme::active().text_faint), "{fold:?}");
        }
    }

    #[test]
    fn open_quotes_show_every_line() {
        let rows = rows(REPLY, true);
        assert_eq!(rows.len(), 9, "{rows:?}");
        assert!(rows[2].starts_with("On Tue"), "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("to Thursday?")), "{rows:?}");
        assert!(!rows.iter().any(|r| r.contains('\u{25B8}')), "{rows:?}");
    }

    #[test]
    fn fewer_than_three_quoted_lines_never_fold() {
        assert!(runs("Before\n> one line\nAfter").is_empty());
        assert!(runs("Before\n> one\n> two\nAfter").is_empty());
        assert!(runs("On Mon, Bob wrote:\n> one\n> two").is_empty());
        assert_eq!(
            runs("Before\n> one\n> two\n> three\nAfter"),
            vec![QuoteRun {
                start: 1,
                end: 4,
                quoted: 3
            }]
        );
        assert_eq!(
            rows("Before\n> one\n> two\n> three\nAfter", false),
            ["Before", "\u{25B8} 3 quoted lines", "After"]
        );
    }

    #[test]
    fn nested_quotes_belong_to_the_same_run() {
        let body = "Reply\n> outer\n> > inner one\n>> inner two\n> outer again";
        assert_eq!(
            runs(body),
            vec![QuoteRun {
                start: 1,
                end: 5,
                quoted: 4
            }]
        );
    }

    /// A blank line between two `>` blocks joins them into one run; blank
    /// lines after the last `>` line stay outside it.
    #[test]
    fn a_blank_line_between_quoted_blocks_joins_them() {
        let body = "Reply\n> a\n> b\n\n> c\n\nAfter";
        assert_eq!(
            runs(body),
            vec![QuoteRun {
                start: 1,
                end: 5,
                quoted: 3
            }]
        );
        assert_eq!(
            rows(body, false),
            ["Reply", "\u{25B8} 3 quoted lines", "", "After"]
        );
    }

    /// Prose between two quoted blocks parts them: each block is its own
    /// run, folded only when it is long enough.
    #[test]
    fn prose_between_quoted_blocks_parts_them() {
        let body = "> a\n> b\n> c\nmy answer\n> d\nend";
        assert_eq!(
            runs(body),
            vec![QuoteRun {
                start: 0,
                end: 3,
                quoted: 3
            }]
        );
    }

    #[test]
    fn the_german_attribution_starts_a_run() {
        let body =
            "Danke!\nAm 3. Dez. 2026 um 10:00 schrieb Anna Muster <anna@example.de>:\n> a\n> b\n> c";
        assert_eq!(
            runs(body),
            vec![QuoteRun {
                start: 1,
                end: 5,
                quoted: 3
            }]
        );
        assert!(is_attribution(
            "Am Mi., 3. Dez. 2026 um 10:00 Uhr schrieb Anna <anna@example.de>:"
        ));
        assert!(!is_attribution("Am Ende schrieb er nichts."));
    }

    /// An attribution not followed by a `>` line is prose: it never folds
    /// and is not counted.
    #[test]
    fn an_attribution_without_quoted_lines_is_not_a_run() {
        assert!(runs("On Mon, Bob wrote:\n\n> a\n> b\n> c")[0].start == 2);
    }

    /// A `>` inside a code fence is code, not a quote.
    #[test]
    fn quoted_lines_inside_a_code_fence_do_not_fold() {
        assert!(runs("```\n> a\n> b\n> c\n```").is_empty());
    }

    /// Every row names the body line it came from, a folded run its first
    /// line, so the reader can keep its place across the toggle.
    #[test]
    fn each_row_names_its_source_line() {
        let folded = wrap_and_style_body(REPLY, 80, false);
        assert_eq!(folded.sources, [0, 1, 2]);
        let open = wrap_and_style_body(REPLY, 80, true);
        assert_eq!(open.sources, (0..9).collect::<Vec<_>>());
    }
}

#[cfg(test)]
mod reader_tests {
    use super::super::golden_frames::{mail_fixture, render_buffer, row_text};
    use super::*;
    use crate::app::test_clock::PinnedNow;
    use crate::app::{EmailEntry, MessageRef};
    use crossterm::event::{KeyCode, KeyEvent};
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::Terminal;
    use std::sync::Arc;

    fn entry() -> EmailEntry {
        EmailEntry {
            draft_sync: None,
            msg: Some(MessageRef::new(1)),
            draft_id: None,
            skip: None,
            selector: None,
            from: "Alice".to_string(),
            to: "Bob".to_string(),
            cc: None,
            reply_to: None,
            bcc: None,
            subject: "Subject line".to_string(),
            status: "inbox".to_string(),
            date_display: "2026-08-14".to_string(),
            date_sort: "2026-08-14T09:00:00".to_string(),
            has_attachments: false,
            read: true,
            answered: false,
            forwarded: false,
            flagged: false,
            is_invite: false,
            note: None,
            conv: None,
        }
    }

    /// An `App` reading `entry()` with `body` primed as its text.
    fn app_reading(body: &str) -> App {
        let mut app = App::default_for_tests();
        app.emails = Arc::new(vec![entry()]);
        app.visible = vec![0];
        app.list_index = 0;
        app.prime_preview_body(body);
        app
    }

    fn draw_reader(app: &mut App, w: u16, h: u16) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|frame| render_reader(app, frame, Rect::new(0, 0, w, h)))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn rows(buffer: &Buffer) -> Vec<String> {
        (0..buffer.area().height)
            .map(|y| row_text(buffer, y))
            .collect()
    }

    /// The body wraps at 84 cells however wide the reader is (NOTES.md,
    /// "Reading card"), and the wrap memo is keyed on that width.
    #[test]
    fn the_body_is_at_most_84_cells_wide() {
        let body = "word ".repeat(200);
        let mut app = app_reading(&body);
        let buffer = draw_reader(&mut app, 130, 30);
        let body_rows: Vec<String> = rows(&buffer)
            .into_iter()
            .filter(|r| r.contains("word"))
            .map(|r| r.trim_matches(['│', ' ']).to_string())
            .collect();
        assert!(!body_rows.is_empty());
        for row in &body_rows {
            assert!(row.chars().count() <= 84, "{} cells: {row:?}", row.len());
        }
        assert!(body_rows[0].chars().count() > 70, "{:?}", body_rows[0]);
        assert_eq!(app.preview_lines.cached_width(), 84);
    }

    /// The reader is one card whose title pill names the section that holds
    /// the focus (question 3, option A): `headers` with the header section
    /// in the cursor tone, `message` with the body's.
    #[test]
    fn the_title_pill_names_the_section_that_holds_the_focus() {
        let theme = theme::active();
        let mut app = app_reading("Dear Bob,");
        app.focus = Focus::Headers;
        let buffer = draw_reader(&mut app, 70, 20);
        let rows = rows(&buffer);
        assert!(rows[0].contains("[ headers ]"), "{:?}", rows[0]);
        let subject_y = rows
            .iter()
            .position(|r| r.contains("Subject line"))
            .unwrap();
        assert_eq!(buffer[(2, subject_y as u16)].bg, theme.surface);
        assert_eq!(buffer[(1, subject_y as u16)].bg, theme.surface);
        let body_y = rows.iter().position(|r| r.contains("Dear Bob")).unwrap();
        assert_ne!(buffer[(2, body_y as u16)].bg, theme.surface);

        app.focus = Focus::Preview;
        let buffer = draw_reader(&mut app, 70, 20);
        let rows_preview = super::super::golden_frames::text_rows(&buffer);
        assert!(
            row_text(&buffer, 0).contains("[ message ]"),
            "{rows_preview}"
        );
        assert_ne!(buffer[(2, subject_y as u16)].bg, theme.surface);
        // One card: a single frame, its rule meeting both sides.
        assert_eq!(rows_preview.matches('╭').count(), 1, "{rows_preview}");
        assert!(
            rows_preview.contains('├') && rows_preview.contains('┤'),
            "{rows_preview}"
        );
    }

    /// While the cursor is in an open conversation the reader is the
    /// conversation card (cards-02): its title counts the messages, and its
    /// members run oldest first, one row each, the open one marked with the
    /// cursor bar, wherever the cursor stands in it.
    #[test]
    fn an_open_conversation_lists_its_members_oldest_first() {
        let bar = glyphs::CURSOR_BAR.rich;
        // Friday 31 July: the letters of Saturday to Monday 09:00 UTC read
        // as the list's weekdays, the open one's with its time of day.
        let _now = PinnedNow::set(super::super::golden_frames::FRAME_NOW.parse().unwrap());
        for (list_index, dates) in [
            (2, ["Sat", "Sun", "Mon 11:00"]),
            (3, ["Sat", "Sun 11:00", "Mon"]),
        ] {
            let mut app = super::super::golden_frames::conversation_app();
            app.list_index = list_index;
            app.prime_preview_body("Danke, sieht gut aus.");
            let buffer = draw_reader(&mut app, 70, 40);
            let rows = rows(&buffer);
            assert!(
                rows[0].contains("conversation") && rows[0].contains("3 messages"),
                "{:?}",
                rows[0]
            );
            let date_of = |row: &String| {
                let row = row.trim_end_matches(['\u{2502}', ' ']);
                dates
                    .into_iter()
                    .find(|date| row.ends_with(&format!("  {date}")))
            };
            let members: Vec<&String> = rows.iter().filter(|r| date_of(r).is_some()).collect();
            let found: Vec<&str> = members.iter().filter_map(|r| date_of(r)).collect();
            assert_eq!(found, dates, "cursor {list_index}:\n{}", rows.join("\n"));
            for row in &members {
                assert_eq!(
                    row.contains(bar),
                    date_of(row).is_some_and(|date| date.ends_with("11:00")),
                    "only the open member is marked: {row:?}"
                );
            }
            // The own reply is `Me` as a member row, its sender in full as
            // the open one's header.
            let own = if list_index == 3 { "Sylvain" } else { "Me" };
            assert!(members[1].contains(own), "the own reply: {:?}", members[1]);
        }
    }

    /// The Statusbericht conversation with `drafts` of the user's drafts on
    /// top of its three letters, the header counting `header_count` as the
    /// screenshot sample does (drafts and all), the cursor on the own reply
    /// from Sent, the second letter.
    fn conversation_with_drafts(drafts: usize, header_count: u64) -> App {
        use crate::app::ConvRole;
        let mut app = super::super::golden_frames::conversation_app();
        let mut emails = (*app.emails).clone();
        if let Some(ConvRole::Header(header)) = emails[1].conv.as_mut() {
            header.count = header_count;
        }
        for i in 0..drafts {
            let mut draft = emails[3].clone();
            draft.msg = None;
            draft.draft_id = Some(format!("draft-{i}"));
            draft.status = "draft".into();
            if let Some(ConvRole::Member { mailbox, .. }) = draft.conv.as_mut() {
                *mailbox = mp_core::selector::DRAFTS_MAILBOX.to_string();
            }
            emails.insert(2, draft);
        }
        app.emails = Arc::new(emails);
        app.email_cache = vec![Some(Arc::clone(&app.emails)), None, None, None];
        app.rebuild_visible();
        app.list_index = app
            .visible
            .iter()
            .position(|&i| app.emails[i].msg == Some(MessageRef::new(22)))
            .expect("the own reply is visible");
        app.prime_preview_body("Danke, sieht gut aus.");
        app
    }

    /// The conversation card's title counts what the place pill counts:
    /// the letters, then the drafts apart, whatever the header's own count
    /// says; without drafts it reads as before.
    #[test]
    fn the_conversation_title_counts_letters_and_drafts_apart() {
        for (drafts, header_count, want) in [
            (0, 3, "conversation \u{b7} 3 messages \u{2500}"),
            (
                1,
                4,
                "conversation \u{b7} 3 messages \u{b7} 1 draft \u{2500}",
            ),
            (
                2,
                5,
                "conversation \u{b7} 3 messages \u{b7} 2 drafts \u{2500}",
            ),
        ] {
            let mut app = conversation_with_drafts(drafts, header_count);
            let buffer = draw_reader(&mut app, 70, 40);
            let title = rows(&buffer)[0].clone();
            assert!(title.contains(want), "{drafts} drafts: {title:?}");
            assert_eq!(app.conversation_position(), Some((2, 3)), "{drafts} drafts");
        }
    }

    /// The counts are singular for one.
    #[test]
    fn a_conversation_count_is_singular_for_one() {
        assert_eq!(conversation_count(1, 0), "1 message");
        assert_eq!(conversation_count(1, 1), "1 message \u{b7} 1 draft");
        assert_eq!(conversation_count(4, 3), "4 messages \u{b7} 3 drafts");
    }

    /// The place in an open conversation leaves the drafts out, as the
    /// flat list's does: on a draft there is no place at all.
    #[test]
    fn the_place_in_an_open_conversation_leaves_the_drafts_out() {
        let mut app = conversation_with_drafts(2, 5);
        let order: Vec<Option<MessageRef>> =
            app.visible.iter().map(|&i| app.emails[i].msg).collect();
        let at = |row: Option<i64>| {
            let row = row.map(MessageRef::new);
            order.iter().position(|&r| r == row).unwrap()
        };
        app.list_index = at(Some(23));
        assert_eq!(app.conversation_position(), Some((1, 3)), "the oldest");
        app.list_index = at(Some(21));
        assert_eq!(app.conversation_position(), Some((3, 3)), "the newest");
        app.list_index = at(None);
        assert_eq!(app.conversation_position(), None, "a draft");
    }

    /// The invitation sits inside the reader as a soft-tone block, not a
    /// card of its own.
    #[test]
    fn the_invitation_is_a_soft_block_inside_the_reader() {
        let mut app = mail_fixture();
        let buffer = render_buffer(&mut app, 160, 44);
        let y = (0..44)
            .find(|&y| row_text(&buffer, y).contains("Invitation"))
            .expect("an invitation row");
        let x = row_text(&buffer, y).find("Invitation").unwrap();
        let x = row_text(&buffer, y)[..x].chars().count() as u16;
        assert_eq!(buffer[(x, y)].bg, theme::active().soft);
        let text = super::super::golden_frames::text_rows(&buffer);
        assert!(!text.contains("Body"), "no Body card left:\n{text}");
        assert!(!text.contains("Headers"), "no Headers card left:\n{text}");
    }

    /// Tab steps List, Headers, Body, the sidebar and back to the list,
    /// each stop drawing the reader with its section named in the title
    /// pill.
    #[test]
    fn tab_cycles_list_headers_body_on_a_visible_reader() {
        let mut app = mail_fixture();
        // The subject's ASCII head: a wide character leaves a blank cell
        // after it in the buffer, so the whole subject never matches.
        let subject: String = app
            .selected_email()
            .unwrap()
            .subject
            .chars()
            .take(20)
            .collect();
        for (focus, pill) in [
            (Focus::Headers, "[ headers ]"),
            (Focus::Preview, "[ message ]"),
            (Focus::Sidebar, " message "),
            (Focus::List, " message "),
        ] {
            app.handle_key(KeyEvent::from(KeyCode::Tab));
            assert_eq!(app.focus, focus);
            let buffer = render_buffer(&mut app, 160, 44);
            let text = rows(&buffer).join("\n");
            assert!(text.contains(pill), "{focus:?}:\n{text}");
            assert!(text.contains(&subject), "{focus:?}:\n{text}");
        }
    }

    /// A reply whose quote runs past the reader's height.
    fn long_reply() -> String {
        let quoted: Vec<String> = (1..=30).map(|i| format!("> quoted {i}")).collect();
        format!(
            "Thanks, agreed.\n\nOn Tue, 8 Dec 2026 at 10:00, Alice <alice@example.com> wrote:\n{}\n\nSigned",
            quoted.join("\n")
        )
    }

    /// `T` in the body shows the quoted lines and folds them again; each
    /// press refills the wrap memo (PERSO-429).
    #[test]
    fn t_unfolds_and_folds_the_quoted_lines() {
        let mut app = app_reading(&long_reply());
        app.focus = Focus::Preview;
        let text = rows(&draw_reader(&mut app, 100, 50)).join("\n");
        assert!(text.contains("\u{25B8} 30 quoted lines"), "{text}");
        assert!(!text.contains("quoted 1"), "{text}");
        let folded = app.preview_lines.line_count();

        app.handle_key(KeyEvent::from(KeyCode::Char('T')));
        assert!(app.preview_body.quotes_open());
        let text = rows(&draw_reader(&mut app, 100, 50)).join("\n");
        assert!(
            text.contains("quoted 1") && text.contains("alice@example.com"),
            "{text}"
        );
        assert!(!text.contains('\u{25B8}'), "{text}");
        assert_eq!(app.preview_lines.line_count(), folded + 30);
        assert_eq!(app.preview_lines.cached_epoch(), app.preview_body.epoch());

        app.handle_key(KeyEvent::from(KeyCode::Char('T')));
        let text = rows(&draw_reader(&mut app, 100, 50)).join("\n");
        assert!(text.contains("\u{25B8} 30 quoted lines"), "{text}");
        assert_eq!(app.preview_lines.line_count(), folded);
    }

    /// The fold keeps the reader's place: the line at the top before the
    /// toggle is at the top after it, and a line that went into a folded
    /// run gives way to its fold row.
    #[test]
    fn the_toggle_keeps_the_line_at_the_top() {
        let mut app = app_reading(&long_reply());
        app.focus = Focus::Preview;
        draw_reader(&mut app, 100, 50);
        // Folded: 0 thanks, 1 blank, 2 fold, 3 blank, 4 Signed.
        app.preview_scroll = 4;
        app.handle_key(KeyEvent::from(KeyCode::Char('T')));
        draw_reader(&mut app, 100, 50);
        assert_eq!(app.preview_scroll, 34, "Signed stays on top");

        app.preview_scroll = 10;
        app.handle_key(KeyEvent::from(KeyCode::Char('T')));
        draw_reader(&mut app, 100, 50);
        assert_eq!(
            app.preview_scroll, 2,
            "the fold row takes the quoted line's place"
        );

        // Scrolled past the end: no panic, the last row.
        app.preview_scroll = 500;
        app.handle_key(KeyEvent::from(KeyCode::Char('T')));
        draw_reader(&mut app, 100, 50);
        assert_eq!(app.preview_scroll, 34);
    }

    /// Each message opens folded: the unfolded state drops when another
    /// message opens, and holds while the same one is re-read.
    #[test]
    fn another_message_opens_folded() {
        let mut app = app_reading(&long_reply());
        app.focus = Focus::Preview;
        app.handle_key(KeyEvent::from(KeyCode::Char('T')));
        assert!(app.preview_body.quotes_open());
        app.prime_preview_body(long_reply());
        assert!(app.preview_body.quotes_open(), "a re-read keeps it open");

        let mut second = entry();
        second.msg = Some(MessageRef::new(2));
        app.emails = Arc::new(vec![entry(), second]);
        app.visible = vec![0, 1];
        app.list_index = 1;
        app.prime_preview_body(long_reply());
        assert!(!app.preview_body.quotes_open());
        let text = rows(&draw_reader(&mut app, 100, 50)).join("\n");
        assert!(text.contains("\u{25B8} 30 quoted lines"), "{text}");
    }
}

#[cfg(test)]
mod position_title_tests {
    use ratatui::backend::TestBackend;
    use ratatui::layout::Rect;
    use ratatui::Terminal;

    use super::super::golden_frames as gf;
    use super::render_reader;
    use crate::app::App;

    /// The reader card's top row on a card `width` columns wide.
    fn top_row(app: &mut App, width: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 12)).unwrap();
        terminal
            .draw(|frame| render_reader(app, frame, Rect::new(0, 0, width, 12)))
            .unwrap();
        gf::row_text(terminal.backend().buffer(), 0)
    }

    /// A title too long for its card first drops ` in conversation`, then
    /// the count, and never writes over the card's corners (PERSO-429).
    #[test]
    fn a_narrow_reader_card_shortens_the_title_and_keeps_its_corners() {
        let mut app = gf::mail_fixture();
        app.prime_thread_position(1, &[40, 12, 1, 50, 3]);
        let wide = top_row(&mut app, 60);
        assert!(
            wide.contains(" message \u{b7} 3 of 5 in conversation "),
            "{wide}"
        );
        for (width, shown) in [(30, " message \u{b7} 3 of 5 "), (16, " message ")] {
            let row = top_row(&mut app, width);
            assert!(row.contains(shown), "{width}: {row}");
            assert!(!row.contains("conversation"), "{width}: {row}");
            assert!(row.starts_with('\u{256D}'), "{width}: {row}");
            assert!(row.ends_with('\u{256E}'), "{width}: {row}");
        }
        let row = top_row(&mut app, 16);
        assert!(!row.contains(" of "), "{row}");
    }
}
