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
/// outside it, but on the status line the palette and help keep live for
/// their own keys. Returns the buffer and the panel.
fn assert_overlay_in_its_panel(app: &mut App, width: u16, height: u16) -> (Buffer, Rect) {
    let live_status = matches!(app.overlay, Overlay::Palette(_) | Overlay::Help);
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
    let backdrop = if live_status { height - 1 } else { height };
    for y in 0..backdrop {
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
        let status = row_text(&buffer, h - 1);
        assert!(status.contains("Esc Close"), "the key hints stay: {status}");
    }
}

/// While the palette is open the status line is its own (figure cards-04):
/// the `PALETTE` badge and the palette's keys, undimmed, where an overlay
/// with no key context left the row blank. Space types into the query, so
/// the view keys are not offered. The row inside the panel that held the
/// hints is the panel's closing padding row.
#[test]
fn the_palette_status_line_names_the_palette_and_its_keys() {
    for (w, h) in [(80, 24), (160, 44)] {
        let (buffer, panel) = assert_overlay_in_its_panel(&mut command_palette_app(), w, h);
        let status = row_text(&buffer, h - 1);
        assert!(status.trim_start().starts_with("[ PALETTE ]"), "{status}");
        for hint in ["\u{2191}/\u{2193} Move", "Enter Run", "Esc Close"] {
            assert!(status.contains(hint), "{hint:?} in {status}");
        }
        assert!(!status.contains("Views"), "Space types a space: {status}");
        let badge_x = (0..w)
            .find(|&x| buffer[(x, h - 1)].symbol() == "P")
            .expect("the badge");
        assert!(!buffer[(badge_x, h - 1)].modifier.contains(Modifier::DIM));
        let rows = panel_rows(&buffer, panel);
        assert_eq!(
            rows.last().map(|row| row.trim()),
            Some(""),
            "the closing padding row: {rows:#?}"
        );
        assert!(!rows.join("\n").contains("type filter"), "{rows:#?}");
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
    // The heading starts at the padding, its results 2 cells further in.
    assert_ne!(buffer[(panel.x + 2, heading_y)].symbol(), " ");
    for x in [panel.x + 2, panel.x + 3] {
        assert_eq!(buffer[(x, cursor_y)].symbol(), " ", "indent at {x}");
    }
    let label_x = panel.x + 4;
    assert_ne!(buffer[(label_x, cursor_y)].symbol(), " ");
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

/// The cells `x0..x1` of row `y` as text.
fn cells(buffer: &Buffer, y: u16, x0: u16, x1: u16) -> String {
    (x0..x1).map(|x| buffer[(x, y)].symbol()).collect()
}

/// The help overlay in the palette's grammar (PERSO-429 unit 9b), at 80x24
/// and 160x44: the panel and its cleared margin stay between the top line
/// and the status line; a padding row under the `Help` pill; the sections
/// as muted headings with a rule to the padding; each binding with its
/// description at the padding and its keys bold, ending at the other
/// padding; and the position counter right-aligned in muted text. At 160
/// columns no description is cut.
#[test]
fn the_help_overlay_draws_the_palette_grammar_between_the_top_and_status_lines() {
    let t = theme::active();
    let sections = crate::app::help_sections();
    let (_, first_entries) = &sections[0];
    let (keys, desc) = first_entries[0];
    for (w, h) in [(160u16, 44u16), (80, 24)] {
        let (buffer, panel) = assert_overlay_in_its_panel(&mut help_overlay_app(), w, h);
        assert!(
            panel.y >= 2 && panel.bottom() <= h - 2,
            "{panel:?} and its margin cover the top line or the status line at {w}x{h}"
        );
        assert!(row_text(&buffer, panel.y).contains("[ Help ]"));
        let (x0, x1) = (panel.x + 2, panel.right() - 2);
        assert_eq!(
            cells(&buffer, panel.y + 1, panel.x, panel.right()).trim(),
            "",
            "a padding row under the pill at {w}x{h}"
        );

        let heading_y = panel.y + 2;
        let heading = cells(&buffer, heading_y, x0, x1);
        assert!(heading.starts_with("global \u{2500}"), "{heading:?}");
        assert_eq!(buffer[(x0, heading_y)].fg, t.text_muted);
        assert_eq!(buffer[(x1 - 1, heading_y)].symbol(), "\u{2500}");
        assert_eq!(buffer[(x1 - 1, heading_y)].fg, t.overlay_rule);

        let entry_y = heading_y + 1;
        let entry = cells(&buffer, entry_y, x0, x1);
        assert!(entry.starts_with(desc), "the description first: {entry:?}");
        assert!(entry.ends_with(keys), "the keys at the padding: {entry:?}");
        let key_cell = &buffer[(x1 - 1, entry_y)];
        assert_eq!(key_cell.fg, t.text);
        assert!(key_cell.modifier.contains(Modifier::BOLD));
        assert!(!buffer[(x0, entry_y)].modifier.contains(Modifier::BOLD));

        let counter_y = panel.bottom() - 1;
        let counter = cells(&buffer, counter_y, x0, x1);
        assert!(
            counter.trim_start().starts_with("1-") && counter.contains('/'),
            "{counter:?}"
        );
        assert_ne!(buffer[(x1 - 1, counter_y)].symbol(), " ", "{counter:?}");
        assert_eq!(buffer[(x1 - 1, counter_y)].fg, t.text_muted);

        if w == 160 {
            let rows = panel_rows(&buffer, panel).join("\n");
            assert!(!rows.contains('\u{2026}'), "a cut description: {rows}");
        }
    }
}

/// A row of the help overlay too narrow for its description cuts it with
/// an ellipsis and keeps the keys whole at the right edge.
#[test]
fn a_narrow_help_row_cuts_the_description_with_an_ellipsis() {
    let line = super::overlays::help_entry_line("Command palette (run an action)", "Ctrl+p", 24);
    let text: String = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    assert_eq!(text.chars().count(), 24, "{text:?}");
    assert!(text.ends_with("Ctrl+p"), "{text:?}");
    assert!(text.contains('\u{2026}'), "{text:?}");
}

/// The help panel keeps the width it had before the note prompt's long
/// binding (PERSO-429): 65 cells between its paddings at 130 and 160
/// columns. A description wider than its column wraps onto the next row,
/// whole, with its keys on the first row at the right edge.
#[test]
fn the_help_panel_keeps_its_width_and_wraps_a_long_description() {
    let desc = "In the note prompt: save, then send the open notes to the agent \
                (a preset: its capital letter)";
    for (w, h) in [(130u16, 44u16), (160, 44)] {
        let mut app = help_overlay_app();
        app.help_filter = "note prompt: save".to_string();
        let (buffer, panel) = assert_overlay_in_its_panel(&mut app, w, h);
        let (x0, x1) = (panel.x + 2, panel.right() - 2);
        let rows = panel_rows(&buffer, panel).join("\n");
        assert_eq!(x1 - x0, 65, "the panel's text width at {w}x{h}:\n{rows}");
        let y = (panel.y..panel.bottom())
            .find(|&y| cells(&buffer, y, x0, x1).starts_with("In the note prompt:"))
            .unwrap_or_else(|| panic!("no note prompt row at {w}x{h}:\n{rows}"));
        let first = cells(&buffer, y, x0, x1);
        assert!(first.ends_with("  Ctrl+S"), "keys at the edge: {first:?}");
        let second = cells(&buffer, y + 1, x0, x1);
        assert!(!second.contains("Ctrl+S"), "keys once: {second:?}");
        let shown = format!(
            "{} {}",
            first.trim_end_matches("Ctrl+S").trim_end(),
            second.trim()
        );
        assert_eq!(shown, desc, "the whole description at {w}x{h}");
    }
}

/// Two keys of one binding share its help row, as `Enter / n` does: the
/// command palette is listed once, on `:` and `Ctrl+p`.
#[test]
fn the_help_lists_the_palette_once_with_both_keys() {
    let buffer = render_buffer(&mut help_overlay_app(), 160, 44);
    let rows: Vec<String> = (0..44)
        .map(|y| row_text(&buffer, y))
        .filter(|row| row.contains("Command palette"))
        .collect();
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert!(rows[0].contains(": / Ctrl+p"), "{rows:#?}");
}

/// The cell holding the first character of `needle` on the screen.
fn find_text(buffer: &Buffer, needle: &str) -> (u16, u16) {
    let area = *buffer.area();
    for y in 0..area.height {
        let row = row_text(buffer, y);
        if let Some(i) = row.find(needle) {
            return (row[..i].chars().count() as u16, y);
        }
    }
    panic!(
        "{needle:?} not on screen:\n{}",
        super::golden_frames::text_rows(buffer)
    );
}

/// The confirm panel (PERSO-429 unit 9b): the verb of a destructive action
/// in red, any other in orange, the rest of the title plain; the keys as
/// pills in the soft tone. The panel lost its coloured frame in unit 9, so
/// the title word now carries the state.
#[test]
fn the_confirm_panel_names_its_verb_in_the_state_colour_and_its_keys_as_pills() {
    let t = theme::active();
    for (title, action, colour) in [
        (
            "Delete this email?",
            crate::app::ConfirmAction::Delete,
            t.error,
        ),
        (
            "Archive 3 emails?",
            crate::app::ConfirmAction::Archive,
            t.warning,
        ),
    ] {
        let mut app = command_palette_app();
        app.overlay = Overlay::Confirm(crate::app::ConfirmDialog {
            title: title.to_string(),
            detail: "From Bert".to_string(),
            action,
        });
        let (buffer, _) = assert_overlay_in_its_panel(&mut app, 120, 40);
        let (x, y) = find_text(&buffer, title);
        assert_eq!(buffer[(x, y)].fg, colour, "{title}");
        assert!(buffer[(x, y)].modifier.contains(Modifier::BOLD));
        let rest = x + title.find(' ').unwrap() as u16 + 1;
        assert_eq!(buffer[(rest, y)].fg, t.text, "{title}: the rest is plain");
        for key in ["[ y ]", "[ n ]"] {
            let (kx, ky) = find_text(&buffer, key);
            assert_eq!(buffer[(kx + 2, ky)].bg, t.soft, "{key} is a soft pill");
        }
    }
}

/// The persistent error panel: `Error` in red and bold, its keys as pills
/// in the soft tone.
#[test]
fn the_error_panel_names_the_error_in_red_and_its_keys_as_pills() {
    let t = theme::active();
    let mut app = command_palette_app();
    app.overlay = Overlay::Error(crate::app::PersistentError {
        message: "Sync failed: the server refused the login".to_string(),
    });
    let (buffer, _) = assert_overlay_in_its_panel(&mut app, 120, 40);
    let (x, y) = find_text(&buffer, "Error");
    assert_eq!(buffer[(x, y)].fg, t.error);
    assert!(buffer[(x, y)].modifier.contains(Modifier::BOLD));
    for key in ["[ s ]", "[ d ]"] {
        let (kx, ky) = find_text(&buffer, key);
        assert_eq!(buffer[(kx + 2, ky)].bg, t.soft, "{key} is a soft pill");
    }
}

/// The success panel, the directory picker, shows its state on its title
/// pill, green where the other panels' pill is the focus colour; the event
/// removal names its verb in red like the confirm panel.
#[test]
fn the_success_and_removal_panels_show_their_state_on_the_title() {
    let t = theme::active();
    let mut app = command_palette_app();
    app.overlay = Overlay::Dir(crate::app::DirPicker {
        mode: crate::app::DirPickerMode::Zoxide,
        query: String::new(),
        zoxide_results: Vec::new(),
        zoxide_available: true,
        current_dir: std::path::PathBuf::from("/tmp"),
        dir_entries: Vec::new(),
        selected: 0,
        sources: Vec::new(),
    });
    let (buffer, _) = assert_overlay_in_its_panel(&mut app, 120, 40);
    let (x, y) = find_text(&buffer, "Save to");
    assert_eq!(buffer[(x, y)].bg, t.success, "a green title pill");

    let mut app = command_palette_app();
    app.overlay = Overlay::EventRemove(Box::new(crate::app::EventRemoveOverlay {
        account: "work".to_string(),
        event: "e1".to_string(),
        summary: "Q3 ledger".to_string(),
        cancel: false,
        attendees: 0,
        comment: String::new(),
        error: None,
        scope: None,
    }));
    let (buffer, _) = assert_overlay_in_its_panel(&mut app, 120, 40);
    let (x, y) = find_text(&buffer, "Delete the event?");
    assert_eq!(buffer[(x, y)].fg, t.error);
    assert_eq!(buffer[(x + 7, y)].fg, t.text);
}

/// With no colour the state word of a confirm panel is bold and the rest of
/// its title is not, so the word still stands out.
#[test]
fn with_no_colour_the_confirm_verb_is_bold() {
    let _pin = theme::test_theme::PinnedTheme::set(
        theme::Theme::mailypoppins().at_depth(theme::Depth::NoColor),
    );
    let mut app = command_palette_app();
    app.overlay = Overlay::Confirm(crate::app::ConfirmDialog {
        title: "Delete this email?".to_string(),
        detail: "From Bert".to_string(),
        action: crate::app::ConfirmAction::Delete,
    });
    let buffer = render_buffer(&mut app, 120, 40);
    let (x, y) = find_text(&buffer, "Delete this email?");
    assert!(buffer[(x, y)].modifier.contains(Modifier::BOLD));
    assert!(!buffer[(x + 7, y)].modifier.contains(Modifier::BOLD));
}
