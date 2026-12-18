//! Named TUI color themes (helix-style): built-in themes are compiled in and
//! selected by name via the top-level `theme = "..."` key in config.toml, read
//! at startup, or switched in session from the command palette, which saves
//! the choice to that key (PERSO-440).
//!
//! Colors are grouped into semantic slots (`Theme` fields) rather than raw
//! palette names, so a theme only has to answer "what color is an unread
//! marker / a focused border / an error" and the UI code never hardcodes a
//! palette. The default theme (`mailypoppins`) carries the Mac app's dark
//! palette, so the TUI and the app look like one product; `catppuccin-mocha`
//! keeps the TUI's original hardcoded appearance.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

/// Name of the theme used when none is configured (or the configured name is
/// unknown): the Mac app's dark palette.
pub const DEFAULT_THEME_NAME: &str = "mailypoppins";

/// Canonical names of all built-in themes, for error messages and docs.
pub const THEME_NAMES: &[&str] = &[
    "mailypoppins",
    "mailypoppins-light",
    "catppuccin-mocha",
    "catppuccin-latte",
    "tokyo-night",
    "abyssal-trench",
    "terminal",
];

/// Semantic color slots used by the TUI renderers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    // Surfaces
    /// Pane / overlay background.
    pub bg: Color,
    /// Raised surface: cursor-row background, status-bar background,
    /// code-block background.
    pub surface: Color,

    // Text
    /// Primary text.
    pub text: Color,
    /// Secondary text: table headers, key-hint descriptions, empty-state
    /// messages, read emails.
    pub text_muted: Color,
    /// Faint text: timestamps, separators, disabled items, placeholders.
    pub text_faint: Color,

    // Chrome
    /// Unfocused pane borders.
    pub border: Color,
    /// Focused pane border (and the attachment-picker accent).
    pub border_focused: Color,
    /// Background of modal/overlay panels, distinct from `bg` so a modal
    /// reads as raised above the dimmed main view (#0032); `Reset` for the
    /// terminal-adaptive theme, which has no tone of its own to spare.
    /// Also the tint of an expanded conversation's rows in the mail list
    /// (PERSO-179), the quieter of the two fills a list row can take.
    pub panel_bg: Color,
    /// Rules on an overlay panel, as far from `panel_bg` as `border` is from
    /// `bg` (the cards design's `OVERLAY_RULE`).
    pub overlay_rule: Color,
    /// The quieter fill: the cursor row of an unfocused pane, chips, neutral
    /// and inactive pills, a step below the `surface` of the focused cursor
    /// row (the cards design's `SOFT`).
    pub soft: Color,
    /// How panes and focus are drawn.
    pub chrome: Chrome,
    /// The colour depth the slots were reduced to ([`Theme::at_depth`]),
    /// which also names the pass [`Depth::finish`] runs over each frame.
    pub depth: Depth,

    // Selection / activity states
    /// Cursor row foreground, highlighted sidebar item, checked checkboxes.
    pub selection: Color,
    /// Unread marker dot in the email list.
    pub unread: Color,
    /// Unread count in the status bar.
    pub unread_count: Color,

    // Accents
    /// Primary accent: key hints, links, search prefixes, active
    /// mailbox/account, quote bars, list bullets, H2 headings.
    pub accent: Color,
    /// Secondary accent: overlay borders and input cursors (compose, server
    /// search, activity log), WATCHING indicator, progress status, H3+
    /// headings.
    pub accent_alt: Color,

    // Content
    /// Header field labels, H1 headings, help section titles, picker cursor,
    /// the focused row of a form or chooser in a modal.
    pub heading: Color,
    /// Attention highlight that is not a warning: focused compose field
    /// label, selection count in the status bar, emphasized command names.
    pub emphasis: Color,
    /// Inline code and code blocks in the body preview.
    pub code: Color,

    // Signals
    /// The one loud colour: unread dot and count pill, the cursor bar, today
    /// and the now line (the cards design's `ORANGE`).
    pub signal: Color,
    /// A flagged message (the cards design's `YELLOW`).
    pub flag: Color,
    /// Dark text on a filled pill (the cards design's `INK`).
    pub ink: Color,

    // Status levels
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub info: Color,
}

/// How a theme draws its panes and marks the focused one (PERSO-429).
///
/// The quiet design (`docs/tui-design/quiet.md`), panes told apart by tone
/// with no frames, would be a second variant; until it is built, every
/// theme draws cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chrome {
    /// Rounded frames around every pane; the focused one has a frame in
    /// `border_focused` and its title in a pill of that colour.
    Cards,
}

/// How many colours the terminal shows (PERSO-429 unit 11), picked once at
/// startup from the environment by [`Depth::detect`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    /// 24-bit colour: the slots go out as they are.
    TrueColor,
    /// The xterm 256-colour palette: each RGB slot is its nearest index.
    Ansi256,
    /// No colour at all (`NO_COLOR`): the terminal's own foreground and
    /// background, with fills reversed and the accents bold.
    NoColor,
}

impl Depth {
    /// The depth the environment asks for, from the values of `NO_COLOR`
    /// and `COLORTERM` (`None` for an unset variable): a non-empty
    /// `NO_COLOR` means no colour (<https://no-color.org>), a `COLORTERM`
    /// of `truecolor` or `24bit` means RGB, anything else 256 colours.
    pub fn detect(no_color: Option<&str>, colorterm: Option<&str>) -> Self {
        if no_color.is_some_and(|v| !v.is_empty()) {
            return Self::NoColor;
        }
        match colorterm.map(str::to_ascii_lowercase).as_deref() {
            Some("truecolor" | "24bit") => Self::TrueColor,
            _ => Self::Ansi256,
        }
    }

    /// Bring the colours of a drawn frame down to this depth, after
    /// [`Theme::at_depth`] did the slots: at 256 colours an RGB a renderer
    /// built itself (a calendar's own colour) becomes its nearest index; at
    /// no colour every cell loses its colours, a cell with a fill turns
    /// reversed and one in an accent bold.
    pub fn finish(self, buffer: &mut Buffer) {
        match self {
            Self::TrueColor => {}
            Self::Ansi256 => {
                for cell in &mut buffer.content {
                    cell.fg = to_ansi256(cell.fg);
                    cell.bg = to_ansi256(cell.bg);
                }
            }
            Self::NoColor => {
                for cell in &mut buffer.content {
                    let mut modifier = cell.modifier;
                    if cell.bg != Color::Reset {
                        modifier.insert(Modifier::REVERSED);
                    }
                    if cell.fg == MONO_BOLD || cell.bg == MONO_BOLD {
                        modifier.insert(Modifier::BOLD);
                    }
                    cell.modifier = modifier;
                    cell.fg = Color::Reset;
                    cell.bg = Color::Reset;
                }
            }
        }
    }
}

/// `colour` at 256 colours: an RGB becomes its nearest index, anything
/// else (an index, a named colour, `Reset`) is kept.
fn to_ansi256(colour: Color) -> Color {
    match colour {
        Color::Rgb(r, g, b) => Color::Indexed(nearest_xterm_index(r, g, b)),
        other => other,
    }
}

/// The six levels of each channel of the xterm colour cube.
const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// The xterm-256 index nearest to `(r, g, b)` by squared distance in sRGB,
/// among the colour cube (16 to 231) and the grey ramp (232 to 255). The
/// sixteen system colours below 16 are left out: each terminal sets its own.
pub fn nearest_xterm_index(r: u8, g: u8, b: u8) -> u8 {
    let distance = |index: u8| {
        let (ir, ig, ib) = xterm_rgb(index).unwrap_or_default();
        let d = |a: u8, b: u8| (i32::from(a) - i32::from(b)).pow(2);
        d(r, ir) + d(g, ig) + d(b, ib)
    };
    // The lowest index wins a tie, so the cube is preferred to the ramp.
    (16..=255)
        .min_by_key(|&index| distance(index))
        .unwrap_or(16)
}

/// The RGB value of xterm-256 index `index`, `None` for the sixteen system
/// colours, whose value is the terminal's.
pub fn xterm_rgb(index: u8) -> Option<(u8, u8, u8)> {
    match index {
        0..=15 => None,
        16..=231 => {
            let i = usize::from(index - 16);
            Some((
                CUBE_LEVELS[i / 36],
                CUBE_LEVELS[i / 6 % 6],
                CUBE_LEVELS[i % 6],
            ))
        }
        232..=255 => {
            let level = 8 + 10 * (index - 232);
            Some((level, level, level))
        }
    }
}

