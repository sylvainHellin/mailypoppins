//! The files the daemon names, opened in the external editor: `config.toml`
//! (the TUI's `sc`) and the daemon's dated log (the TUI's `sf`) (INT-01,
//! INT-02, #0131), and a received message's Markdown rendition (the TUI's
//! `e`, RD-06, PERSO-92), which takes a draft's route: `message_markdown_path`
//! materialises it for the embedded terminal, `message_markdown_open` opens it
//! in the external editor.
//!
//! The paths are the daemon's, never computed here: `config.get` answers the
//! file it reads with its `path` and its `state`, `diagnostic.log_path`
//! answers the log it writes today, and `message.materialise_markdown` writes
//! the rendition (mode 0444, named after the subject) and answers its handle
//! and path. A daemon with no configuration answers `state: "absent"`, which
//! is refused before any editor starts; an `invalid` file opens, since the
//! editor is where it gets fixed. All three hand the path to
//! [`editor::open_on`], so a fixture journals the editor and runs nothing.
//!
//! The rendition's handle is left to expire, as an opened attachment's is
//! (`attachments.rs`): the external route does not wait for the editor, and
//! the editor has read the file long before the daemon's ten minutes end.
//!
//! Since the app does not wait for the editor either, `config_open` keeps
//! `config.toml`'s bytes as they were before the editor started
//! ([`ConfigEdit`]), and the window's focus calls `config_reload_if_changed`,
//! which reloads only when the file no longer holds them (PERSO-325), as
//! `mp config open` and the TUI's `sc` reload once their editor returns.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, State};

use crate::attachments::{MessageSource, OpenedFile};
use crate::commands::{call, with_door};
use crate::configuration::{config_reload_on, ConfigSwap};
use crate::editor::{self, EditorLaunch, Lookup};
use crate::error::{Addressing, GuiError};
use crate::session::{Door, SessionHandle};

/// `config.get` and `diagnostic.log_path` read memory only.
const QUERY_BUDGET: Duration = Duration::from_secs(5);

/// What `config_open` says when the daemon has no configuration.
pub const NO_CONFIG: &str = "There is no config.toml yet; add an account first";

/// A string field of an answer, or a protocol error naming the method.
fn answer_str<'a>(method: &str, answer: &'a Value, key: &str) -> Result<&'a str, GuiError> {
    answer[key]
        .as_str()
        .ok_or_else(|| GuiError::protocol(format!("{method} answered without a `{key}`")))
}

fn fixture_of(door: &Door) -> Option<&crate::fixture::Fixture> {
    match door {
        Door::Fixture(fixture) => Some(fixture.as_ref()),
        Door::Daemon(_) => None,
    }
}

/// `config.toml` as `config_open` last read it, or as the last focus that
/// found it changed read it; empty until the first `config_open`.
#[derive(Clone, Default)]
pub struct ConfigEdit(Arc<Mutex<Option<ConfigCopy>>>);

struct ConfigCopy {
    path: PathBuf,
    bytes: Vec<u8>,
}

impl ConfigEdit {
    fn lock(&self) -> MutexGuard<'_, Option<ConfigCopy>> {
        match self.0.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Keep the file's bytes; a file that cannot be read keeps nothing, so
    /// no focus reloads it.
    fn remember(&self, path: &str) {
        *self.lock() = std::fs::read(path).ok().map(|bytes| ConfigCopy {
            path: PathBuf::from(path),
            bytes,
        });
    }

    /// Whether the file changed since it was last read, keeping its new
    /// bytes, so the next focus compares with them. Nothing kept is no
    /// change; a file that can no longer be read is an error once, then
    /// forgotten.
    fn take_change(&self) -> Result<bool, GuiError> {
        let mut kept = self.lock();
        let Some(copy) = kept.as_mut() else {
            return Ok(false);
        };
        match std::fs::read(&copy.path) {
            Ok(bytes) if bytes == copy.bytes => Ok(false),
            Ok(bytes) => {
                copy.bytes = bytes;
                Ok(true)
            }
            Err(e) => {
                let path = copy.path.display().to_string();
                *kept = None;
                Err(GuiError::not_found(format!("cannot read {path} ({e})")))
            }
        }
    }
}

