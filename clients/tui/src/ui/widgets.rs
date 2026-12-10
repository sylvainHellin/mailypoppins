//! Shared modal / panel primitives (#0032, ported from herdr's
//! `src/ui/widgets.rs`).
//!
//! Before this module every overlay re-implemented the same `Flex::Center`
//! horizontal+vertical layout dance plus its own `Clear` + bordered `Block`,
//! which drifted into subtly inconsistent margins and border styles. These
//! primitives centralize that so overlays share one shell:
//!
//! - [`render_panel_shell`]: the overlay panel of the cards design, a
//!   square `panel_bg` fill with no line frame, padded, inside a margin
//!   cleared to the canvas, its title a pill; returns the content `Rect`;
//! - [`render_panel_title`], [`render_panel_edge`], [`render_panel_rule`]:
//!   the title pill, a line in a padding row, a rule across the panel;
//! - [`centered_modal_rect`] / [`render_modal_shell`]: centered, clamped
//!   popup;
//! - [`modal_stack_areas`]: split a modal's inner area into
//!   header / content / footer rows;
//! - [`render_action_button`]: the ` esc close ` accent chip;
//! - [`focus_style`]: the focused row of a form or chooser;
//! - [`card`]: the rounded, padded block every pane is drawn in, its
//!   title a pill when the pane has the focus;
//! - `panel_contrast_fg` lives on [`super::super::theme::Theme`].

use ratatui::layout::{Alignment, Constraint, Direction, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph};
use ratatui::Frame;

use super::super::glyphs;
use super::super::theme::{Depth, Theme};

/// Dim every cell of `area` by OR-ing in `Modifier::DIM`, so a modal drawn on
/// top of it visually floats above the (now recessed) main view. Call once,
/// before drawing the overlay. (#0032, herdr `dim_background`.)
pub(super) fn dim_background(frame: &mut Frame, area: Rect) {
    let buf = frame.buffer_mut();
    for y in area.y..area.y.saturating_add(area.height) {
        for x in area.x..area.x.saturating_add(area.width) {
            let cell = &mut buf[(x, y)];
            cell.set_style(cell.style().add_modifier(Modifier::DIM));
        }
    }
}

/// Columns of padding on each side of an overlay panel, inside its fill.
pub(super) const PANEL_PAD_X: u16 = 2;

/// The box-drawing line a rule on an overlay panel is drawn with.
pub(super) const PANEL_RULE: &str = "\u{2500}";

/// Draw an overlay panel of the cards design (PERSO-429) on `area` and
/// return its content `Rect`: a square panel filled with `panel_bg`, no line
/// frame, 2 columns of padding on each side and a padding row above and
/// below the content. A margin of 2 columns and 1 row around it is cleared
/// to the canvas `bg`, so no dimmed backdrop text touches its edge. `title`,
/// when given, is a pill of the focus colour in the top padding row, where
/// the frame's title sat. Returns `None` when the area is too small to hold
/// the padding.
pub(super) fn render_panel_shell(
    frame: &mut Frame,
    area: Rect,
    title: Option<&str>,
) -> Option<Rect> {
    if area.width < 2 * PANEL_PAD_X + 1 || area.height < 3 {
        return None;
    }
    let theme = super::super::theme::active();
    let margin = Rect::new(
        area.x.saturating_sub(PANEL_PAD_X),
        area.y.saturating_sub(1),
        area.width + 2 * PANEL_PAD_X,
        area.height + 2,
    )
    .intersection(frame.area());
    frame.render_widget(Clear, margin);
    frame
        .buffer_mut()
        .set_style(margin, Style::default().bg(theme.bg));
    frame
        .buffer_mut()
        .set_style(area, Style::default().fg(theme.text).bg(theme.panel_bg));
    if theme.depth == Depth::NoColor {
        render_no_colour_edge(frame, area, theme.border);
    }
    let inner = Rect::new(
        area.x + PANEL_PAD_X,
        area.y + 1,
        area.width - 2 * PANEL_PAD_X,
        area.height - 2,
    );
    if let Some(title) = title {
        render_panel_title(frame, area, title, theme.border_focused);
    }
    Some(inner)
}

