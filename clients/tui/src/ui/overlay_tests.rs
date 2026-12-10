//! The overlays as cards panels (PERSO-429, unit 9): a square panel in
//! `panel_bg` over the dimmed screen, a cleared margin of 2 columns and 1 row
//! around it, and the command palette of figure cards-04.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;

use super::golden_frames::{command_palette_app, help_overlay_app, render_buffer, row_text};
use crate::app::{App, Overlay, PaletteRow};
use crate::glyphs;
use crate::theme;

/// The panel: the bounding box of the undimmed `panel_bg` cells, the
/// backdrop behind an overlay being dimmed.
fn panel_rect(buffer: &Buffer) -> Option<Rect> {
    let panel_bg = theme::active().panel_bg;
    let area = *buffer.area();
    let mut found: Option<(u16, u16, u16, u16)> = None;
    for y in 0..area.height {
        for x in 0..area.width {
            let cell = &buffer[(x, y)];
            if cell.bg != panel_bg || cell.modifier.contains(Modifier::DIM) {
                continue;
            }
            found = Some(match found {
                None => (x, y, x, y),
                Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
            });
        }
    }
    found.map(|(x0, y0, x1, y1)| Rect::new(x0, y0, x1 - x0 + 1, y1 - y0 + 1))
}

fn contains(rect: Rect, x: u16, y: u16) -> bool {
    x >= rect.x && x < rect.right() && y >= rect.y && y < rect.bottom()
}

/// `app`'s overlay drawn at `width` x `height` sits in a panel that fits
/// the frame: every cell of the panel is filled, the margin around it is
/// blank canvas, and nothing of the overlay (no undimmed glyph) is drawn
/// outside it. Returns the buffer and the panel.
fn assert_overlay_in_its_panel(app: &mut App, width: u16, height: u16) -> (Buffer, Rect) {
    let buffer = render_buffer(app, width, height);
    let t = theme::active();
    let panel = panel_rect(&buffer).unwrap_or_else(|| {
        panic!(
            "no panel at {width}x{height}:\n{}",
            super::golden_frames::text_rows(&buffer)
        )
    });
    assert!(
        panel.width <= width - 4 && panel.height <= height - 2,
        "{panel:?} leaves no margin at {width}x{height}"
    );
    for y in panel.y..panel.bottom() {
        for x in panel.x..panel.right() {
            let bg = buffer[(x, y)].bg;
            assert!(
                bg != t.bg && bg != ratatui::style::Color::Reset,
                "a hole in the panel at ({x},{y})"
            );
        }
    }
    let margin = Rect::new(
        panel.x.saturating_sub(2),
        panel.y.saturating_sub(1),
        panel.width + 4,
        panel.height + 2,
    )
    .intersection(*buffer.area());
    for y in margin.y..margin.bottom() {
        for x in margin.x..margin.right() {
            if contains(panel, x, y) {
                continue;
            }
            let cell = &buffer[(x, y)];
            assert_eq!(cell.symbol(), " ", "margin cell ({x},{y}) is not blank");
            assert_eq!(cell.bg, t.bg, "margin cell ({x},{y}) is not canvas");
        }
    }
    for y in 0..height {
        for x in 0..width {
            let cell = &buffer[(x, y)];
            if contains(panel, x, y) || cell.symbol() == " " {
                continue;
            }
            assert!(
                cell.modifier.contains(Modifier::DIM),
                "{:?} at ({x},{y}) is drawn outside the panel {panel:?} at {width}x{height}: {}",
                cell.symbol(),
                row_text(&buffer, y)
            );
        }
    }
    (buffer, panel)
}