impl Theme {
    /// This theme brought down to `depth`. True colour keeps it as it is.
    /// 256 colours map each RGB slot to its nearest xterm index and raise
    /// `border` to `text_faint`: the cards' frame lands next to the canvas
    /// there, and a 1.66:1 line can vanish. No colour is
    /// [`Theme::monochrome`], whatever theme was asked for.
    pub fn at_depth(self, depth: Depth) -> Self {
        match depth {
            Depth::TrueColor => self,
            Depth::NoColor => Self::monochrome(),
            Depth::Ansi256 => {
                let m = to_ansi256;
                let border = match self.border {
                    Color::Rgb(..) => m(self.text_faint),
                    other => other,
                };
                Self {
                    bg: m(self.bg),
                    surface: m(self.surface),
                    text: m(self.text),
                    text_muted: m(self.text_muted),
                    text_faint: m(self.text_faint),
                    border,
                    border_focused: m(self.border_focused),
                    panel_bg: m(self.panel_bg),
                    overlay_rule: m(self.overlay_rule),
                    soft: m(self.soft),
                    chrome: self.chrome,
                    depth,
                    selection: m(self.selection),
                    unread: m(self.unread),
                    unread_count: m(self.unread_count),
                    accent: m(self.accent),
                    accent_alt: m(self.accent_alt),
                    heading: m(self.heading),
                    emphasis: m(self.emphasis),
                    code: m(self.code),
                    signal: m(self.signal),
                    flag: m(self.flag),
                    ink: m(self.ink),
                    success: m(self.success),
                    warning: m(self.warning),
                    error: m(self.error),
                    info: m(self.info),
                }
            }
        }
    }

    /// The theme of [`Depth::NoColor`]. The canvas and the overlay ground
    /// are the terminal's (`Reset`), as in [`Theme::terminal`]; every other
    /// slot holds one of two named colours that never reach the terminal:
    /// they tell [`Depth::finish`] which cells to set in bold
    /// ([`MONO_BOLD`]: the accent, the signal and the unread marks) and
    /// which grounds are fills to reverse (any slot but the two grounds).
    pub const fn monochrome() -> Self {
        const B: Color = MONO_BOLD;
        const P: Color = MONO_PLAIN;
        Self {
            bg: Color::Reset,
            surface: P,
            text: P,
            text_muted: P,
            text_faint: P,
            border: P,
            border_focused: B,
            panel_bg: Color::Reset,
            overlay_rule: P,
            soft: P,
            signal: B,
            flag: P,
            ink: P,
            selection: P,
            unread: B,
            unread_count: B,
            accent: B,
            accent_alt: P,
            heading: P,
            emphasis: P,
            code: P,
            success: P,
            warning: P,
            error: P,
            info: P,
            chrome: Chrome::Cards,
            depth: Depth::NoColor,
        }
    }

    /// The original hardcoded palette (Catppuccin Mocha).
    pub const fn catppuccin_mocha() -> Self {
        Self {
            bg: Color::Rgb(30, 30, 46),                // base
            surface: Color::Rgb(49, 50, 68),           // surface0
            text: Color::Rgb(205, 214, 244),           // text
            text_muted: Color::Rgb(166, 173, 200),     // subtext0
            text_faint: Color::Rgb(108, 112, 134),     // overlay0
            border: Color::Rgb(69, 71, 90),            // surface1
            border_focused: Color::Rgb(250, 179, 135), // peach
            panel_bg: Color::Rgb(24, 24, 37),          // mantle (below base)
            overlay_rule: Color::Rgb(69, 71, 90),      // surface1
            soft: Color::Rgb(24, 24, 37),              // mantle
            signal: Color::Rgb(250, 179, 135),         // peach
            flag: Color::Rgb(249, 226, 175),           // yellow
            ink: Color::Rgb(17, 17, 27),               // crust
            selection: Color::Rgb(166, 227, 161),      // green
            unread: Color::Rgb(250, 179, 135),         // peach, as signal
            unread_count: Color::Rgb(250, 179, 135),   // peach
            accent: Color::Rgb(137, 180, 250),         // blue
            accent_alt: Color::Rgb(148, 226, 213),     // teal
            heading: Color::Rgb(203, 166, 247),        // mauve
            emphasis: Color::Rgb(249, 226, 175),       // yellow
            code: Color::Rgb(250, 179, 135),           // peach
            success: Color::Rgb(166, 227, 161),        // green
            warning: Color::Rgb(249, 226, 175),        // yellow
            error: Color::Rgb(243, 139, 168),          // red
            info: Color::Rgb(137, 180, 250),           // blue
            chrome: Chrome::Cards,
            depth: Depth::TrueColor,
        }
    }

    /// Catppuccin Latte (light variant), deliberately not the upstream palette
    /// in every slot that draws text: upstream Latte puts most of its colours
    /// under the WCAG AA 4.5:1 text contrast on `bg`, on `panel_bg` or, for
    /// the cursor row, the pickers' cursor and code, on `surface`. Each such
    /// slot is the upstream colour darkened just far enough to reach 4.5:1 on
    /// every ground it is drawn on (PERSO-179, and the light-theme pair table
    /// in the tests), and `text_faint` far enough to reach 3:1, the bar the
    /// desktop sets for its disabled text. Re-syncing with upstream must keep
    /// the darkened values, or the light theme's text falls under 4.5:1 again.
    pub const fn catppuccin_latte() -> Self {
        Self {
            bg: Color::Rgb(239, 241, 245),           // base
            surface: Color::Rgb(204, 208, 218),      // surface0
            text: Color::Rgb(76, 79, 105),           // text
            text_muted: Color::Rgb(86, 88, 111),     // subtext1 darkened to 4.5:1 on surface
            text_faint: Color::Rgb(129, 133, 146),   // overlay0 darkened to 3:1
            border: Color::Rgb(129, 133, 146),       // overlay0 darkened to 3:1
            border_focused: Color::Rgb(179, 70, 8),  // peach darkened to 4.5:1, it titles overlays
            panel_bg: Color::Rgb(230, 233, 239),     // mantle (below base)
            overlay_rule: Color::Rgb(188, 192, 204), // surface1
            soft: Color::Rgb(220, 224, 232),         // crust
            signal: Color::Rgb(179, 70, 8),          // peach darkened to 4.5:1, as border_focused
            flag: Color::Rgb(146, 93, 19),           // yellow darkened to 4.5:1, as emphasis
            ink: Color::Rgb(239, 241, 245),          // base
            selection: Color::Rgb(41, 102, 27),      // green darkened to 4.5:1 on surface
            unread: Color::Rgb(179, 70, 8),          // peach darkened, as signal
            unread_count: Color::Rgb(179, 70, 8),    // peach darkened, as signal
            accent: Color::Rgb(13, 90, 244),         // blue darkened to 4.5:1
            accent_alt: Color::Rgb(18, 116, 122),    // teal darkened to 4.5:1
            heading: Color::Rgb(115, 48, 202),       // mauve darkened to 4.5:1 on surface
            emphasis: Color::Rgb(146, 93, 19),       // yellow darkened to 4.5:1
            code: Color::Rgb(152, 60, 7),            // peach darkened to 4.5:1 on surface
            success: Color::Rgb(41, 102, 28),        // green darkened to 4.5:1 on surface
            warning: Color::Rgb(146, 93, 19),        // yellow darkened to 4.5:1
            error: Color::Rgb(208, 15, 56),          // red darkened to 4.5:1
            info: Color::Rgb(28, 95, 229),           // blue darkened to 4.5:1
            chrome: Chrome::Cards,
            depth: Depth::TrueColor,
        }
    }

