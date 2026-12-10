//! The mailypoppins desktop client's Rust layer (#0129).
//!
//! A third daemon client beside the CLI and the TUI: it links the client
//! crates only (`mp-client`, `mp-protocol`, `mp-core`), never the root
//! `mailypoppins` crate, and never falls back to the store when the daemon is
//! away. See `clients/desktop/docs/rust-layer.md` for the command surface.
//!
//! - [`paths`]: the data, runtime and log locations, as the binary derives them.
//! - [`connector`]: reaching the daemon, starting it on demand, typed failure.
//! - [`session`]: the one session, the ordered event pump, re-bootstrap.
//! - [`commands`]: the narrow Tauri commands.
//! - [`editor`]: the external editor a draft is opened in.
//! - [`settings`]: `desktop.json`, the desktop's own settings.
//! - [`attachments`]: attachments, a draft's list, the browser rendition.
//! - [`calendar`]: the agenda and an entry's `invite.ics` in the editor.
//! - [`daemon_files`]: `config.toml` and the daemon log in the editor.
//! - [`configuration`]: the Settings view's `config.get`, reload and passwords.
//! - [`reader`]: the `mpmsg` scheme serving `message.html`, and `draft.html`.
//! - [`navigation`]: the webview's navigation allowlist and intercept log.
//! - [`fixture`]: the daemon stand-in behind `MP_DESKTOP_FIXTURE=1`.
//! - [`menu`]: the native macOS menus, forwarded to the frontend's actions.
//! - [`terminal`]: the embedded terminal editor's PTY sessions.
//! - [`updates`]: the app's own updates from GitHub Releases.
//! - [`reminders`]: the calendar reminders' system notifications and calls.
//! - [`notes`]: the notes on mail, one `note.*` call per command.
//! - [`agent`] and [`handoff`]: the coding agent the notes are handed to.

pub mod agent;
pub mod attachments;
pub mod calendar;
pub mod chrome;
pub mod commands;
pub mod configuration;
pub mod connector;
pub mod contacts;
pub mod daemon_files;
#[cfg(feature = "e2e")]
mod e2e;
pub mod editor;
pub mod error;
pub mod fixture;
pub mod handoff;
pub mod logging;
pub mod menu;
pub mod navigation;
pub mod new_mail;
pub mod notes;
pub mod paths;
pub mod reader;
pub mod reminders;
pub mod senders;
pub mod session;
pub mod settings;
pub mod signatures;
pub mod terminal;
pub mod updates;

#[cfg(test)]
mod ts_bindings;

// The `e2e` feature's WebDriver server lets any local process drive the
// window over HTTP, so it exists in the end-to-end tests' debug build only
// (scripts/e2e.ts, PERSO-271); scripts/check-bundle.ts is the backstop that
// fails `pnpm bundle` on an app carrying it.
#[cfg(all(feature = "e2e", not(debug_assertions)))]
compile_error!(
    "the `e2e` feature embeds a WebDriver server and is for the end-to-end tests' debug build only, never a release build"
);

use tauri::webview::NewWindowResponse;
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};

use crate::navigation::{intercepted, navigation_allowed, InterceptLog};
use crate::session::{GuiEvent, InterceptSource, SessionHandle};
use crate::terminal::Terminals;

/// `MP_DESKTOP_FIXTURE=1` or `--fixture`: serve the fixtures, no daemon.
pub const FIXTURE_ENV: &str = "MP_DESKTOP_FIXTURE";

/// `MP_DESKTOP_WINDOW_SIZE=WxH`: the initial window size in logical pixels,
/// so a fixture run can open straight into the medium or narrow layout.
pub const WINDOW_SIZE_ENV: &str = "MP_DESKTOP_WINDOW_SIZE";
const DEFAULT_WINDOW_SIZE: (f64, f64) = (1400.0, 900.0);

/// `"950x800"` to `(950.0, 800.0)`; anything else is `None`.
fn parse_window_size(v: &str) -> Option<(f64, f64)> {
    let (w, h) = v.trim().split_once(['x', 'X'])?;
    let (w, h): (f64, f64) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h))
}

fn window_size() -> (f64, f64) {
    std::env::var(WINDOW_SIZE_ENV)
        .ok()
        .and_then(|v| parse_window_size(&v))
        .unwrap_or(DEFAULT_WINDOW_SIZE)
}

/// How long the scheme handler waits for a session still connecting.
const READER_CONNECT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

pub(crate) fn fixture_requested() -> bool {
    let env = std::env::var(FIXTURE_ENV)
        .map(|v| !matches!(v.trim(), "" | "0" | "false" | "no"))
        .unwrap_or(false);
    env || std::env::args().any(|a| a == "--fixture")
}