/// Open the daemon's `config.toml` in the external editor, keeping its bytes
/// in `edit`; `not_found` with [`NO_CONFIG`] when the daemon has none.
pub fn config_open_on(
    door: &Door,
    lookup: &Lookup,
    window: Duration,
    edit: &ConfigEdit,
) -> Result<EditorLaunch, GuiError> {
    let answer = call(
        door,
        "config.get",
        json!({}),
        QUERY_BUDGET,
        Addressing::Resource,
    )?;
    if answer_str("config.get", &answer, "state")? == "absent" {
        return Err(GuiError::not_found(NO_CONFIG));
    }
    let path = answer_str("config.get", &answer, "path")?;
    edit.remember(path);
    editor::open_on(fixture_of(door), lookup, path, window)
}

/// Open the daemon's current log file in the external editor; `not_found`
/// when the daemon has not written it yet.
pub fn log_open_on(
    door: &Door,
    lookup: &Lookup,
    window: Duration,
) -> Result<EditorLaunch, GuiError> {
    let answer = call(
        door,
        "diagnostic.log_path",
        json!({}),
        QUERY_BUDGET,
        Addressing::Resource,
    )?;
    let path = answer_str("diagnostic.log_path", &answer, "path")?;
    if !Path::new(path).is_file() {
        return Err(GuiError::not_found(format!("No log file found at {path}")));
    }
    editor::open_on(fixture_of(door), lookup, path, window)
}

/// What `message_markdown_open` says when the row is gone, the TUI's words.
pub const MESSAGE_GONE: &str = "Open failed: that message is no longer in the store";

/// Write the Markdown rendition of `source` in `account` (mode 0444, named
/// after the subject) and answer its file, for the embedded terminal to open;
/// `not_found` with [`MESSAGE_GONE`] when the store no longer holds a row. A
/// server-only hit's is the daemon's rendering of the server's copy
/// (PERSO-155).
pub fn message_markdown_path_on(
    door: &Door,
    account: &str,
    source: &MessageSource,
) -> Result<OpenedFile, GuiError> {
    match crate::attachments::materialise_within(
        door,
        "message.materialise_markdown",
        source.address(account),
        source.budget(),
    ) {
        Ok(handle) => Ok(OpenedFile {
            name: handle.name,
            path: handle.path,
        }),
        Err(GuiError::NotFound {
            code: Some(-32602), ..
        }) if matches!(source, MessageSource::Row { .. }) => Err(GuiError::not_found(MESSAGE_GONE)),
        Err(e) => Err(e),
    }
}

/// Open the Markdown rendition of `source` in `account` in the external
/// editor (the TUI's `e` on a received message, on the external route);
/// `not_found` with [`MESSAGE_GONE`] when the store no longer holds a row.
pub fn message_markdown_open_on(
    door: &Door,
    lookup: &Lookup,
    account: &str,
    source: &MessageSource,
    window: Duration,
) -> Result<EditorLaunch, GuiError> {
    let file = message_markdown_path_on(door, account, source)?;
    editor::open_on(fixture_of(door), lookup, &file.path, window)
}

/// The editor lookup with the settings file's `editor`, as `editor_open` reads it.
fn lookup_for(settings: &Path) -> Lookup<'static> {
    editor::live_lookup(editor::read_setting_or_none(settings))
}

/// `sc`: `not_found` when there is no `config.toml` yet.
#[tauri::command(rename_all = "snake_case")]
pub async fn config_open(
    app: AppHandle,
    session: State<'_, SessionHandle>,
    edit: State<'_, ConfigEdit>,
) -> Result<EditorLaunch, GuiError> {
    let settings = editor::settings_file(&app)?;
    let edit = edit.inner().clone();
    with_door(&session, move |_, door| {
        config_open_on(door, &lookup_for(&settings), editor::EXIT_WINDOW, &edit)
    })
    .await
}