/// The title pill of the panel `panel`, `title` in `ink` on `fill`, in its
/// top padding row: the focus colour for most panels, a state colour for a
/// panel that announces one (the directory picker's green).
pub(super) fn render_panel_title(frame: &mut Frame, panel: Rect, title: &str, fill: Color) {
    let name = title.trim();
    if name.is_empty() {
        return;
    }
    let ink = super::super::theme::active().ink;
    let line = Line::from(pill(format!(" {name} "), fill, ink, true).to_vec());
    render_panel_edge(frame, panel, true, line);
}

/// With no colour the panel's fill and the canvas are both the terminal's
/// ground (PERSO-429 unit 11), so a rounded line in `border` is drawn on the
/// cleared margin right around `panel`, each side only where the frame has
/// room for it, never over the panel itself.
fn render_no_colour_edge(frame: &mut Frame, panel: Rect, border: Color) {
    let screen = frame.area();
    let style = Style::default().fg(border);
    let set = ratatui::symbols::border::ROUNDED;
    let top = (panel.y > screen.y).then(|| panel.y - 1);
    let bottom = (panel.bottom() < screen.bottom()).then_some(panel.bottom());
    let left = (panel.x > screen.x).then(|| panel.x - 1);
    let right = (panel.right() < screen.right()).then_some(panel.right());
    let buf = frame.buffer_mut();
    for x in panel.x..panel.right() {
        for y in [top, bottom].into_iter().flatten() {
            buf[(x, y)].set_symbol(set.horizontal_top).set_style(style);
        }
    }
    for y in panel.y..panel.bottom() {
        for x in [left, right].into_iter().flatten() {
            buf[(x, y)].set_symbol(set.vertical_left).set_style(style);
        }
    }
    let corners = [
        (left, top, set.top_left),
        (right, top, set.top_right),
        (left, bottom, set.bottom_left),
        (right, bottom, set.bottom_right),
    ];
    for (x, y, symbol) in corners {
        if let (Some(x), Some(y)) = (x, y) {
            buf[(x, y)].set_symbol(symbol).set_style(style);
        }
    }
}

/// Draw `line` in the top (`top`) or bottom padding row of the panel
/// `panel`, between its side paddings and with the line's own alignment:
/// the place a frame's top or bottom title had.
pub(super) fn render_panel_edge(frame: &mut Frame, panel: Rect, top: bool, line: Line<'_>) {
    if panel.width <= 2 * PANEL_PAD_X || panel.height == 0 {
        return;
    }
    let y = if top { panel.y } else { panel.bottom() - 1 };
    let row = Rect::new(panel.x + PANEL_PAD_X, y, panel.width - 2 * PANEL_PAD_X, 1);
    frame.render_widget(Paragraph::new(line), row);
}

/// A full-width rule in `overlay_rule` on `row`, the line between parts of
/// an overlay panel where a frame drew an inner border.
pub(super) fn render_panel_rule(frame: &mut Frame, row: Rect) {
    let theme = super::super::theme::active();
    let rule = PANEL_RULE.repeat(row.width as usize);
    frame
        .buffer_mut()
        .set_string(row.x, row.y, rule, Style::default().fg(theme.overlay_rule));
}

/// Centered popup rect of at most `popup_w` x `popup_h`, clamped to fit
/// `area` with a margin of 1 column and 1 row on each side. On a narrow
/// screen the panel thus keeps the content width a line frame had inside a
/// 2-column margin, its side padding taking the place of the frame's lines.
pub(super) fn centered_modal_rect(area: Rect, popup_w: u16, popup_h: u16) -> Rect {
    let popup_w = popup_w.min(area.width.saturating_sub(2));
    let popup_h = popup_h.min(area.height.saturating_sub(2));

    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(popup_w)])
        .flex(Flex::Center)
        .split(area);
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(popup_h)])
        .flex(Flex::Center)
        .split(horizontal[0]);
    vertical[0]
}

