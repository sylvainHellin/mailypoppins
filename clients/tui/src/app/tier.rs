//! The width tiers of the screen (PERSO-429): the one place that says how
//! many cards a terminal of a given width holds, so the layout and the keys
//! that move between cards cannot disagree about it.

/// How many cards the Mail view shows side by side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// One card at a time, the focused one, across the whole width: the
    /// list by default, the reader zoomed in when it takes the focus.
    Narrow,
    /// The list beside the reader, the sidebar folded away.
    Medium,
    /// The sidebar, the list and the reader in three columns.
    Wide,
}

/// The fewest columns of the medium tier: the list beside a reader wide
/// enough to read in.
pub const MEDIUM_MIN_WIDTH: u16 = 100;

/// The fewest columns of the wide tier: the sidebar, the list and an
/// 80-cell reader side by side.
pub const WIDE_MIN_WIDTH: u16 = 150;

/// The tier of a terminal `width` columns wide.
pub fn width_tier(width: u16) -> Tier {
    if width >= WIDE_MIN_WIDTH {
        Tier::Wide
    } else if width >= MEDIUM_MIN_WIDTH {
        Tier::Medium
    } else {
        Tier::Narrow
    }
}