/// The window's focus: reload `config.toml` as `config_reload` does when it
/// changed since `sc` opened it, `-32007` when it does not load; `None`, with
/// nothing asked of the daemon, when it did not change or was never opened.
#[tauri::command(rename_all = "snake_case")]
pub async fn config_reload_if_changed(
    session: State<'_, SessionHandle>,
    edit: State<'_, ConfigEdit>,
) -> Result<Option<ConfigSwap>, GuiError> {
    let edit = edit.inner().clone();
    if !edit.take_change()? {
        return Ok(None);
    }
    with_door(&session, |_, door| config_reload_on(door))
        .await
        .map(Some)
}

/// `e` on a received message, the embedded route: its Markdown rendition's
/// file, which `terminal_spawn` then opens.
#[tauri::command(rename_all = "snake_case")]
pub async fn message_markdown_path(
    session: State<'_, SessionHandle>,
    account: String,
    source: MessageSource,
) -> Result<OpenedFile, GuiError> {
    with_door(&session, move |_, door| {
        message_markdown_path_on(door, &account, &source)
    })
    .await
}

/// `e` on a received message, the external route: its Markdown rendition in
/// the external editor.
#[tauri::command(rename_all = "snake_case")]
pub async fn message_markdown_open(
    app: AppHandle,
    session: State<'_, SessionHandle>,
    account: String,
    source: MessageSource,
) -> Result<EditorLaunch, GuiError> {
    let settings = editor::settings_file(&app)?;
    with_door(&session, move |_, door| {
        message_markdown_open_on(
            door,
            &lookup_for(&settings),
            &account,
            &source,
            editor::EXIT_WINDOW,
        )
    })
    .await
}