    /// The Mac app's dark palette (clients/desktop/src/index.css, Basenord
    /// Palette D inverted): Prussian ground, Cream text, Ocean for focus and
    /// links, Pumpkin for the cursor, and the app's terminal colours for the
    /// rest, so the TUI, the app and its `mailypoppins` Neovim colorscheme
    /// read as one product.
    pub const fn mailypoppins() -> Self {
        Self {
            bg: Color::Rgb(12, 27, 51),       // #0C1B33 Prussian, the app's canvas
            surface: Color::Rgb(23, 74, 104), // #174A68 the app's selection
            text: Color::Rgb(244, 241, 232),  // #F4F1E8 Cream
            text_muted: Color::Rgb(180, 191, 206), // #B4BFCE muted-foreground
            text_faint: Color::Rgb(125, 139, 163), // #7D8BA3 disabled-foreground
            border: Color::Rgb(37, 64, 106),  // #25406A
            border_focused: Color::Rgb(75, 163, 204), // #4BA3CC ring, Ocean lightened
            panel_bg: Color::Rgb(19, 43, 77), // #132B4D overlay, raised above bg
            overlay_rule: Color::Rgb(46, 77, 124), // #2E4D7C
            soft: Color::Rgb(26, 51, 88),     // #1A3358
            signal: Color::Rgb(255, 103, 0),  // #FF6700 Pumpkin
            flag: Color::Rgb(242, 193, 78),   // #F2C14E terminal yellow
            ink: Color::Rgb(12, 27, 51),      // #0C1B33 Prussian
            selection: Color::Rgb(255, 138, 61), // #FF8A3D Pumpkin, readable as text
            unread: Color::Rgb(255, 103, 0),  // #FF6700, as signal
            unread_count: Color::Rgb(255, 103, 0), // #FF6700, as signal
            accent: Color::Rgb(109, 182, 218), // #6DB6DA link
            accent_alt: Color::Rgb(92, 200, 200), // #5CC8C8 terminal cyan
            heading: Color::Rgb(215, 162, 232), // #D7A2E8 terminal magenta
            emphasis: Color::Rgb(242, 193, 78), // #F2C14E terminal yellow
            code: Color::Rgb(255, 138, 61),   // #FF8A3D
            success: Color::Rgb(143, 209, 158), // #8FD19E terminal green
            warning: Color::Rgb(255, 114, 18), // #FF7212 the app's warning, Pumpkin lightened
            error: Color::Rgb(255, 122, 133), // #FF7A85 destructive
            info: Color::Rgb(75, 163, 204),   // #4BA3CC
            chrome: Chrome::Cards,
            depth: Depth::TrueColor,
        }
    }

    /// The Mac app's light palette (Basenord Palette D): Cream ground,
    /// Prussian text, the same roles as [`Theme::mailypoppins`]. Three slots
    /// are a step darker than the app's colour they come from, `selection`,
    /// `accent_alt` and `success`, so they reach 4.5:1 on every ground the TUI
    /// draws them on (the light-theme pair table in the tests).
    pub const fn mailypoppins_light() -> Self {
        Self {
            bg: Color::Rgb(244, 241, 232),       // #F4F1E8 Cream, the app's canvas
            surface: Color::Rgb(207, 227, 238),  // #CFE3EE the app's selection
            text: Color::Rgb(12, 27, 51),        // #0C1B33 Prussian
            text_muted: Color::Rgb(70, 84, 108), // #46546C muted-foreground
            text_faint: Color::Rgb(119, 131, 154), // #77839A disabled-foreground
            border: Color::Rgb(119, 131, 154),   // #77839A
            border_focused: Color::Rgb(31, 111, 147), // #1F6F93 ring
            panel_bg: Color::Rgb(236, 232, 221), // #ECE8DD muted, set off from bg
            overlay_rule: Color::Rgb(119, 131, 154), // #77839A, as border
            soft: Color::Rgb(236, 232, 221),     // #ECE8DD muted
            signal: Color::Rgb(178, 70, 0),      // #B24600 Pumpkin darkened
            flag: Color::Rgb(138, 97, 0),        // #8A6100 terminal yellow
            ink: Color::Rgb(244, 241, 232),      // #F4F1E8 Cream
            selection: Color::Rgb(170, 67, 0),   // #AA4300 Pumpkin darkened, 4.5:1 on surface
            unread: Color::Rgb(178, 70, 0),      // #B24600, as signal
            unread_count: Color::Rgb(178, 70, 0), // #B24600
            accent: Color::Rgb(26, 99, 133),     // #1A6385 link
            accent_alt: Color::Rgb(28, 116, 116), // #1C7474 terminal cyan darkened, 4.5:1 on panel_bg
            heading: Color::Rgb(138, 63, 160),    // #8A3FA0 terminal magenta
            emphasis: Color::Rgb(138, 97, 0),     // #8A6100 terminal yellow
            code: Color::Rgb(160, 64, 0),         // #A04000
            success: Color::Rgb(43, 113, 57), // #2B7139 terminal green darkened, 4.5:1 on surface
            warning: Color::Rgb(178, 70, 0),  // #B24600 the app's warning, Pumpkin darkened
            error: Color::Rgb(180, 35, 46),   // #B4232E destructive
            info: Color::Rgb(31, 111, 147),   // #1F6F93
            chrome: Chrome::Cards,
            depth: Depth::TrueColor,
        }
    }

    /// Tokyo Night.
    pub const fn tokyo_night() -> Self {
        Self {
            bg: Color::Rgb(26, 27, 38),                // bg
            surface: Color::Rgb(41, 46, 66),           // bg_highlight
            text: Color::Rgb(192, 202, 245),           // fg
            text_muted: Color::Rgb(169, 177, 214),     // fg_dark
            text_faint: Color::Rgb(86, 95, 137),       // comment
            border: Color::Rgb(59, 66, 97),            // fg_gutter
            border_focused: Color::Rgb(255, 158, 100), // orange
            panel_bg: Color::Rgb(22, 22, 30),          // darker than bg
            overlay_rule: Color::Rgb(59, 66, 97),      // fg_gutter
            soft: Color::Rgb(31, 35, 53),              // bg of the storm variant
            signal: Color::Rgb(255, 158, 100),         // orange
            flag: Color::Rgb(224, 175, 104),           // yellow
            ink: Color::Rgb(26, 27, 38),               // bg
            selection: Color::Rgb(158, 206, 106),      // green
            unread: Color::Rgb(255, 158, 100),         // orange, as signal
            unread_count: Color::Rgb(255, 158, 100),   // orange
            accent: Color::Rgb(122, 162, 247),         // blue
            accent_alt: Color::Rgb(115, 218, 202),     // teal
            heading: Color::Rgb(187, 154, 247),        // purple
            emphasis: Color::Rgb(224, 175, 104),       // yellow
            code: Color::Rgb(255, 158, 100),           // orange
            success: Color::Rgb(158, 206, 106),        // green
            warning: Color::Rgb(224, 175, 104),        // yellow
            error: Color::Rgb(247, 118, 142),          // red
            info: Color::Rgb(122, 162, 247),           // blue
            chrome: Chrome::Cards,
            depth: Depth::TrueColor,
        }
    }

    /// The palette of the Rex terminal's dark theme Abyssal Trench and of
    /// the `abyssal-trench` themes of pi, superfile and Neovim: the abyssal ground, pi's
    /// panel and selection fills, and the Rex cursor green for focus, the
    /// cursor bar and unread mail, as superfile draws its active border.
    pub const fn abyssal_trench() -> Self {
        Self {
            bg: Color::Rgb(6, 16, 26),                // #06101A Rex background
            surface: Color::Rgb(32, 48, 64),          // #203040 pi selected
            text: Color::Rgb(185, 204, 216),          // #B9CCD8 pi fg
            text_muted: Color::Rgb(143, 163, 179),    // #8FA3B3 pi soft
            text_faint: Color::Rgb(111, 125, 133),    // #6F7D85 pi muted
            border: Color::Rgb(45, 56, 65),           // #2D3841 pi line
            border_focused: Color::Rgb(79, 227, 193), // #4FE3C1 Rex cursor
            panel_bg: Color::Rgb(12, 26, 40),         // #0C1A28 pi panel
            overlay_rule: Color::Rgb(51, 66, 79),     // #33424F line, raised as panel is
            soft: Color::Rgb(22, 37, 53),             // #162535 between panel and selected
            signal: Color::Rgb(79, 227, 193),         // #4FE3C1 Rex cursor
            flag: Color::Rgb(211, 180, 102),          // #D3B466 pi gold
            ink: Color::Rgb(6, 16, 26),               // #06101A Rex background
            selection: Color::Rgb(79, 227, 193),      // #4FE3C1 Rex cursor
            unread: Color::Rgb(79, 227, 193),         // #4FE3C1, as signal
            unread_count: Color::Rgb(79, 227, 193),   // #4FE3C1, as signal
            accent: Color::Rgb(91, 155, 213),         // #5B9BD5 pi blue
            accent_alt: Color::Rgb(108, 184, 196),    // #6CB8C4 pi cyan
            heading: Color::Rgb(178, 148, 187),       // #B294BB pi purple
            emphasis: Color::Rgb(211, 180, 102),      // #D3B466 pi gold
            code: Color::Rgb(79, 227, 193),           // #4FE3C1 pi inline code
            success: Color::Rgb(87, 197, 156),        // #57C59C pi teal
            warning: Color::Rgb(211, 180, 102),       // #D3B466 pi gold
            error: Color::Rgb(224, 108, 117),         // #E06C75 pi red
            info: Color::Rgb(91, 155, 213),           // #5B9BD5 pi blue
            chrome: Chrome::Cards,
            depth: Depth::TrueColor,
        }
    }