/// Let a held key repeat in the webview (#0137): macOS's press-and-hold
/// accent popup (`ApplePressAndHoldEnabled`, on by default) swallows key
/// repeat for every key in a WKWebView, so a held `j` moved once. The value
/// goes into the registration domain, the last place `NSUserDefaults` looks,
/// so a user's own `defaults write dev.mailypoppins.desktop
/// ApplePressAndHoldEnabled -bool true` (or the global domain's value) still
/// wins. Before the window exists, so its first key reads it.
#[cfg(target_os = "macos")]
fn key_repeat() {
    use objc2_foundation::{ns_string, NSDictionary, NSNumber, NSObject, NSUserDefaults};
    let off = NSNumber::new_bool(false);
    let value: &NSObject = &off;
    let defaults =
        NSDictionary::from_slices(&[ns_string!("ApplePressAndHoldEnabled")], &[&**value]);
    // SAFETY: the dictionary maps an NSString to an NSNumber, a property-list
    // value, which is what `registerDefaults:` takes.
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };
}

#[cfg(not(target_os = "macos"))]
fn key_repeat() {}

/// A refused URL: log it, and tell the frontend.
fn refuse(app: &tauri::AppHandle, url: &tauri::Url, source: InterceptSource) {
    let entry = intercepted(&app.state::<InterceptLog>(), url, source);
    app.state::<SessionHandle>()
        .emit(GuiEvent::LinkIntercepted { url: entry });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // The `--profile` launch argument (PERSO-176) picks the data and config
    // roots, so it is settled before anything resolves a path, and before any
    // thread, since it exports MAILYPOPPINS_PROFILE for the daemon, the editor
    // and every `mp` this app spawns.
    let profile = mp_core::profile::flag_in_args(std::env::args().skip(1))
        .and_then(|flag| mp_core::profile::apply(flag.as_deref()))
        .unwrap_or_else(|e| {
            eprintln!("mp-desktop: {e}");
            std::process::exit(2)
        });
    let paths = paths::Paths::resolve();
    logging::init(&paths);
    let fixture = fixture_requested();
    let data_dir = paths.data_dir.display().to_string();
    key_repeat();
    let session = SessionHandle::new(fixture);
    let setup_session = session.clone();

    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        // Driven from Rust only (src/updates.rs); the webview has no
        // `updater:*` permission.
        .plugin(tauri_plugin_updater::Builder::new().build())
        // Driven from Rust only (src/reminders.rs); the webview has no
        // `notification:*` permission.
        .plugin(tauri_plugin_notification::init());
    // The end-to-end tests' WebDriver server, on the fixtures only, so even
    // a test build never opens a real mailbox to it (src/e2e.rs).
    #[cfg(feature = "e2e")]
    let builder = e2e::builder(builder, fixture);
    let result = builder
        .manage(session)
        .manage(updates::Updates::default())
        .manage(daemon_files::ConfigEdit::default())
        .menu(menu::build)
        .on_menu_event(|app, event| menu::on_event(app, event.id().as_ref()))
        .manage(InterceptLog::default())
        .manage(Terminals::default())
        // Destroyed, not CloseRequested: a close the webview listens for is
        // prevented and decided there, and the user may choose to stay.
        // Resized follows leaving full screen, which may show the traffic
        // lights again (chrome.rs).
        .on_window_event(|window, event| match event {
            WindowEvent::Destroyed => window.state::<Terminals>().kill_all(),
            WindowEvent::Resized(_) if window.label() == "main" => {
                chrome::hide_traffic_lights(window)
            }
            _ => {}
        })
        .register_asynchronous_uri_scheme_protocol("mpmsg", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let method = request.method().as_str().to_string();
            let path = request.uri().path().to_string();
            tauri::async_runtime::spawn_blocking(move || {
                let door = app.state::<SessionHandle>().door(READER_CONNECT_WAIT);
                let response = reader::respond(&method, &path, door);
                // WebKit stops a request on the main thread (its frame went
                // away or reloaded), and wry checks the request, then calls
                // into it, on the thread that responds: off the main thread a
                // stop can land between the two and WebKit throws
                // (PERSO-367, tauri-apps/wry#1822). On the main thread the
                // answer runs before or after a stop, never inside the gap.
                if let Err(e) = app.run_on_main_thread(move || responder.respond(response)) {
                    tracing::warn!("[reader] the answer to {path} was dropped: {e}");
                }
            });
        })
        .setup(move |app| {
            #[cfg(feature = "e2e")]
            e2e::setup(app, fixture);
            // Logged here, the first point the bundle's version is known: the
            // crate's own `CARGO_PKG_VERSION` stays `0.1.0` whatever `mp`
            // release the bundle carries (`commands::bundle_version`).
            let version = commands::bundle_version(app.package_info());
            tracing::info!(
                "[app] mp-desktop {version} starting{}; data dir {data_dir}",
                if fixture { " in fixture mode" } else { "" },
            );
            connector::set_app_version(version);
            // Before the first connect, which may meet the daemon an update
            // left behind and restart it quietly (#0139, stage 2).
            if let Some(file) = updates::record_file(app.handle()) {
                connector::set_update_record(file);
            }
            // Before the session starts, so the first reminder or new mail it
            // hears is notified and a click on it is reported
            // (src/reminders.rs, src/new_mail.rs).
            reminders::install(app.handle());
            let notify_app = app.handle().clone();
            let notify_session = setup_session.clone();
            setup_session.observe(Box::new(move |event| {
                let connection = notify_session.connection();
                reminders::on_event(&notify_app, connection, event);
                new_mail::on_event(&notify_app, connection, event);
            }));
            setup_session.start();
            reminders::notify_waiting(app.handle(), setup_session.clone());
            let dev_origin = if cfg!(debug_assertions) {
                app.config().build.dev_url.clone()
            } else {
                None
            };
            let (width, height) = window_size();
            let nav_app = app.handle().clone();
            let win_app = app.handle().clone();
            // No title bar and no traffic lights on macOS (PERSO-97), with
            // the system's rounded corners: an overlay title bar with no
            // title keeps the window titled, and chrome.rs hides its buttons
            // (chrome.rs has the why).
            let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::default())
                .title(mp_core::profile::window_title(profile.as_deref()))
                .inner_size(width, height)
                .min_inner_size(480.0, 400.0)
                .on_navigation(move |url| {
                    let allowed = navigation_allowed(url, dev_origin.as_ref());
                    if !allowed {
                        refuse(&nav_app, url, InterceptSource::Navigation);
                    }
                    allowed
                })
                .on_new_window(move |url, _features| {
                    refuse(&win_app, &url, InterceptSource::NewWindow);
                    NewWindowResponse::Deny
                });
            #[cfg(target_os = "macos")]
            let builder = builder
                .title_bar_style(tauri::TitleBarStyle::Overlay)
                .hidden_title(true);
            #[cfg(feature = "e2e")]
            let builder = e2e::window(builder, fixture);
            let window = builder.build()?;
            #[cfg(feature = "e2e")]
            e2e::out_of_sight(&window, fixture);
            chrome::hide_traffic_lights(&window.as_ref().window());
            updates::spawn_startup_check(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::subscribe_events,
            commands::connection_status,
            commands::retry_connect,
            commands::bootstrap,
            commands::list_accounts,
            commands::list_mailboxes,
            commands::list_messages,
            commands::message_thread,
            commands::message_text,
            commands::message_html_meta,
            commands::search_local,
            commands::search_query,
            commands::search_server_start,
            commands::search_server_cancel,
            commands::operation_cancel,
            commands::message_archive,
            commands::message_delete,
            commands::message_move,
            commands::message_set_flag,
            commands::message_set_read,
            commands::draft_discard,
            commands::draft_create,
            commands::draft_reply,
            commands::draft_forward,
            commands::draft_from_message,
            commands::draft_path,
            commands::draft_approve,
            commands::draft_demote,
            commands::draft_validate,
            commands::draft_preview,
            commands::draft_set_recipients,
            commands::draft_resolve,
            commands::signature_list,
            signatures::signature_read,
            signatures::signature_create,
            signatures::signature_rename,
            signatures::signature_delete,
            signatures::signature_set_default,
            senders::sender_block,
            senders::sender_unblock,
            senders::sender_list,
            notes::note_presets,
            notes::note_list,
            notes::note_get,
            notes::note_set,
            notes::note_set_many,
            notes::note_clear,
            notes::note_clear_done,
            notes::note_export,
            notes::note_handoff,
            handoff::agent_settings,
            handoff::agent_spawn,
            handoff::agent_paseo,
            handoff::agent_send,
            editor::editor_open,
            editor::editor_setting_get,
            editor::editor_setting_set,
            settings::setting_get,
            settings::setting_set,
            commands::send_hold_status,
            commands::send_cancel_hold,
            commands::send_draft,
            commands::send_approved,
            commands::outbox_list,
            commands::outbox_retry,
            commands::outbox_discard,
            commands::message_fetch,
            attachments::attachment_open,
            attachments::attachment_save,
            attachments::message_export,
            attachments::message_attachments,
            attachments::html_open,
            attachments::hit_html_open,
            attachments::draft_html_open,
            attachments::draft_attachments,
            attachments::draft_attach,
            attachments::draft_attachment_remove,
            attachments::draft_attachment_open,
            calendar::calendar_list,
            calendar::calendar_set_visibility,
            calendar::calendar_view,
            calendar::event_create,
            calendar::calendar_freebusy,
            calendar::event_update,
            calendar::event_cancel,
            calendar::event_delete,
            calendar::event_get,
            calendar::event_respond,
            calendar::invite_source_open,
            calendar::invite_get,
            calendar::invite_refusal,
            calendar::send_invite,
            reminders::calendar_reminders,
            reminders::reminder_dismiss,
            reminders::reminder_snooze,
            reminders::reminder_notify_test,
            contacts::contact_search,
            contacts::contact_rebuild,
            contacts::contact_vcard_draft,
            daemon_files::config_open,
            daemon_files::config_reload_if_changed,
            daemon_files::log_open,
            daemon_files::message_markdown_open,
            daemon_files::message_markdown_path,
            configuration::config_get,
            configuration::account_credentials,
            configuration::config_reload,
            configuration::config_set_password,
            configuration::config_init,
            configuration::config_add_account,
            configuration::config_oauth2_login,
            configuration::config_probe,
            commands::sync_trigger,
            commands::restart_daemon,
            commands::intercepted_urls,
            commands::open_external,
            commands::version_info,
            commands::fixture_simulate,
            updates::update_check,
            updates::update_status,
            updates::update_skip,
            updates::update_install,
            updates::update_restart,
            terminal::terminal_spawn,
            terminal::terminal_write,
            terminal::terminal_resize,
            terminal::terminal_kill,
        ])
        .build(tauri::generate_context!());
    match result {
        Ok(app) => app.run(|app, event| {
            if let RunEvent::Exit = event {
                app.state::<Terminals>().kill_all();
            }
        }),
        Err(e) => {
            tracing::error!("[app] the application failed: {e}");
            eprintln!("mp-desktop: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_window_size;

    /// The registration domain is this process's alone and never stored, so
    /// the test changes nothing outside it; it reads that domain, since a
    /// user's own value elsewhere rightly wins over it.
    #[cfg(target_os = "macos")]
    #[test]
    fn press_and_hold_is_registered_off() {
        use objc2_foundation::{ns_string, NSNumber, NSRegistrationDomain, NSUserDefaults};
        super::key_repeat();
        // SAFETY: an extern static Foundation defines.
        let domain = unsafe { NSRegistrationDomain };
        let registered = NSUserDefaults::standardUserDefaults().volatileDomainForName(domain);
        let value = registered
            .objectForKey(ns_string!("ApplePressAndHoldEnabled"))
            .expect("registered")
            .downcast::<NSNumber>()
            .expect("a number");
        assert!(!value.as_bool());
    }

    #[test]
    fn a_window_size_parses_as_width_x_height() {
        assert_eq!(parse_window_size("950x800"), Some((950.0, 800.0)));
        assert_eq!(parse_window_size(" 600 X 820 "), Some((600.0, 820.0)));
        assert_eq!(parse_window_size("600"), None);
        assert_eq!(parse_window_size("0x800"), None);
        assert_eq!(parse_window_size("wide"), None);
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Mutex, MutexGuard};

    static ENV: Mutex<()> = Mutex::new(());
    static SCRATCH: AtomicU32 = AtomicU32::new(0);

    /// Serialises the tests that touch the process environment.
    pub fn env_lock() -> MutexGuard<'static, ()> {
        match ENV.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// One variable of the process environment, set or cleared for the life
    /// of the guard, which puts back what was there; a test holds
    /// [`env_lock`] around it.
    pub struct EnvVar {
        name: &'static str,
        previous: Option<std::ffi::OsString>,
    }

    impl EnvVar {
        pub fn set(name: &'static str, value: Option<&str>) -> EnvVar {
            let previous = std::env::var_os(name);
            match value {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
            EnvVar { name, previous }
        }
    }

    impl Drop for EnvVar {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(v) => std::env::set_var(self.name, v),
                None => std::env::remove_var(self.name),
            }
        }
    }

    /// A fresh directory under the temp dir, unique to this process and call.
    pub fn scratch_dir(tag: &str) -> PathBuf {
        let n = SCRATCH.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("mp-desktop-test-{}-{tag}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }
}