/// Compute a centered popup, then draw its panel. `popup_w` x `popup_h` is
/// the size the popup had in its line frame: the panel is two columns wider,
/// so its padding leaves the content the width the frame left it. Returns the
/// panel rect and its content rect (or `None` if it could not be drawn).
pub(super) fn render_modal_shell(
    frame: &mut Frame,
    area: Rect,
    popup_w: u16,
    popup_h: u16,
) -> Option<(Rect, Rect)> {
    let popup = centered_modal_rect(area, popup_w.saturating_add(2), popup_h);
    let inner = render_panel_shell(frame, popup, None)?;
    Some((popup, inner))
}

/// A modal's inner area split into stacked rows: a fixed-height header, a
/// flexible content region, and an optional fixed-height footer. Rows of
/// height 0 are omitted.
#[derive(Debug, Clone, Copy)]
pub(super) struct ModalStackAreas {
    pub header: Rect,
    pub content: Rect,
    pub footer: Option<Rect>,
}

/// Split `inner` vertically into header / content / footer. `footer_height`
/// of 0 yields no footer row.
pub(super) fn modal_stack_areas(
    inner: Rect,
    header_height: u16,
    footer_height: u16,
) -> ModalStackAreas {
    if footer_height == 0 {
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(header_height), Constraint::Min(0)])
            .split(inner);
        return ModalStackAreas {
            header: rows[0],
            content: rows[1],
            footer: None,
        };
    }

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height),
            Constraint::Min(0),
            Constraint::Length(footer_height),
        ])
        .split(inner);
    ModalStackAreas {
        header: rows[0],
        content: rows[1],
        footer: Some(rows[2]),
    }
}

/// Render a compact accent chip like ` esc close `, centered in `rect`.
/// `hint` is the key (e.g. `"esc"`); `label` the action word. The chip uses
/// `theme::active().panel_contrast_fg()` on an accent background so it stays
/// readable across themes (including `Color::Reset` terminals).
pub(super) fn render_action_button(
    frame: &mut Frame,
    rect: Rect,
    hint: Option<&str>,
    label: &str,
    accent: Color,
) {
    let text = match hint {
        Some(hint) => format!(" {hint} {label} "),
        None => format!(" {label} "),
    };
    let style = Style::default()
        .bg(accent)
        .fg(super::super::theme::active().panel_contrast_fg())
        .add_modifier(Modifier::BOLD);
    frame.render_widget(
        Paragraph::new(text)
            .style(style)
            .alignment(Alignment::Center),
        rect,
    );
}

/// The focused row of a form or chooser drawn on a modal's `panel_bg`
/// (the event form's field label, the RSVP choice, a scope or calendar
/// row): `heading`, bold. Not `selection`, the cursor row's foreground over
/// `surface`: the terminal theme makes it White for its DarkGray cursor
/// row, and on a modal's Reset ground it vanishes on a light terminal.
/// `heading` is Magenta there, which reads on light and dark terminals
/// alike, holds 4.5:1 on `panel_bg` in the light themes, and is the
/// pickers' cursor colour already.
pub(super) fn focus_style(theme: &Theme) -> Style {
    Style::default()
        .fg(theme.heading)
        .add_modifier(Modifier::BOLD)
}

/// A pill of the cards design (PERSO-429): `text` in `fg` on `fill`, bold
/// or not, between the caps of [`glyphs::PILL_LEFT`] and
/// [`glyphs::PILL_RIGHT`] drawn in `fill` on the ground beneath. It takes
/// two cells more than `text`; `text` carries its own inner spaces.
pub(super) fn pill(text: String, fill: Color, fg: Color, bold: bool) -> [Span<'static>; 3] {
    let mut body = Style::default().fg(fg).bg(fill);
    if bold {
        body = body.add_modifier(Modifier::BOLD);
    }
    [
        pill_cap(glyphs::PILL_LEFT, fill),
        Span::styled(text, body),
        pill_cap(glyphs::PILL_RIGHT, fill),
    ]
}