    /// Terminal-adaptive theme: surfaces use `Color::Reset` so the terminal's
    /// own background shows through, and the rest of the palette uses the 16
    /// ANSI named colors so the whole TUI follows the user's terminal theme
    /// (light or dark).
    ///
    /// Two deliberate exceptions to "Reset everywhere":
    /// - `surface` is `DarkGray` (not `Reset`): the cursor row, status bar and
    ///   code blocks paint text over `surface` and rely on it contrasting with
    ///   `bg`. With `surface == Reset` the cursor row would be invisible.
    /// - `selection` is `White` so the cursor-row foreground stays legible on
    ///   the `DarkGray` surface on both light and dark terminals.
    pub const fn terminal() -> Self {
        Self {
            bg: Color::Reset,         // terminal default background
            surface: Color::DarkGray, // must contrast with bg (cursor row)
            text: Color::Reset,       // terminal default foreground
            text_muted: Color::Gray,
            text_faint: Color::Gray, // stays legible on the DarkGray status bar
            border: Color::DarkGray,
            border_focused: Color::Cyan,
            // Modals inherit the terminal background; `panel_contrast_fg`
            // falls back to `surface` so their border/dim still reads.
            panel_bg: Color::Reset,
            overlay_rule: Color::Gray,
            soft: Color::DarkGray, // no tone to spare between bg and surface
            signal: Color::Yellow,
            flag: Color::Yellow,
            ink: Color::Black,
            selection: Color::White, // cursor-row fg over DarkGray surface
            unread: Color::Yellow,
            unread_count: Color::Yellow,
            accent: Color::Blue,
            accent_alt: Color::Cyan,
            heading: Color::Magenta,
            emphasis: Color::Yellow,
            code: Color::Yellow,
            success: Color::Green,
            warning: Color::Yellow,
            error: Color::Red,
            info: Color::Blue,
            chrome: Chrome::Cards,
            depth: Depth::TrueColor,
        }
    }

    /// Readable foreground for text painted on an accent-colored background
    /// (badges, action-button chips). When `panel_bg` is `Color::Reset` (the
    /// terminal-adaptive theme), fall back to `surface` — which is guaranteed
    /// to contrast with the terminal background — instead of `bg`, which would
    /// be invisible on a `Reset` terminal. (#0032, herdr `panel_contrast_fg`.)
    pub fn panel_contrast_fg(&self) -> Color {
        match self.panel_bg {
            Color::Reset => self.surface,
            color => color,
        }
    }

    /// Look up a built-in theme by name (case-insensitive, with a few
    /// aliases, [`canonical_name`]). Returns `None` for unknown names.
    pub fn by_name(name: &str) -> Option<Self> {
        canonical_name(name).map(Self::builtin)
    }

    /// The built-in theme of a [`THEME_NAMES`] entry.
    fn builtin(canonical: &'static str) -> Self {
        match canonical {
            "mailypoppins-light" => Self::mailypoppins_light(),
            "catppuccin-mocha" => Self::catppuccin_mocha(),
            "catppuccin-latte" => Self::catppuccin_latte(),
            "tokyo-night" => Self::tokyo_night(),
            "abyssal-trench" => Self::abyssal_trench(),
            "terminal" => Self::terminal(),
            _ => Self::mailypoppins(),
        }
    }
}

/// The canonical [`THEME_NAMES`] entry of a theme name as config.toml may
/// spell it: case-insensitive, trimmed, with a few aliases; empty (unset)
/// is the default theme. `None` for an unknown name.
pub fn canonical_name(name: &str) -> Option<&'static str> {
    let canonical = match name.trim().to_lowercase().as_str() {
        "" | "default" | "mailypoppins" | "mailypoppins-dark" => "mailypoppins",
        "catppuccin" | "catppuccin-mocha" => "catppuccin-mocha",
        "latte" | "catppuccin-latte" => "catppuccin-latte",
        "mailypoppins-light" => "mailypoppins-light",
        "tokyo-night" | "tokyonight" => "tokyo-night",
        "abyssal-trench" | "abyssal trench" | "abyssaltrench" => "abyssal-trench",
        "terminal" | "transparent" | "ansi" => "terminal",
        _ => return None,
    };
    Some(canonical)
}

impl Default for Theme {
    fn default() -> Self {
        Self::mailypoppins()
    }
}

/// The bold role of [`Theme::monochrome`]: a slot in it draws bold at no
/// colour. A named colour, so no RGB or index stands in a slot there.
pub const MONO_BOLD: Color = Color::White;
/// The plain role of [`Theme::monochrome`]: a foreground in it draws in the
/// terminal's own, a background in it is a fill [`Depth::finish`] reverses.
pub const MONO_PLAIN: Color = Color::Gray;

static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static GLOBAL_REVISION: AtomicU64 = AtomicU64::new(0);
static DEPTH: OnceLock<Depth> = OnceLock::new();

/// Every built-in theme, in [`THEME_NAMES`] order, brought down to the
/// depth [`set_depth`] set. Built on first use, so a switch is an index
/// store and [`active`] stays a plain `&'static` borrow.
static THEMES: OnceLock<Vec<Theme>> = OnceLock::new();
/// Whether [`init`] ran: only its first call takes effect.
static INITIALISED: AtomicBool = AtomicBool::new(false);

/// Set the process-wide colour depth. The TUI's entry calls it once with
/// [`Depth::detect`] over its environment, before [`init`]; only the first
/// call takes effect. A process that never calls it (the tests) draws in
/// true colour.
pub fn set_depth(depth: Depth) {
    let _ = DEPTH.set(depth);
}

fn themes() -> &'static [Theme] {
    THEMES.get_or_init(|| {
        let depth = DEPTH.get().copied().unwrap_or(Depth::TrueColor);
        THEME_NAMES
            .iter()
            .map(|name| Theme::builtin(name).at_depth(depth))
            .collect()
    })
}

fn index_of(canonical: &str) -> usize {
    THEME_NAMES
        .iter()
        .position(|name| *name == canonical)
        .unwrap_or(0)
}

/// Select the process-wide theme by name, brought down to the depth
/// [`set_depth`] set. Only the first call takes effect (the TUI calls this
/// once at startup, before the first frame; later changes go through
/// [`switch`]). Returns a warning message when the name is unknown; the
/// default theme is used instead of failing.
pub fn init(name: &str) -> Option<String> {
    let canonical = canonical_name(name);
    if !INITIALISED.swap(true, Ordering::Relaxed) {
        ACTIVE.store(
            index_of(canonical.unwrap_or(DEFAULT_THEME_NAME)),
            Ordering::Relaxed,
        );
    }
    match canonical {
        Some(_) => None,
        None => Some(format!(
            "Unknown theme '{}' in config.toml; using '{}'. Available: {}",
            name,
            DEFAULT_THEME_NAME,
            THEME_NAMES.join(", ")
        )),
    }
}

/// Make `name` the active theme, at the depth every built-in was brought
/// down to, and bump [`revision`] so a cache of drawn styles refills
/// (PERSO-440). Returns the canonical name; an unknown name is an error and
/// leaves the active theme alone. Under a test pin the switch re-pins this
/// thread at the pin's depth and moves nothing process-wide.
pub fn switch(name: &str) -> Result<&'static str, String> {
    let canonical = canonical_name(name).ok_or_else(|| {
        format!(
            "Unknown theme '{name}'. Available: {}",
            THEME_NAMES.join(", ")
        )
    })?;
    #[cfg(any(test, feature = "test-support"))]
    if test_theme::repin(canonical) {
        return Ok(canonical);
    }
    INITIALISED.store(true, Ordering::Relaxed);
    ACTIVE.store(index_of(canonical), Ordering::Relaxed);
    GLOBAL_REVISION.fetch_add(1, Ordering::Relaxed);
    Ok(canonical)
}