/// The panel's rows as text, cut to its columns.
fn panel_rows(buffer: &Buffer, panel: Rect) -> Vec<String> {
    (panel.y..panel.bottom())
        .map(|y| {
            (panel.x..panel.right())
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect()
}

#[test]
fn the_palette_stays_in_its_panel_at_80x24_and_160x44() {
    for (w, h) in [(80, 24), (160, 44)] {
        let (buffer, panel) = assert_overlay_in_its_panel(&mut command_palette_app(), w, h);
        let rows = panel_rows(&buffer, panel).join("\n");
        assert!(rows.contains(": commands"), "{rows}");
        assert!(rows.contains("Esc"), "the key hints stay: {rows}");
    }
}

#[test]
fn the_help_overlay_stays_in_its_panel_at_80x24_and_160x44() {
    for (w, h) in [(80, 24), (160, 44)] {
        let (buffer, panel) = assert_overlay_in_its_panel(&mut help_overlay_app(), w, h);
        let rows = panel_rows(&buffer, panel).join("\n");
        assert!(rows.contains("Help"), "{rows}");
    }
}

/// The palette of figure cards-04 at 160x44 with the query `s`: a 72-wide
/// panel, the `: commands` pill and the orange `›` before the query, the
/// match count on the right, a rule under the query row, the headings, and
/// the cursor on the first result: the `surface` fill across the panel and
/// the orange bar at its left edge. The first matched character of a result
/// is orange, bold and underlined, and its keys end at the panel's padding.
#[test]
fn the_palette_draws_figure_cards_04() {
    let mut app = command_palette_app();
    app.handle_key(KeyEvent::from(KeyCode::Char('s')));
    let (buffer, panel) = assert_overlay_in_its_panel(&mut app, 160, 44);
    let t = theme::active();
    assert_eq!(panel.width, 72);

    let query_y = panel.y + 1;
    let query = row_text(&buffer, query_y);
    assert!(query.contains("[ : commands ]"), "{query}");
    let chevron = (panel.x..panel.right())
        .find(|&x| buffer[(x, query_y)].symbol() == "\u{203A}")
        .expect("the orange chevron");
    assert_eq!(buffer[(chevron, query_y)].fg, t.signal);
    let Overlay::Palette(palette) = &app.overlay else {
        unreachable!()
    };
    let count = format!("{} of {}", palette.filtered.len(), palette.entries.len());
    let query_in_panel = &panel_rows(&buffer, panel)[1];
    assert!(
        query_in_panel.trim_end().ends_with(&count)
            && query_in_panel.trim_end().chars().count() == (panel.width - 2) as usize,
        "the count ends at the padding: {query_in_panel:?}"
    );
    let rule_y = query_y + 2;
    for x in panel.x + 2..panel.right() - 2 {
        assert_eq!(
            buffer[(x, rule_y)].symbol(),
            "\u{2500}",
            "rule at ({x},{rule_y})"
        );
        assert_eq!(buffer[(x, rule_y)].fg, t.overlay_rule);
    }

    // The list: a heading first, then the cursor on the best match.
    let first = &palette.entries[palette.filtered[0]];
    let heading_y = rule_y + 2;
    let heading = row_text(&buffer, heading_y);
    assert!(
        heading.contains(&first.group.palette_heading()),
        "the first group's heading: {heading:?}"
    );
    let cursor_y = heading_y + 1;
    assert_eq!(
        buffer[(panel.x, cursor_y)].symbol(),
        glyphs::CURSOR_BAR.rich
    );
    assert_eq!(buffer[(panel.x, cursor_y)].fg, t.signal);
    for x in panel.x..panel.right() {
        assert_eq!(buffer[(x, cursor_y)].bg, t.surface, "cursor fill at {x}");
    }
    let cursor = row_text(&buffer, cursor_y);
    assert!(cursor.contains(first.label), "{cursor:?}");
    let cursor_in_panel = &panel_rows(&buffer, panel)[(cursor_y - panel.y) as usize];
    assert!(
        cursor_in_panel.trim_end().ends_with(first.keys)
            && cursor_in_panel.trim_end().chars().count() == (panel.width - 2) as usize,
        "the keys end at the padding: {cursor_in_panel:?}"
    );
    let label_x = panel.x + 2;
    let hit = first
        .label
        .char_indices()
        .find(|(_, c)| c.eq_ignore_ascii_case(&'s'))
        .map(|(i, _)| first.label[..i].chars().count() as u16)
        .expect("the label holds the query");
    let cell = &buffer[(label_x + hit, cursor_y)];
    assert_eq!(cell.fg, t.signal, "the matched character is orange");
    assert!(cell
        .modifier
        .contains(Modifier::BOLD | Modifier::UNDERLINED));
    let before = &buffer[(label_x, cursor_y)];
    if hit > 0 {
        assert!(!before.modifier.contains(Modifier::UNDERLINED));
    }
}

/// Down from the last entry of a group moves the cursor over the next
/// group's heading onto its first entry: the cursor row is the entry, the
/// heading stays above it and never takes the cursor.
#[test]
fn the_palette_cursor_steps_over_a_heading() {
    let mut app = command_palette_app();
    let Overlay::Palette(palette) = &mut app.overlay else {
        unreachable!()
    };
    let rows = palette.rows();
    let (last, next) = rows
        .windows(3)
        .find_map(|w| match w {
            [PaletteRow::Entry(a), PaletteRow::Heading(_), PaletteRow::Entry(b)] => Some((*a, *b)),
            _ => None,
        })
        .expect("two groups");
    palette.selected = last;
    app.handle_key(KeyEvent::from(KeyCode::Down));
    let Overlay::Palette(palette) = &app.overlay else {
        unreachable!()
    };
    assert_eq!(palette.selected, next, "Down lands on the next entry");
    let entry = &palette.entries[palette.filtered[next]];
    let label = entry.label;
    let heading = entry.group.palette_heading();

    let (buffer, panel) = assert_overlay_in_its_panel(&mut app, 160, 44);
    let cursor_y = (panel.y..panel.bottom())
        .find(|&y| buffer[(panel.x, y)].symbol() == glyphs::CURSOR_BAR.rich)
        .expect("a cursor row");
    assert!(row_text(&buffer, cursor_y).contains(label));
    let above = row_text(&buffer, cursor_y - 1);
    assert!(above.contains(&heading), "the heading above: {above:?}");
    assert_ne!(buffer[(panel.x + 2, cursor_y - 1)].bg, t_surface());
}

/// At a reduced depth the open palette still reads as a panel (PERSO-429
/// unit 11): at 256 colours its fill stays off the canvas; with no colour,
/// where the fill and the canvas are both the terminal's ground, each side
/// of the panel shows something (a glyph or a reversed cell) on its outer
/// row or column or on the margin next to it, all along that side.
#[test]
fn the_palette_reads_as_a_panel_at_256_colours_and_with_no_colour() {
    let (w, h) = (160, 44);
    let panel = panel_rect(&render_buffer(&mut command_palette_app(), w, h)).expect("a panel");

    let _pin = theme::test_theme::PinnedTheme::set(
        theme::Theme::mailypoppins().at_depth(theme::Depth::Ansi256),
    );
    let (_, at_256) = assert_overlay_in_its_panel(&mut command_palette_app(), w, h);
    assert_eq!(at_256, panel, "the panel at 256 colours");
    drop(_pin);

    let _pin = theme::test_theme::PinnedTheme::set(
        theme::Theme::mailypoppins().at_depth(theme::Depth::NoColor),
    );
    let buffer = render_buffer(&mut command_palette_app(), w, h);
    let shows = |x: u16, y: u16| {
        let cell = &buffer[(x, y)];
        cell.symbol() != " " || cell.modifier.contains(Modifier::REVERSED)
    };
    let mut gaps = Vec::new();
    for x in panel.x..panel.right() {
        if !shows(x, panel.y) && !shows(x, panel.y - 1) {
            gaps.push(("top", x, panel.y));
        }
        if !shows(x, panel.bottom() - 1) && !shows(x, panel.bottom()) {
            gaps.push(("bottom", x, panel.bottom() - 1));
        }
    }
    for y in panel.y..panel.bottom() {
        if !shows(panel.x, y) && !shows(panel.x - 1, y) {
            gaps.push(("left", panel.x, y));
        }
        if !shows(panel.right() - 1, y) && !shows(panel.right(), y) {
            gaps.push(("right", panel.right() - 1, y));
        }
    }
    assert!(
        gaps.is_empty(),
        "with no colour the palette {panel:?} has no edge at {} cells, first {:?}:\n{}",
        gaps.len(),
        gaps.first(),
        super::golden_frames::text_rows(&buffer)
    );
}

fn t_surface() -> ratatui::style::Color {
    theme::active().surface
}