/// One cap of a pill filled with `fill`: the rounded Nerd Font cap drawn in
/// `fill` on the ground beneath, or, with `glyphs = "plain"`, a space on
/// `fill`, so the plain pill is its text padded by one filled cell a side.
pub(super) fn pill_cap(cap: glyphs::Glyph, fill: Color) -> Span<'static> {
    match glyphs::active() {
        glyphs::GlyphSet::Nerd => Span::styled(cap.rich, Style::default().fg(fill)),
        glyphs::GlyphSet::Plain => Span::styled(cap.get(), Style::default().bg(fill)),
    }
}

/// The block every pane is drawn in: a card of the cards design (PERSO-429).
///
/// A rounded frame in `border`, or `border_focused` when the pane has the
/// focus, with one cell of padding inside it. The focused card's title sits
/// in a pill of the focus colour (`ink` text between the two caps of
/// [`glyphs::PILL_LEFT`] and [`glyphs::PILL_RIGHT`]); an unfocused card's
/// title is plain `text_muted` text. The card sets no background: it is
/// drawn on the canvas `view` paints, so card and gaps share one ground.
/// `bottom_title`, when given, goes into the bottom border with the
/// alignment the caller gave it.
pub(super) fn card(
    title: &str,
    focused: bool,
    bottom_title: Option<Line<'static>>,
) -> Block<'static> {
    card_titled(title, Vec::new(), focused, bottom_title)
}

/// A [`card`] whose title goes on after its name with `after`, as the list
/// card names its unread count (PERSO-429): one space after the focused
/// card's pill, a [`glyphs::SEPARATOR`] after the unfocused card's plain
/// name. An empty `after` draws the title [`card`] draws.
pub(super) fn card_titled(
    title: &str,
    after: Vec<Span<'static>>,
    focused: bool,
    bottom_title: Option<Line<'static>>,
) -> Block<'static> {
    let theme = super::super::theme::active();
    let frame_colour = if focused {
        theme.border_focused
    } else {
        theme.border
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(frame_colour))
        .padding(Padding::uniform(1))
        .title(card_title(title, after, focused));
    match bottom_title {
        Some(line) => block.title_bottom(line),
        None => block,
    }
}

