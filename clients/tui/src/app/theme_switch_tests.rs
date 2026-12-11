//! [`App::switch_theme`]: the palette's theme rows switch the theme and save
//! it to config.toml, and a save that fails still switches (PERSO-440).

use std::path::Path;

use super::{App, StatusLevel};
use crate::theme::{self, test_theme::PinnedTheme, Theme};

/// A test app whose theme saves to `file`, under a theme pinned on this
/// thread so the switch moves nothing process-wide.
fn app_saving_to(file: &Path) -> (App, PinnedTheme) {
    let pin = PinnedTheme::set(Theme::mailypoppins());
    let mut app = App::default_for_tests();
    app.theme_file = Some(file.to_path_buf());
    (app, pin)
}

#[test]
fn a_switch_saves_the_theme_to_config_toml() {
    let home = tempfile::tempdir().unwrap();
    let _home = mp_core::config::test_env::ConfigDirOverride::new(home.path());
    let path = mp_core::config::config_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "# my settings\ntheme = \"terminal\" # for now\n\n[[accounts]]\nname = \"work\"\nemail = \"w@example.com\"\n",
    )
    .unwrap();
    let (mut app, _pin) = app_saving_to(&path);

    app.switch_theme("tokyo-night");

    assert_eq!(*theme::active(), Theme::tokyo_night());
    assert_eq!(app.theme_name, "tokyo-night");
    assert_eq!(
        app.status_message.as_deref(),
        Some("Theme tokyo-night, saved to config.toml")
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# my settings\ntheme = \"tokyo-night\" # for now\n\n[[accounts]]\nname = \"work\"\nemail = \"w@example.com\"\n"
    );
    assert_eq!(
        mp_core::config::load_global_config().unwrap().theme,
        "tokyo-night",
        "the next start reads it"
    );
}

/// The TUI as it starts, `App::new` reading the config dir, saves the theme
/// picked in the palette to that dir's config.toml: the save path is wired
/// in production, not only by a test that sets it.
#[test]
fn the_started_tui_saves_a_theme_picked_in_the_palette() {
    use crossterm::event::{KeyCode, KeyEvent};

    let home = tempfile::tempdir().unwrap();
    let _home = mp_core::config::test_env::ConfigDirOverride::new(home.path());
    let path = mp_core::config::config_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // The default theme, so `App::new`'s process-wide `theme::init` moves
    // nothing another test draws with.
    let before = "# my settings\ntheme = \"mailypoppins\" # for now\nnotifications = false\n\n[[accounts]]\nname = \"work\"\nemail = \"w@example.com\"\n";
    std::fs::write(&path, before).unwrap();
    let _pin = PinnedTheme::set(Theme::mailypoppins());
    let mut app = App::new();

    app.handle_key(KeyEvent::from(KeyCode::Char(':')));
    for c in "tokyo".chars() {
        app.handle_key(KeyEvent::from(KeyCode::Char(c)));
    }
    app.handle_key(KeyEvent::from(KeyCode::Enter));

    assert_eq!(*theme::active(), Theme::tokyo_night());
    assert_eq!(
        app.status_message.as_deref(),
        Some("Theme tokyo-night, saved to config.toml")
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        before.replace("\"mailypoppins\"", "\"tokyo-night\""),
        "the theme changed, the comments and the other keys stayed"
    );
}

/// The warning the last status pushed, if it was one.
fn last_warning(app: &App) -> Option<&str> {
    app.status_log
        .back()
        .filter(|entry| entry.level == StatusLevel::Warning)
        .map(|entry| entry.message.as_str())
}

#[test]
fn a_save_that_fails_still_switches_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("config.toml");
    let (mut app, _pin) = app_saving_to(&missing);

    app.switch_theme("catppuccin-latte");

    assert_eq!(*theme::active(), Theme::catppuccin_latte());
    assert_eq!(app.theme_name, "catppuccin-latte");
    let warning = last_warning(&app).expect("a warning in the activity log");
    assert!(
        warning.starts_with("Theme catppuccin-latte for this session, not saved: "),
        "{warning}"
    );
    assert!(warning.contains("mp config init"), "{warning}");
    assert_eq!(app.status_message.as_deref(), Some(warning));
    assert!(!missing.exists());
}

#[cfg(unix)]
#[test]
fn a_read_only_config_directory_still_switches_and_says_why() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "theme = \"terminal\"\n").unwrap();
    // The lock file first, so the save gets as far as its rename.
    drop(mp_core::config::ConfigFileLock::acquire(dir.path()).unwrap());
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let writable = std::fs::File::create(dir.path().join("probe")).is_ok();
    let (mut app, _pin) = app_saving_to(&path);

    app.switch_theme("tokyo-night");

    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(*theme::active(), Theme::tokyo_night());
    if writable {
        // Root ignores the mode bits: nothing to check beyond the switch.
        return;
    }
    let warning = last_warning(&app).expect("a warning in the activity log");
    assert!(
        warning.starts_with("Theme tokyo-night for this session, not saved: "),
        "{warning}"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "theme = \"terminal\"\n"
    );
}

#[test]
fn a_test_app_switches_and_writes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let _home = mp_core::config::test_env::ConfigDirOverride::new(home.path());
    let _pin = PinnedTheme::set(Theme::mailypoppins());
    let mut app = App::default_for_tests();
    assert_eq!(app.theme_file, None);

    app.switch_theme("terminal");

    assert_eq!(*theme::active(), Theme::terminal());
    assert_eq!(app.status_message.as_deref(), Some("Theme terminal"));
    assert_eq!(
        std::fs::read_dir(home.path()).unwrap().count(),
        0,
        "no config.toml or lock file is written"
    );
}

#[test]
fn an_unknown_theme_warns_and_switches_nothing() {
    let _pin = PinnedTheme::set(Theme::mailypoppins());
    let mut app = App::default_for_tests();
    let before = app.theme_name;

    app.switch_theme("solarized-nope");

    assert_eq!(*theme::active(), Theme::mailypoppins());
    assert_eq!(app.theme_name, before);
    assert!(last_warning(&app).is_some_and(|w| w.contains("solarized-nope")));
}