/// `sf`: `not_found` when the daemon's log file does not exist yet.
#[tauri::command(rename_all = "snake_case")]
pub async fn log_open(
    app: AppHandle,
    session: State<'_, SessionHandle>,
) -> Result<EditorLaunch, GuiError> {
    let settings = editor::settings_file(&app)?;
    with_door(&session, move |_, door| {
        log_open_on(door, &lookup_for(&settings), editor::EXIT_WINDOW)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{Fixture, FIXTURE_LOG_LINES};
    use std::sync::Arc;

    fn fixture_door() -> (Door, Arc<Fixture>) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::mem::forget(rx);
        let fixture = Arc::new(Fixture::load(tx).expect("fixture"));
        (Door::Fixture(Arc::clone(&fixture)), fixture)
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn any_file(p: &Path) -> bool {
        p.is_file()
    }

    fn lookup() -> Lookup<'static> {
        Lookup {
            env: &no_env,
            setting: Some("zed --wait".to_string()),
            is_file: &any_file,
            macos: true,
        }
    }

    const WINDOW: Duration = Duration::from_millis(100);

    fn row(row_id: i64) -> MessageSource {
        MessageSource::Row { row_id }
    }

    /// `e` on a server-only hit opens the daemon's rendering of the server's
    /// copy, as on a row, instead of asking for a fetch first (PERSO-155).
    #[test]
    fn message_markdown_path_on_a_server_only_hit_is_the_daemons_rendition() {
        let (door, f) = fixture_door();
        let hit = MessageSource::Hit {
            mailbox: "Archive".to_string(),
            message_id: "<server-only@fixture.example>".to_string(),
        };
        let file = message_markdown_path_on(&door, "work", &hit).expect("written");
        let text = std::fs::read_to_string(&file.path).expect("written by the materialiser");
        assert!(text.contains("A message only the server holds."), "{text}");
        assert!(Path::new(&file.path).starts_with(f.root().join("handles")));
        let gone = MessageSource::Hit {
            mailbox: "Archive".to_string(),
            message_id: "<nowhere@example.com>".to_string(),
        };
        let err = message_markdown_path_on(&door, "work", &gone).expect_err("not on the server");
        assert_ne!(err, GuiError::not_found(MESSAGE_GONE), "{err:?}");
    }

    #[test]
    fn config_open_on_journals_the_editor_on_the_daemons_path() {
        let (door, f) = fixture_door();
        let launch =
            config_open_on(&door, &lookup(), WINDOW, &ConfigEdit::default()).expect("opened");
        assert_eq!(launch.pid, None, "a fixture spawns nothing");
        let path = f.root().join("config.toml");
        let text = std::fs::read_to_string(&path).expect("written at load");
        assert!(text.contains("name = \"work\""), "{text}");
        assert!(text.contains("name = \"home\""), "{text}");
        let opens = f.editor_opens();
        assert_eq!(opens.len(), 1);
        assert_eq!(opens[0].path, path.to_string_lossy());
        assert_eq!(
            opens[0].command.last().map(String::as_str),
            Some(opens[0].path.as_str())
        );
    }

    #[test]
    fn config_open_on_an_absent_configuration_is_not_found_and_opens_nothing() {
        let (door, f) = fixture_door();
        f.set_config_state("absent");
        let err =
            config_open_on(&door, &lookup(), WINDOW, &ConfigEdit::default()).expect_err("absent");
        assert_eq!(err, GuiError::not_found(NO_CONFIG));
        assert!(f.editor_opens().is_empty());
    }

    #[test]
    fn config_open_on_an_invalid_configuration_still_opens_it() {
        let (door, f) = fixture_door();
        f.set_config_state("invalid");
        config_open_on(&door, &lookup(), WINDOW, &ConfigEdit::default()).expect("opened");
        assert_eq!(f.editor_opens().len(), 1);
    }

    /// The focus after `sc` finds a change once per edit: never before the
    /// file was opened, not while it holds the bytes `sc` read, once after a
    /// save, and not again until the next save (PERSO-325).
    #[test]
    fn a_focus_after_config_open_finds_each_saved_edit_once() {
        let (door, f) = fixture_door();
        let edit = ConfigEdit::default();
        let path = f.root().join("config.toml");
        let save = |extra: &str| {
            let text = std::fs::read_to_string(&path).expect("config.toml");
            std::fs::write(&path, format!("{text}{extra}")).expect("saved");
        };
        save("# before sc\n");
        assert_eq!(edit.take_change(), Ok(false), "never opened");
        config_open_on(&door, &lookup(), WINDOW, &edit).expect("opened");
        assert_eq!(edit.take_change(), Ok(false), "unchanged");
        save("# first save\n");
        assert_eq!(edit.take_change(), Ok(true));
        assert_eq!(edit.take_change(), Ok(false), "the same save again");
        save("# second save\n");
        assert_eq!(edit.take_change(), Ok(true));
        std::fs::remove_file(&path).expect("removed");
        assert!(matches!(edit.take_change(), Err(GuiError::NotFound { .. })));
        assert_eq!(edit.take_change(), Ok(false), "forgotten after the error");
    }

    #[test]
    fn log_open_on_journals_the_editor_on_the_dated_log() {
        let (door, f) = fixture_door();
        let launch = log_open_on(&door, &lookup(), WINDOW).expect("opened");
        assert_eq!(launch.pid, None);
        let path = f.root().join("logs").join("mailypoppins-2026-09-30.log");
        let text = std::fs::read_to_string(&path).expect("written at load");
        assert_eq!(text.lines().count(), FIXTURE_LOG_LINES);
        let opens = f.editor_opens();
        assert_eq!(opens.len(), 1);
        assert_eq!(opens[0].path, path.to_string_lossy());
        assert_eq!(
            opens[0].command.last().map(String::as_str),
            Some(opens[0].path.as_str())
        );
    }

    #[test]
    fn message_markdown_open_on_journals_the_editor_on_the_daemons_rendition() {
        let (door, f) = fixture_door();
        let launch =
            message_markdown_open_on(&door, &lookup(), "work", &row(1001), WINDOW).expect("opened");
        assert_eq!(launch.pid, None, "a fixture spawns nothing");
        let opens = f.editor_opens();
        assert_eq!(opens.len(), 1);
        let path = Path::new(&opens[0].path);
        assert!(path.starts_with(f.root().join("handles")), "{path:?}");
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("quarterly-ledger-review.md")
        );
        let text = std::fs::read_to_string(path).expect("written by the materialiser");
        assert!(
            text.starts_with("---\nsubject: \"Quarterly ledger review\""),
            "{text}"
        );
        assert!(text.contains("the quarterly ledger is attached"), "{text}");
        assert_eq!(
            opens[0].command.last().map(String::as_str),
            Some(opens[0].path.as_str())
        );
    }

    #[test]
    fn message_markdown_path_on_answers_the_read_only_rendition_and_opens_nothing() {
        let (door, f) = fixture_door();
        let file = message_markdown_path_on(&door, "work", &row(1001)).expect("written");
        assert_eq!(file.name, "quarterly-ledger-review.md");
        let path = Path::new(&file.path);
        assert!(path.starts_with(f.root().join("handles")), "{path:?}");
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("quarterly-ledger-review.md")
        );
        let text = std::fs::read_to_string(path).expect("written by the materialiser");
        assert!(text.contains("the quarterly ledger is attached"), "{text}");
        assert!(
            f.editor_opens().is_empty(),
            "the embedded route's terminal_spawn opens it, not this command"
        );
        let err = message_markdown_path_on(&door, "work", &row(999_999)).expect_err("gone");
        assert_eq!(err, GuiError::not_found(MESSAGE_GONE));
    }

    #[test]
    fn message_markdown_open_on_a_row_the_store_lost_is_not_found_and_opens_nothing() {
        let (door, f) = fixture_door();
        let err = message_markdown_open_on(&door, &lookup(), "work", &row(999_999), WINDOW)
            .expect_err("gone");
        assert_eq!(err, GuiError::not_found(MESSAGE_GONE));
        assert!(f.editor_opens().is_empty());
    }

    fn ghostty_and_nvim(p: &Path) -> bool {
        p == Path::new("/Applications/Ghostty.app/Contents/MacOS/ghostty")
            || p == Path::new("/opt/homebrew/bin/nvim")
    }

    #[test]
    fn a_terminal_editor_setting_opens_both_files_in_a_terminal() {
        let (door, f) = fixture_door();
        let nvim = Lookup {
            env: &no_env,
            setting: Some("nvim".to_string()),
            is_file: &ghostty_and_nvim,
            macos: true,
        };
        let launch =
            config_open_on(&door, &nvim, WINDOW, &ConfigEdit::default()).expect("config opened");
        assert_eq!(launch.source, editor::EditorSource::Setting);
        log_open_on(&door, &nvim, WINDOW).expect("log opened");
        let opens = f.editor_opens();
        assert_eq!(opens.len(), 2);
        for open in opens {
            assert_eq!(
                open.command,
                [
                    "open",
                    "-na",
                    "/Applications/Ghostty.app",
                    "--args",
                    "-e",
                    "/opt/homebrew/bin/nvim",
                    open.path.as_str(),
                ]
            );
        }
    }

    #[test]
    fn log_open_on_a_missing_log_is_not_found_and_opens_nothing() {
        let (door, f) = fixture_door();
        let path = f.root().join("logs").join("mailypoppins-2026-09-30.log");
        std::fs::remove_file(&path).expect("removed");
        let err = log_open_on(&door, &lookup(), WINDOW).expect_err("missing");
        assert_eq!(
            err,
            GuiError::not_found(format!("No log file found at {}", path.display()))
        );
        assert!(f.editor_opens().is_empty());
    }
}