/// The canonical name of the process-wide theme (a test pin has none).
pub fn active_name() -> &'static str {
    THEME_NAMES[ACTIVE.load(Ordering::Relaxed)]
}

/// A counter that moves on every [`switch`]: anything that keeps
/// theme-coloured styles across frames keys on it. A pinned switch moves a
/// counter of its own thread's, so a test sees its own switch and no other.
pub fn revision() -> u64 {
    let global = GLOBAL_REVISION.load(Ordering::Relaxed);
    #[cfg(any(test, feature = "test-support"))]
    let global = global.wrapping_add(test_theme::revision());
    global
}

/// The active theme. Falls back to the default theme when `init` was never
/// called (e.g. in tests).
pub fn active() -> &'static Theme {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(theme) = test_theme::pinned() {
        return theme;
    }
    &themes()[ACTIVE.load(Ordering::Relaxed)]
}

/// A theme pinned on one test thread over the process-wide one, so a test
/// draws a frame at another depth, or switches the theme, without touching
/// the process-wide theme every other test reads.
#[cfg(any(test, feature = "test-support"))]
pub mod test_theme {
    use std::cell::Cell;

    use super::Theme;

    thread_local! {
        static PINNED: Cell<Option<&'static Theme>> = const { Cell::new(None) };
        static REVISION: Cell<u64> = const { Cell::new(0) };
    }

    /// [`super::switch`] under a pin: re-pin this thread at `canonical`,
    /// brought down to the pinned theme's depth, and bump this thread's
    /// revision. `false` when nothing is pinned. The pin's drop restores
    /// what was there before the pin, so the switch ends with it.
    pub(super) fn repin(canonical: &'static str) -> bool {
        let Some(pinned) = pinned() else {
            return false;
        };
        let theme: &'static Theme =
            Box::leak(Box::new(Theme::builtin(canonical).at_depth(pinned.depth)));
        PINNED.with(|c| c.set(Some(theme)));
        REVISION.with(|c| c.set(c.get() + 1));
        true
    }

    /// This thread's count of pinned switches.
    pub(super) fn revision() -> u64 {
        REVISION.with(Cell::get)
    }

    /// The theme pinned on this thread, `None` while nothing holds one.
    pub fn pinned() -> Option<&'static Theme> {
        PINNED.with(Cell::get)
    }

    /// Holds [`super::active`] at one theme on this thread, restoring the
    /// previous pin on drop.
    pub struct PinnedTheme {
        previous: Option<&'static Theme>,
    }

    impl PinnedTheme {
        pub fn set(theme: Theme) -> Self {
            // One small theme per pin, leaked so `active` can hand out a
            // `'static` reference as the process-wide table does.
            let theme: &'static Theme = Box::leak(Box::new(theme));
            Self {
                previous: PINNED.with(|c| c.replace(Some(theme))),
            }
        }
    }

    impl Drop for PinnedTheme {
        fn drop(&mut self) {
            PINNED.with(|c| c.set(self.previous));
        }
    }
}