/// The top-border title [`card_titled`] draws, which a caller measures to
/// fit its title to the card's width: the name in a pill or in muted text,
/// then `after`, padded by a space on each side.
pub(super) fn card_title(title: &str, after: Vec<Span<'static>>, focused: bool) -> Line<'static> {
    let theme = super::super::theme::active();
    let name = title.trim();
    let mut spans = vec![Span::raw(" ")];
    if focused {
        spans.extend(pill(
            format!(" {name} "),
            theme.border_focused,
            theme.ink,
            true,
        ));
        if !after.is_empty() {
            spans.push(Span::raw(" "));
        }
    } else {
        spans.push(Span::styled(
            name.to_string(),
            Style::default().fg(theme.text_muted),
        ));
        if !after.is_empty() {
            spans.push(Span::styled(
                format!(" {} ", glyphs::SEPARATOR.get()),
                Style::default().fg(theme.text_faint),
            ));
        }
    }
    spans.extend(after);
    spans.push(Span::raw(" "));
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A focused row stays legible on a light terminal: its colour is not
    /// the terminal theme's White `selection`, which the Reset ground of a
    /// modal would swallow.
    #[test]
    fn the_focused_row_reads_on_any_terminal_ground() {
        let terminal = Theme::terminal();
        assert_eq!(focus_style(&terminal).fg, Some(Color::Magenta));
        assert_ne!(focus_style(&terminal).fg, Some(terminal.selection));
        assert!(focus_style(&terminal).add_modifier.contains(Modifier::BOLD));
    }

    /// `card` drawn alone on a fresh 20x5 buffer.
    fn draw_card(focused: bool) -> (ratatui::buffer::Buffer, Rect) {
        use ratatui::widgets::Widget;
        let area = Rect::new(0, 0, 20, 5);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        let block = card("Inbox", focused, None);
        let inner = block.inner(area);
        block.render(area, &mut buffer);
        (buffer, inner)
    }

    const CORNERS: [((u16, u16), &str); 4] = [
        ((0, 0), "\u{256D}"),
        ((19, 0), "\u{256E}"),
        ((0, 4), "\u{2570}"),
        ((19, 4), "\u{256F}"),
    ];

    /// The focused card: a rounded frame in `border_focused`, its title in
    /// a pill of that colour with `ink` text between the two caps, one cell
    /// of padding inside the frame, and no fill of its own anywhere.
    #[test]
    fn a_focused_card_has_the_focus_frame_and_its_title_in_a_pill() {
        let t = super::super::super::theme::active();
        let (buffer, inner) = draw_card(true);
        for ((x, y), glyph) in CORNERS {
            let cell = &buffer[(x, y)];
            assert_eq!(cell.symbol(), glyph, "corner at ({x},{y})");
            assert_eq!(cell.fg, t.border_focused, "corner colour at ({x},{y})");
            assert_eq!(cell.bg, Color::Reset, "a frame cell carries no fill");
        }
        assert_eq!(buffer[(2, 0)].symbol(), glyphs::PILL_LEFT.rich);
        assert_eq!(buffer[(2, 0)].fg, t.border_focused);
        assert_eq!(buffer[(2, 0)].bg, Color::Reset, "the cap's outside");
        for (i, ch) in " Inbox ".chars().enumerate() {
            let cell = &buffer[(3 + i as u16, 0)];
            assert_eq!(cell.symbol(), ch.to_string(), "pill text at {}", 3 + i);
            assert_eq!(cell.fg, t.ink, "pill text colour at {}", 3 + i);
            assert_eq!(cell.bg, t.border_focused, "pill fill at {}", 3 + i);
            assert!(cell.modifier.contains(Modifier::BOLD));
        }
        assert_eq!(buffer[(10, 0)].symbol(), glyphs::PILL_RIGHT.rich);
        assert_eq!(buffer[(10, 0)].fg, t.border_focused);
        assert_eq!(buffer[(10, 0)].bg, Color::Reset);
        assert_eq!(inner, Rect::new(2, 2, 16, 1), "padding of one cell");
        assert_eq!(buffer[(5, 2)].bg, Color::Reset, "no card fill");
    }

    /// An unfocused card: the frame in `border` and its title as plain
    /// muted text, no pill.
    #[test]
    fn an_unfocused_card_has_the_plain_frame_and_a_muted_title() {
        let t = super::super::super::theme::active();
        let (buffer, inner) = draw_card(false);
        for ((x, y), glyph) in CORNERS {
            let cell = &buffer[(x, y)];
            assert_eq!(cell.symbol(), glyph, "corner at ({x},{y})");
            assert_eq!(cell.fg, t.border, "corner colour at ({x},{y})");
        }
        assert_eq!(buffer[(1, 0)].symbol(), " ");
        for (i, ch) in "Inbox".chars().enumerate() {
            let cell = &buffer[(2 + i as u16, 0)];
            assert_eq!(cell.symbol(), ch.to_string(), "title at {}", 2 + i);
            assert_eq!(cell.fg, t.text_muted, "title colour at {}", 2 + i);
            assert_eq!(cell.bg, Color::Reset, "no pill fill at {}", 2 + i);
        }
        let top: String = (0..20)
            .map(|x| buffer[(x, 0)].symbol().to_string())
            .collect();
        assert!(!top.contains(glyphs::PILL_LEFT.rich), "no pill: {top}");
        assert_eq!(inner, Rect::new(2, 2, 16, 1), "padding of one cell");
    }

    /// The bottom title the caller passes sits in the bottom border.
    #[test]
    fn a_card_keeps_its_bottom_title() {
        use ratatui::text::Line;
        use ratatui::widgets::Widget;
        let area = Rect::new(0, 0, 20, 5);
        let mut buffer = ratatui::buffer::Buffer::empty(area);
        card("Inbox", false, Some(Line::from(" 1/28 ").right_aligned())).render(area, &mut buffer);
        let bottom: String = (0..20)
            .map(|x| buffer[(x, 4)].symbol().to_string())
            .collect();
        assert!(bottom.ends_with(" 1/28 \u{256F}"), "{bottom}");
    }
}
