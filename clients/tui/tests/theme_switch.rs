//! The process-wide theme switch, unpinned (PERSO-440).
//!
//! Every unit test that switches holds a test pin, so none of them reaches
//! the process-wide table a real session draws from. This binary has one
//! test and so the statics to itself: it sets a depth, initialises, switches
//! and reads back what every view's `theme::active()` call gets.

use mp_tui::theme::{self, Depth, Theme};

#[test]
fn a_switch_moves_the_process_wide_theme_at_the_detected_depth() {
    theme::set_depth(Depth::Ansi256);
    assert_eq!(theme::init("mailypoppins"), None);
    assert_eq!(
        *theme::active(),
        Theme::mailypoppins().at_depth(Depth::Ansi256)
    );
    assert_eq!(theme::active_name(), "mailypoppins");
    let before = theme::revision();

    assert_eq!(theme::switch("tokyonight"), Ok("tokyo-night"));
    assert_eq!(
        *theme::active(),
        Theme::tokyo_night().at_depth(Depth::Ansi256)
    );
    assert_eq!(theme::active_name(), "tokyo-night");
    assert!(
        theme::revision() > before,
        "a cache keyed on the revision refills"
    );

    // A later init (a second App in the process) keeps the switched theme.
    assert_eq!(theme::init("catppuccin-latte"), None);
    assert_eq!(theme::active_name(), "tokyo-night");

    let before = theme::revision();
    assert!(theme::switch("solarized-nope").is_err());
    assert_eq!(theme::active_name(), "tokyo-night");
    assert_eq!(theme::revision(), before);
}