/// Every colour slot of `t`, by name (the theme tests, and the switch's
/// stale-colour check in the golden frames).
#[cfg(test)]
pub(crate) fn named_slots(t: &Theme) -> [(&'static str, Color); 25] {
    [
        ("bg", t.bg),
        ("surface", t.surface),
        ("text", t.text),
        ("text_muted", t.text_muted),
        ("text_faint", t.text_faint),
        ("border", t.border),
        ("border_focused", t.border_focused),
        ("panel_bg", t.panel_bg),
        ("overlay_rule", t.overlay_rule),
        ("soft", t.soft),
        ("selection", t.selection),
        ("unread", t.unread),
        ("unread_count", t.unread_count),
        ("accent", t.accent),
        ("accent_alt", t.accent_alt),
        ("heading", t.heading),
        ("emphasis", t.emphasis),
        ("code", t.code),
        ("signal", t.signal),
        ("flag", t.flag),
        ("ink", t.ink),
        ("success", t.success),
        ("warning", t.warning),
        ("error", t.error),
        ("info", t.info),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_advertised_names_resolve() {
        for name in THEME_NAMES {
            assert!(Theme::by_name(name).is_some(), "theme '{name}' missing");
        }
    }

    #[test]
    fn default_theme_is_the_app_palette() {
        let theme = Theme::by_name(DEFAULT_THEME_NAME).unwrap();
        assert_eq!(theme, Theme::default());
        assert_eq!(theme, Theme::mailypoppins());
    }

    #[test]
    fn catppuccin_mocha_keeps_the_original_palette() {
        // The TUI's original hardcoded Catppuccin Mocha: base bg, text, accent.
        let theme = Theme::catppuccin_mocha();
        assert_eq!(theme.bg, Color::Rgb(30, 30, 46));
        assert_eq!(theme.text, Color::Rgb(205, 214, 244));
        assert_eq!(theme.accent, Color::Rgb(137, 180, 250));
    }

    #[test]
    fn lookup_is_case_insensitive_and_aliased() {
        assert_eq!(Theme::by_name("Tokyo-Night"), Some(Theme::tokyo_night()));
        assert_eq!(
            Theme::by_name("catppuccin"),
            Some(Theme::catppuccin_mocha())
        );
        assert_eq!(Theme::by_name("default"), Some(Theme::mailypoppins()));
        assert_eq!(Theme::by_name(""), Some(Theme::mailypoppins()));
    }

    #[test]
    fn mailypoppins_themes_resolve_and_follow_the_app() {
        assert_eq!(Theme::by_name("mailypoppins"), Some(Theme::mailypoppins()));
        assert_eq!(
            Theme::by_name("Mailypoppins-Dark"),
            Some(Theme::mailypoppins())
        );
        assert_eq!(
            Theme::by_name("mailypoppins-light"),
            Some(Theme::mailypoppins_light())
        );
        // The grounds are the app's canvases: Prussian dark, Cream light.
        assert_eq!(Theme::mailypoppins().bg, Color::Rgb(12, 27, 51));
        assert_eq!(Theme::mailypoppins_light().bg, Color::Rgb(244, 241, 232));
        assert_eq!(Theme::mailypoppins().text, Theme::mailypoppins_light().bg);
    }

    #[test]
    fn terminal_theme_resolves_and_aliases() {
        assert_eq!(Theme::by_name("terminal"), Some(Theme::terminal()));
        assert_eq!(Theme::by_name("transparent"), Some(Theme::terminal()));
        assert_eq!(Theme::by_name("ansi"), Some(Theme::terminal()));
        assert_eq!(Theme::by_name("TERMINAL"), Some(Theme::terminal()));
    }

    #[test]
    fn terminal_theme_uses_reset_and_ansi_slots() {
        let t = Theme::terminal();
        // Surfaces let the terminal background show through...
        assert_eq!(t.bg, Color::Reset);
        assert_eq!(t.text, Color::Reset);
        // ...except `surface`, which must contrast with `bg` so the cursor
        // row / status bar stay visible on both light and dark terminals.
        assert_ne!(t.surface, Color::Reset);
        assert_eq!(t.surface, Color::DarkGray);
        // Status levels map to the expected ANSI named colors.
        assert_eq!(t.error, Color::Red);
        assert_eq!(t.warning, Color::Yellow);
        assert_eq!(t.success, Color::Green);
        // No RGB anywhere: the whole palette follows the terminal.
        for slot in [
            t.bg,
            t.surface,
            t.text,
            t.text_muted,
            t.text_faint,
            t.border,
            t.border_focused,
            t.panel_bg,
            t.overlay_rule,
            t.soft,
            t.selection,
            t.unread,
            t.unread_count,
            t.accent,
            t.accent_alt,
            t.heading,
            t.emphasis,
            t.code,
            t.signal,
            t.flag,
            t.ink,
            t.success,
            t.warning,
            t.error,
            t.info,
        ] {
            assert!(
                !matches!(slot, Color::Rgb(..) | Color::Indexed(_)),
                "terminal theme slot {slot:?} is not an ANSI named color"
            );
        }
    }

    /// The WCAG relative luminance of an sRGB colour.
    fn luminance(color: Color) -> Option<f64> {
        let Color::Rgb(r, g, b) = color else {
            return None;
        };
        let channel = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        Some(0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b))
    }

    /// PERSO-179: every colour the list paints text in reads at 4.5:1, the
    /// WCAG AA bar for text, on both grounds a row can sit on, `bg` and the
    /// `panel_bg` of an expanded conversation, in every theme with colours of
    /// its own; the terminal theme's ANSI colours are the terminal's to pick.
    #[test]
    fn text_slots_reach_4_5_to_1_on_bg_and_panel_bg_in_every_opaque_theme() {
        let mut failures = Vec::new();
        let mut checked = 0;
        for name in THEME_NAMES {
            let t = Theme::by_name(name).expect("an advertised theme");
            if luminance(t.bg).is_none() {
                continue;
            }
            for (ground_name, ground) in [("bg", t.bg), ("panel_bg", t.panel_bg)] {
                for (slot, fg) in [
                    ("text", t.text),
                    ("text_muted", t.text_muted),
                    ("selection", t.selection),
                    ("accent", t.accent),
                    ("unread", t.unread),
                    ("warning", t.warning),
                ] {
                    let (a, b) = (
                        luminance(fg).expect("an RGB slot"),
                        luminance(ground).expect("an RGB ground"),
                    );
                    let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                    checked += 1;
                    if ratio < 4.5 {
                        failures.push(format!("{name}: {slot} on {ground_name} is {ratio:.2}:1"));
                    }
                }
            }
        }
        assert!(checked >= 5 * 12, "every opaque theme is checked");
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// What a pair has to reach: text 4.5:1, and 3:1 for borders and the
    /// faint text the desktop also holds to 3:1 (its disabled-foreground).
    const TEXT: f64 = 4.5;
    const UI: f64 = 3.0;

    /// `(foreground, its colour, ground, its colour, minimum, where it is
    /// drawn)`.
    type Pair = (&'static str, Color, &'static str, Color, f64, &'static str);

    /// Every foreground and ground the TUI draws text or chrome with, the
    /// desktop's `PAIRS` (clients/desktop/src/design/contrast.ts) for the
    /// terminal.
    fn pairs(t: &Theme) -> Vec<Pair> {
        let mut pairs = Vec::new();
        for (ground_name, ground) in [("bg", t.bg), ("panel_bg", t.panel_bg)] {
            for (slot, fg, need, use_) in [
                ("text", t.text, TEXT, "body text, list rows"),
                ("text_muted", t.text_muted, TEXT, "read rows, hints, labels"),
                ("selection", t.selection, TEXT, "highlighted sidebar item"),
                ("unread", t.unread, TEXT, "unread dot"),
                ("accent", t.accent, TEXT, "key hints, links, H2"),
                (
                    "accent_alt",
                    t.accent_alt,
                    TEXT,
                    "input cursors, H3, progress",
                ),
                (
                    "heading",
                    t.heading,
                    TEXT,
                    "header labels, H1, help titles, focused form row",
                ),
                ("emphasis", t.emphasis, TEXT, "focused compose label"),
                ("success", t.success, TEXT, "success status, save-here row"),
                (
                    "warning",
                    t.warning,
                    TEXT,
                    "warning status, sync failed tag",
                ),
                ("error", t.error, TEXT, "error status, sidebar sync failure"),
                ("info", t.info, TEXT, "info status"),
                (
                    "border_focused",
                    t.border_focused,
                    TEXT,
                    "overlay titles, input labels",
                ),
                ("border", t.border, UI, "pane borders"),
                (
                    "text_faint",
                    t.text_faint,
                    UI,
                    "timestamps, separators, placeholders",
                ),
            ] {
                pairs.push((slot, fg, ground_name, ground, need, use_));
            }
        }
        for (slot, fg, use_) in [
            ("text", t.text, "compose field under the cursor"),
            ("text_muted", t.text_muted, "compose label under the cursor"),
            ("selection", t.selection, "the cursor row of every list"),
            ("heading", t.heading, "the cursor of every picker"),
            ("code", t.code, "inline code and code blocks"),
            ("success", t.success, "the save-here row under the cursor"),
        ] {
            pairs.push((slot, fg, "surface", t.surface, TEXT, use_));
        }
        pairs.push((
            "bg",
            t.bg,
            "accent",
            t.accent,
            TEXT,
            "mode badge, view chip",
        ));
        pairs.push((
            "panel_contrast_fg",
            t.panel_contrast_fg(),
            "border_focused",
            t.border_focused,
            TEXT,
            "action chips",
        ));
        pairs
    }

    /// The light themes keep every pair of [`pairs`] at its minimum, the
    /// check the desktop's contrast test runs over its light palette: dark
    /// text on a light ground is where a terminal palette's colours most
    /// often fall short.
    #[test]
    fn the_light_themes_keep_every_pair_at_its_minimum() {
        let mut failures = Vec::new();
        for name in ["catppuccin-latte", "mailypoppins-light"] {
            let t = Theme::by_name(name).expect("an advertised theme");
            for (slot, fg, ground_name, ground, need, use_) in pairs(&t) {
                let (a, b) = (
                    luminance(fg).expect("an RGB slot"),
                    luminance(ground).expect("an RGB ground"),
                );
                let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
                if ratio < need {
                    failures.push(format!(
                        "{name}: {slot} on {ground_name} ({use_}) is {ratio:.2}:1, under {need}:1"
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// PERSO-429: the default theme carries the cards palette, the constants
    /// of `.sync/tui-redesign/designs/cards/build.py` (lines 30-46), each in
    /// the slot of the same meaning; its `ORANGE` marks unread mail too.
    #[test]
    fn the_default_theme_carries_the_cards_palette() {
        let t = Theme::mailypoppins();
        let mut failures = Vec::new();
        for (token, slot, value) in [
            ("CANVAS", t.bg, Color::Rgb(0x0C, 0x1B, 0x33)),
            ("OVERLAY", t.panel_bg, Color::Rgb(0x13, 0x2B, 0x4D)),
            ("OVERLAY_RULE", t.overlay_rule, Color::Rgb(0x2E, 0x4D, 0x7C)),
            ("FOCUS", t.border_focused, Color::Rgb(0x4B, 0xA3, 0xCC)),
            ("TEXT", t.text, Color::Rgb(0xF4, 0xF1, 0xE8)),
            ("MUTED", t.text_muted, Color::Rgb(0xB4, 0xBF, 0xCE)),
            ("FAINT", t.text_faint, Color::Rgb(0x7D, 0x8B, 0xA3)),
            ("ORANGE", t.signal, Color::Rgb(0xFF, 0x67, 0x00)),
            ("ORANGE", t.unread, Color::Rgb(0xFF, 0x67, 0x00)),
            ("ORANGE", t.unread_count, Color::Rgb(0xFF, 0x67, 0x00)),
            ("BORDER", t.border, Color::Rgb(0x25, 0x40, 0x6A)),
            ("CURSOR", t.surface, Color::Rgb(0x17, 0x4A, 0x68)),
            ("SOFT", t.soft, Color::Rgb(0x1A, 0x33, 0x58)),
            ("LINK", t.accent, Color::Rgb(0x6D, 0xB6, 0xDA)),
            ("GREEN", t.success, Color::Rgb(0x8F, 0xD1, 0x9E)),
            ("RED", t.error, Color::Rgb(0xFF, 0x7A, 0x85)),
            ("YELLOW", t.flag, Color::Rgb(0xF2, 0xC1, 0x4E)),
            ("INK", t.ink, Color::Rgb(0x0C, 0x1B, 0x33)),
        ] {
            if slot != value {
                failures.push(format!("{token}: {slot:?}, the design has {value:?}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// The one chrome there is: every built-in theme draws cards.
    #[test]
    fn every_built_in_theme_draws_cards() {
        for name in THEME_NAMES {
            let t = Theme::by_name(name).expect("an advertised theme");
            assert_eq!(t.chrome, Chrome::Cards, "{name}");
        }
    }

    /// The pairs the cards design measures (its NOTES.md, "Contrast", and
    /// the table `build.py` prints), at the minimum `build.py` holds them
    /// to: text 4.5:1, faint text, the cursor bar, the flag and the focus
    /// frame 3:1. Faint is not drawn on the cursor fill, where it measures
    /// 2.75:1; muted stands in for it there.
    fn cards_pairs(t: &Theme) -> Vec<Pair> {
        let mut pairs = Vec::new();
        for (ground_name, ground) in [
            ("bg", t.bg),
            ("panel_bg", t.panel_bg),
            ("soft", t.soft),
            ("surface", t.surface),
        ] {
            pairs.push(("text", t.text, ground_name, ground, TEXT, "primary text"));
            pairs.push((
                "text_muted",
                t.text_muted,
                ground_name,
                ground,
                TEXT,
                "secondary text",
            ));
            if ground_name != "surface" {
                pairs.push((
                    "text_faint",
                    t.text_faint,
                    ground_name,
                    ground,
                    UI,
                    "dates, counts",
                ));
            }
        }
        for (ground_name, ground, use_) in [
            ("accent", t.accent, "mode pill, active view pill"),
            ("border_focused", t.border_focused, "focus title pill"),
            ("signal", t.signal, "unread count pill"),
            ("success", t.success, "sync pill"),
            ("error", t.error, "error pill"),
        ] {
            pairs.push(("ink", t.ink, ground_name, ground, TEXT, use_));
        }
        for (slot, fg, ground_name, ground, need, use_) in [
            ("signal", t.signal, "bg", t.bg, TEXT, "today, unread"),
            ("signal", t.signal, "surface", t.surface, UI, "cursor bar"),
            ("accent", t.accent, "bg", t.bg, TEXT, "links"),
            ("success", t.success, "bg", t.bg, TEXT, "sync done"),
            ("error", t.error, "bg", t.bg, TEXT, "errors"),
            ("flag", t.flag, "bg", t.bg, UI, "flag"),
            (
                "flag",
                t.flag,
                "surface",
                t.surface,
                UI,
                "flag on the cursor row",
            ),
            (
                "border_focused",
                t.border_focused,
                "bg",
                t.bg,
                UI,
                "focus frame",
            ),
        ] {
            pairs.push((slot, fg, ground_name, ground, need, use_));
        }
        pairs
    }

    #[test]
    fn the_default_theme_keeps_every_cards_pair_at_its_minimum() {
        assert_cards_pairs_hold(&Theme::mailypoppins());
    }

    /// The `abyssal-trench` theme carries the palette of the Rex terminal's
    /// Abyssal Trench theme and of the `abyssal-trench` themes of pi,
    /// superfile and Neovim, so mp reads as one look with them.
    #[test]
    fn the_abyssal_trench_theme_carries_the_rex_palette() {
        assert_eq!(canonical_name("Abyssal Trench"), Some("abyssal-trench"));
        assert!(THEME_NAMES.contains(&"abyssal-trench"));
        let t = Theme::by_name("abyssal-trench").expect("abyssal-trench is a built-in theme");
        let mut failures = Vec::new();
        for (slot, value, expected) in [
            ("bg", t.bg, Color::Rgb(0x06, 0x10, 0x1A)),
            ("text", t.text, Color::Rgb(0xB9, 0xCC, 0xD8)),
            ("text_muted", t.text_muted, Color::Rgb(0x8F, 0xA3, 0xB3)),
            ("text_faint", t.text_faint, Color::Rgb(0x6F, 0x7D, 0x85)),
            ("border", t.border, Color::Rgb(0x2D, 0x38, 0x41)),
            (
                "border_focused",
                t.border_focused,
                Color::Rgb(0x4F, 0xE3, 0xC1),
            ),
            ("panel_bg", t.panel_bg, Color::Rgb(0x0C, 0x1A, 0x28)),
            ("surface", t.surface, Color::Rgb(0x20, 0x30, 0x40)),
            ("signal", t.signal, Color::Rgb(0x4F, 0xE3, 0xC1)),
            ("accent", t.accent, Color::Rgb(0x5B, 0x9B, 0xD5)),
            ("success", t.success, Color::Rgb(0x57, 0xC5, 0x9C)),
            ("warning", t.warning, Color::Rgb(0xD3, 0xB4, 0x66)),
            ("error", t.error, Color::Rgb(0xE0, 0x6C, 0x75)),
            ("ink", t.ink, Color::Rgb(0x06, 0x10, 0x1A)),
        ] {
            if value != expected {
                failures.push(format!(
                    "{slot}: {value:?}, Abyssal Trench has {expected:?}"
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn the_abyssal_trench_theme_keeps_every_cards_pair_at_its_minimum() {
        assert_cards_pairs_hold(
            &Theme::by_name("abyssal-trench").expect("abyssal-trench is a built-in theme"),
        );
    }

    fn assert_cards_pairs_hold(t: &Theme) {
        let mut failures = Vec::new();
        let pairs = cards_pairs(t);
        for (slot, fg, ground_name, ground, need, use_) in &pairs {
            let (a, b) = (
                luminance(*fg).expect("an RGB slot"),
                luminance(*ground).expect("an RGB ground"),
            );
            let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            if ratio < *need {
                failures.push(format!(
                    "{slot} on {ground_name} ({use_}) is {ratio:.2}:1, under {need}:1"
                ));
            }
        }
        assert_eq!(pairs.len(), 11 + 5 + 8, "every pair is checked");
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn unknown_name_returns_none_and_init_warns() {
        assert!(Theme::by_name("solarized-nope").is_none());
        let warning = init("solarized-nope");
        // `init` may have been won by another test already (OnceLock), but
        // by_name-based fallback messaging is deterministic.
        if let Some(msg) = warning {
            assert!(msg.contains("solarized-nope"));
            assert!(msg.contains(DEFAULT_THEME_NAME));
        }
        // Never crashes; active() always yields a theme.
        let _ = active();
    }

    #[test]
    fn every_alias_maps_onto_a_theme_name_with_the_same_theme() {
        for alias in [
            "",
            "default",
            "mailypoppins",
            "mailypoppins-dark",
            "catppuccin",
            "catppuccin-mocha",
            "latte",
            "catppuccin-latte",
            "mailypoppins-light",
            "tokyonight",
            " Tokyo-Night ",
            "terminal",
            "transparent",
            "ansi",
        ] {
            let canonical = canonical_name(alias).unwrap_or_else(|| panic!("{alias:?}"));
            assert!(THEME_NAMES.contains(&canonical), "{alias:?} -> {canonical}");
            assert_eq!(
                Theme::by_name(alias),
                Theme::by_name(canonical),
                "{alias:?}"
            );
        }
        for name in THEME_NAMES {
            assert_eq!(canonical_name(name), Some(*name));
        }
        assert_eq!(canonical_name("solarized-nope"), None);
        assert_eq!(Theme::by_name("solarized-nope"), None);
    }

    #[test]
    fn a_pinned_switch_brings_the_theme_down_to_the_pinned_depth() {
        let _pin = test_theme::PinnedTheme::set(Theme::mailypoppins().at_depth(Depth::Ansi256));
        assert_eq!(switch("tokyonight"), Ok("tokyo-night"));
        assert_eq!(*active(), Theme::tokyo_night().at_depth(Depth::Ansi256));
        let _mono = test_theme::PinnedTheme::set(Theme::mailypoppins().at_depth(Depth::NoColor));
        assert_eq!(switch("tokyo-night"), Ok("tokyo-night"));
        assert_eq!(*active(), Theme::monochrome());
    }

    #[test]
    fn an_unknown_name_switches_nothing() {
        let _pin = test_theme::PinnedTheme::set(Theme::catppuccin_latte());
        let revision = revision();
        let error = switch("solarized-nope").expect_err("an unknown theme");
        assert!(error.contains("solarized-nope"), "{error}");
        assert_eq!(*active(), Theme::catppuccin_latte());
        assert_eq!(super::revision(), revision);
    }

    #[test]
    fn a_pinned_switch_stays_on_its_thread_and_ends_with_the_pin() {
        let global = GLOBAL_REVISION.load(Ordering::Relaxed);
        let index = ACTIVE.load(Ordering::Relaxed);
        {
            let _pin = test_theme::PinnedTheme::set(Theme::catppuccin_latte());
            let revision = revision();
            switch("terminal").expect("a theme");
            assert_eq!(*active(), Theme::terminal());
            assert!(
                super::revision() > revision,
                "the thread sees its own switch"
            );
            std::thread::spawn(|| assert!(test_theme::pinned().is_none()))
                .join()
                .unwrap();
        }
        assert!(
            test_theme::pinned().is_none(),
            "the pin's drop restores no pin"
        );
        assert_eq!(ACTIVE.load(Ordering::Relaxed), index);
        assert_eq!(GLOBAL_REVISION.load(Ordering::Relaxed), global);
    }

    /// `NO_COLOR` wins when it holds anything; an empty one is unset
    /// (no-color.org); only `truecolor` and `24bit` mean RGB, and a missing
    /// `COLORTERM`, as tmux without `Tc` leaves it, means 256 colours.
    #[test]
    fn the_depth_follows_no_color_then_colorterm() {
        use Depth::*;
        let cases = [
            (Some("1"), Some("truecolor"), NoColor),
            (Some("0"), None, NoColor),
            (Some(""), Some("truecolor"), TrueColor),
            (Some(""), None, Ansi256),
            (None, Some("truecolor"), TrueColor),
            (None, Some("24bit"), TrueColor),
            (None, None, Ansi256),
            (None, Some(""), Ansi256),
            (None, Some("yes"), Ansi256),
            (None, Some("256color"), Ansi256),
        ];
        for (no_color, colorterm, want) in cases {
            assert_eq!(
                Depth::detect(no_color, colorterm),
                want,
                "NO_COLOR={no_color:?} COLORTERM={colorterm:?}"
            );
        }
    }

    /// The xterm palette: the cube's six levels 0, 95, 135, 175, 215, 255
    /// and the grey ramp from 8 up in steps of 10.
    #[test]
    fn xterm_rgb_reads_the_cube_and_the_ramp() {
        assert_eq!(xterm_rgb(15), None);
        assert_eq!(xterm_rgb(16), Some((0, 0, 0)));
        assert_eq!(xterm_rgb(21), Some((0, 0, 255)));
        assert_eq!(xterm_rgb(103), Some((135, 135, 175)));
        assert_eq!(xterm_rgb(202), Some((255, 95, 0)));
        assert_eq!(xterm_rgb(231), Some((255, 255, 255)));
        assert_eq!(xterm_rgb(232), Some((8, 8, 8)));
        assert_eq!(xterm_rgb(255), Some((238, 238, 238)));
    }

    #[test]
    fn the_nearest_index_lands_on_the_ramp_and_the_cube_corners() {
        // The grey ramp, exact and between two steps.
        assert_eq!(nearest_xterm_index(8, 8, 8), 232);
        assert_eq!(nearest_xterm_index(128, 128, 128), 244);
        assert_eq!(nearest_xterm_index(130, 129, 127), 244);
        assert_eq!(nearest_xterm_index(238, 238, 238), 255);
        // The cube's corners, black and white among them: the ramp stops
        // short of both.
        for (rgb, want) in [
            ((0, 0, 0), 16),
            ((255, 0, 0), 196),
            ((0, 255, 0), 46),
            ((0, 0, 255), 21),
            ((255, 255, 0), 226),
            ((0, 255, 255), 51),
            ((255, 0, 255), 201),
            ((255, 255, 255), 231),
        ] {
            assert_eq!(nearest_xterm_index(rgb.0, rgb.1, rgb.2), want, "{rgb:?}");
        }
    }

    /// The cards palette's own tones, each worked out by hand against the
    /// cube (per channel) and the ramp (one grey).
    #[test]
    fn the_cards_palette_lands_on_its_worked_indices() {
        for ((r, g, b), want, role) in [
            ((12, 27, 51), 234, "canvas #0C1B33"),
            ((37, 64, 106), 238, "border #25406A"),
            ((125, 139, 163), 103, "faint #7D8BA3"),
            ((23, 74, 104), 23, "cursor #174A68"),
            ((26, 51, 88), 237, "soft #1A3358"),
            ((19, 43, 77), 236, "overlay #132B4D"),
            ((255, 103, 0), 202, "orange #FF6700"),
            ((244, 241, 232), 255, "text #F4F1E8"),
            ((75, 163, 204), 74, "focus #4BA3CC"),
        ] {
            assert_eq!(nearest_xterm_index(r, g, b), want, "{role}");
        }
    }

    /// At 256 colours every slot of every theme is an index or the named
    /// colour it was, and the default theme's slots are their nearest.
    #[test]
    fn at_256_colours_no_slot_is_rgb() {
        for name in THEME_NAMES {
            let t = Theme::by_name(name).unwrap().at_depth(Depth::Ansi256);
            assert_eq!(t.depth, Depth::Ansi256);
            for (slot, colour) in named_slots(&t) {
                assert!(
                    !matches!(colour, Color::Rgb(..)),
                    "{name}.{slot} is still {colour:?}"
                );
            }
        }
        let t = Theme::mailypoppins().at_depth(Depth::Ansi256);
        assert_eq!(t.bg, Color::Indexed(234));
        assert_eq!(t.surface, Color::Indexed(23));
        assert_eq!(t.signal, Color::Indexed(202));
        assert_eq!(t.border_focused, Color::Indexed(74));
        // The terminal theme has nothing to map.
        assert_eq!(
            Theme::terminal().at_depth(Depth::Ansi256),
            Theme {
                depth: Depth::Ansi256,
                ..Theme::terminal()
            }
        );
    }

    /// The card frame would land on 238, two ramp steps above the canvas's
    /// 234: it is raised to the faint tone so it does not vanish.
    #[test]
    fn at_256_colours_the_frame_is_raised_off_the_canvas() {
        let t = Theme::mailypoppins().at_depth(Depth::Ansi256);
        assert_eq!(t.border, Color::Indexed(103));
        assert_eq!(t.border, t.text_faint);
        assert_ne!(t.border, t.bg);
        assert_ne!(t.border, t.border_focused);
    }

    /// True colour leaves a theme exactly as it is.
    #[test]
    fn true_colour_keeps_every_theme() {
        for name in THEME_NAMES {
            let t = Theme::by_name(name).unwrap();
            assert_eq!(t.at_depth(Depth::TrueColor), t, "{name}");
        }
    }

    /// With no colour no slot holds an RGB or an index, the grounds are
    /// the terminal's, and only the two role colours stand anywhere else.
    #[test]
    fn with_no_colour_no_slot_is_rgb_or_indexed() {
        for name in THEME_NAMES {
            let t = Theme::by_name(name).unwrap().at_depth(Depth::NoColor);
            assert_eq!(t, Theme::monochrome(), "{name}");
        }
        let t = Theme::monochrome();
        assert_eq!(t.depth, Depth::NoColor);
        assert_eq!((t.bg, t.panel_bg), (Color::Reset, Color::Reset));
        for (slot, colour) in named_slots(&t) {
            assert!(
                matches!(colour, Color::Reset | MONO_BOLD | MONO_PLAIN),
                "monochrome.{slot} is {colour:?}"
            );
        }
        // The accents and the focus are bold; text, frames and fills plain.
        for colour in [t.accent, t.signal, t.unread, t.border_focused] {
            assert_eq!(colour, MONO_BOLD);
        }
        for colour in [t.text, t.text_faint, t.border, t.surface, t.soft, t.ink] {
            assert_eq!(colour, MONO_PLAIN);
        }
    }

    /// The pass over a drawn frame: an RGB a renderer built becomes its
    /// index at 256 colours; with no colour every colour goes, a fill
    /// turns reversed and an accent bold, and the canvas stays plain.
    #[test]
    fn finish_brings_a_frame_down_to_its_depth() {
        use ratatui::layout::Rect;
        use ratatui::style::Style;
        let area = Rect::new(0, 0, 4, 1);
        let paint = |buffer: &mut Buffer| {
            buffer.set_string(0, 0, "a", Style::default().fg(Color::Rgb(255, 103, 0)));
            buffer.set_string(1, 0, "b", Style::default().fg(MONO_PLAIN).bg(MONO_PLAIN));
            buffer.set_string(2, 0, "c", Style::default().fg(MONO_BOLD));
            buffer.set_string(3, 0, "d", Style::default().fg(MONO_PLAIN).bg(MONO_BOLD));
        };

        let mut buffer = Buffer::empty(area);
        paint(&mut buffer);
        Depth::Ansi256.finish(&mut buffer);
        assert_eq!(buffer[(0, 0)].fg, Color::Indexed(202));

        let mut buffer = Buffer::empty(area);
        paint(&mut buffer);
        let before = buffer.clone();
        Depth::TrueColor.finish(&mut buffer);
        assert_eq!(buffer, before);

        let mut buffer = Buffer::empty(area);
        paint(&mut buffer);
        Depth::NoColor.finish(&mut buffer);
        let modifiers: Vec<Modifier> = (0..4).map(|x| buffer[(x, 0)].modifier).collect();
        assert_eq!(
            modifiers,
            [
                Modifier::empty(),
                Modifier::REVERSED,
                Modifier::BOLD,
                Modifier::REVERSED | Modifier::BOLD,
            ]
        );
        for x in 0..4 {
            assert_eq!(
                (buffer[(x, 0)].fg, buffer[(x, 0)].bg),
                (Color::Reset, Color::Reset)
            );
        }
    }
}
