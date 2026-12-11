//! The one key of `config.toml` a client writes: the TUI's `theme`, picked
//! from its command palette (PERSO-440).
//!
//! The file is the user's, so the edit is a splice into its text rather than
//! a re-serialisation: `toml_edit::DocumentMut`'s `Display` writes LF into a
//! CRLF file, regroups interleaved dotted keys and drops the comment on an
//! assigned key's line, and the `toml` round trip drops every comment.

use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use toml_edit::{ImDocument, Item, Table, Value};

/// The lock file's name, beside `config.toml` in the config directory.
pub const CONFIG_LOCK_FILE: &str = "config.toml.lock";

/// How long [`save_theme`] waits for a write of the daemon's to finish.
const SAVE_BUDGET: Duration = Duration::from_millis(500);

/// An exclusive advisory lock (`flock`) on [`CONFIG_LOCK_FILE`], held by
/// every program that rewrites `config.toml` from its own read of it: the
/// daemon's `config.init` and `config.add_account`, and the TUI's theme
/// switch. Each reads the file and writes it back inside the lock, so
/// neither puts back what the other just wrote. The user's editor takes no
/// lock. The file is created on first use and never removed; dropping the
/// value releases the lock.
pub struct ConfigFileLock {
    _file: std::fs::File,
}

impl ConfigFileLock {
    /// The lock of the config directory `dir`, waited for as long as it
    /// takes.
    pub fn acquire(dir: &Path) -> Result<Self> {
        let file = Self::open(dir)?;
        file.lock()
            .map_err(|e| anyhow!("locking {}: {e}", dir.join(CONFIG_LOCK_FILE).display()))?;
        Ok(Self { _file: file })
    }

    /// The lock of the config directory `dir`, waited for at most `budget`.
    pub fn acquire_within(dir: &Path, budget: Duration) -> Result<Self> {
        let file = Self::open(dir)?;
        let deadline = std::time::Instant::now() + budget;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    bail!("config.toml is being written by another process")
                }
                Err(std::fs::TryLockError::Error(e)) => {
                    bail!("locking {}: {e}", dir.join(CONFIG_LOCK_FILE).display())
                }
            }
        }
    }

    fn open(dir: &Path) -> Result<std::fs::File> {
        let path = dir.join(CONFIG_LOCK_FILE);
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| anyhow!("opening {}: {e}", path.display()))
    }
}

/// Set the root `theme` of the config.toml at `path` to `name`, with every
/// other byte of the file kept ([`with_theme`]).
///
/// The file is read and replaced under the [`ConfigFileLock`] of its
/// directory, waited for at most half a second. A symlinked config.toml has
/// its target replaced, so a stowed file stays linked; the replacement is a
/// temp sibling renamed over it, which keeps the mode bits and never leaves a
/// half-written file. A missing file is an error and is not created: a file
/// holding only a theme would make `mp config init` refuse and load with no
/// account. A file that already holds the theme is not written.
pub fn save_theme(path: &Path, name: &str) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| anyhow!("{} has no directory", path.display()))?;
    if !path.exists() {
        bail!(
            "no config.toml at {}; `mp config init` writes one",
            path.display()
        );
    }
    let _lock = ConfigFileLock::acquire_within(dir, SAVE_BUDGET)?;
    let target =
        std::fs::canonicalize(path).map_err(|e| anyhow!("resolving {}: {e}", path.display()))?;
    let text = std::fs::read_to_string(&target)
        .map_err(|e| anyhow!("reading {}: {e}", target.display()))?;
    let updated = with_theme(&text, name)?;
    if updated == text {
        return Ok(());
    }
    crate::draft::write_atomic(&target, updated.as_bytes())
}

/// `text` with its root `theme` set to `name`, every other byte kept.
///
/// A present `theme = "..."` has only its value replaced, so the key, its
/// spacing and a comment after it stay. An absent one is inserted as its own
/// line, in the file's line ending, after the last root key-value (the values
/// of a root dotted table count), or at the top when the file has none: never
/// straight before the first table header, which a comment above it belongs
/// to. Text that is not TOML, and a root `theme` that is not a string, are
/// refused, so a broken file is never written over.
pub fn with_theme(text: &str, name: &str) -> Result<String> {
    let document = ImDocument::parse(text)
        .map_err(|e| anyhow!("config.toml is not valid TOML, so its theme is left alone: {e}"))?;
    let rendered = toml::Value::String(name.to_string()).to_string();
    let root = document.as_table();
    let out = match root.get("theme") {
        Some(Item::Value(Value::String(value))) => {
            let span = value
                .span()
                .ok_or_else(|| anyhow!("the theme value of config.toml has no position"))?;
            format!("{}{rendered}{}", &text[..span.start], &text[span.end..])
        }
        Some(_) => bail!("the root `theme` of config.toml is not a string, so it is left alone"),
        None => {
            let at = last_root_value_end(root).map_or(0, |end| line_after(text, end));
            let eol = if first_line_ending_is_crlf(text) {
                "\r\n"
            } else {
                "\n"
            };
            // A last line with no line ending of its own gets one first.
            let lead = if at == text.len() && !text.is_empty() && !text.ends_with('\n') {
                eol
            } else {
                ""
            };
            format!(
                "{}{lead}theme = {rendered}{eol}{}",
                &text[..at],
                &text[at..]
            )
        }
    };
    let check = ImDocument::parse(out.as_str())
        .map_err(|e| anyhow!("setting the theme would break config.toml: {e}"))?;
    match check.as_table().get("theme").and_then(Item::as_str) {
        Some(theme) if theme == name => Ok(out),
        _ => bail!("setting the theme of config.toml did not take"),
    }
}

/// The end of the last root-level value: a root key-value, or a value of a
/// root dotted table (`email.a = 1`). Header tables, implicit ones and
/// arrays of tables are not root key-values.
fn last_root_value_end(root: &Table) -> Option<usize> {
    fn walk(table: &Table, ends: &mut Vec<usize>) {
        for (_, item) in table.iter() {
            match item {
                Item::Value(value) => ends.extend(value.span().map(|span: Range<usize>| span.end)),
                Item::Table(dotted) if dotted.is_dotted() => walk(dotted, ends),
                _ => {}
            }
        }
    }
    let mut ends = Vec::new();
    walk(root, &mut ends);
    ends.into_iter().max()
}

/// The offset of the start of the line after the one `offset` is on, or the
/// end of `text` when that line is the last.
fn line_after(text: &str, offset: usize) -> usize {
    text[offset..]
        .find('\n')
        .map_or(text.len(), |newline| offset + newline + 1)
}

/// Whether the file's first line ends in CRLF.
fn first_line_ending_is_crlf(text: &str) -> bool {
    text.find('\n')
        .is_some_and(|newline| text[..newline].ends_with('\r'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file as a person keeps it: comments, blank lines, CRLF, dotted keys
    /// interleaved with another key, a theme with a comment of its own and
    /// an account below. Re-serialising it through `toml_edit::DocumentMut`
    /// writes LF, regroups the dotted keys and drops the theme's comment.
    const KEPT: &str = "# my mail\r\n\r\nemail.a = 1\r\nnotifications = true\r\nemail.b = 2\r\ntheme = \"terminal\"  # mine\r\n\r\n# accounts\r\n[[accounts]]\r\nname = \"work\" # the job\r\n";

    #[test]
    fn a_present_theme_changes_only_its_value() {
        let after = with_theme(KEPT, "tokyo-night").expect("a theme to set");
        assert_eq!(
            after,
            KEPT.replace("\"terminal\"", "\"tokyo-night\""),
            "only the value changes"
        );
    }

    /// The theme a document loads with, through the loader the TUI and the
    /// daemon read the file with.
    fn loaded_theme(text: &str) -> String {
        crate::config::parse_global_config(text, std::path::Path::new("config.toml"))
            .expect("the result loads")
            .0
            .theme
    }

    #[test]
    fn an_absent_theme_is_a_line_after_the_last_root_value() {
        for (before, want) in [
            // LF, with a comment above the first header that stays with it.
            (
                "notifications = true\n\n# accounts\n[[accounts]]\nname = \"work\"\n",
                "notifications = true\ntheme = \"tokyo-night\"\n\n# accounts\n[[accounts]]\nname = \"work\"\n",
            ),
            // CRLF, the last root value a dotted key's.
            (
                "notifications = true\r\nemail.a = 1\r\n# accounts\r\n[[accounts]]\r\nname = \"work\"\r\n",
                "notifications = true\r\nemail.a = 1\r\ntheme = \"tokyo-night\"\r\n# accounts\r\n[[accounts]]\r\nname = \"work\"\r\n",
            ),
            // No root key-value: at the top, above the header's comment.
            (
                "# accounts\n[[accounts]]\nname = \"work\"\n",
                "theme = \"tokyo-night\"\n# accounts\n[[accounts]]\nname = \"work\"\n",
            ),
            // A last line with no line ending.
            (
                "notifications = true",
                "notifications = true\ntheme = \"tokyo-night\"\n",
            ),
        ] {
            let after = with_theme(before, "tokyo-night").expect("a theme to set");
            assert_eq!(after, want, "from {before:?}");
            assert_eq!(loaded_theme(&after), "tokyo-night");
        }
    }

    #[test]
    fn a_commented_theme_and_an_account_named_theme_are_left_alone() {
        let before = "# theme = \"old\"\n[[accounts]]\nname = \"theme\"\n";
        assert_eq!(
            with_theme(before, "terminal").expect("a theme to set"),
            format!("theme = \"terminal\"\n{before}")
        );
        let before = "# theme = \"old\"\ntheme = \"tokyo-night\"\n";
        assert_eq!(
            with_theme(before, "terminal").expect("a theme to set"),
            "# theme = \"old\"\ntheme = \"terminal\"\n"
        );
    }

    #[test]
    fn a_broken_file_or_a_theme_that_is_no_string_is_refused() {
        for (text, reason) in [
            ("theme = \n", "not valid TOML"),
            ("[theme]\nname = \"x\"\n", "not a string"),
            ("theme.name = \"x\"\n", "not a string"),
            ("[[theme]]\nname = \"x\"\n", "not a string"),
            ("theme = 3\n", "not a string"),
        ] {
            let error = with_theme(text, "terminal").expect_err(text);
            assert!(error.to_string().contains(reason), "{text:?}: {error}");
        }
    }

    #[test]
    fn a_missing_config_is_an_error_and_is_not_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let error = save_theme(&path, "terminal").expect_err("no file to edit");
        assert!(error.to_string().contains("mp config init"), "{error}");
        assert!(!path.exists());
    }

    /// The names in `dir` other than the lock file.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name != "config.toml.lock")
            .collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    #[test]
    fn a_save_replaces_the_file_whole_through_a_symlink_and_keeps_its_mode() {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let stow = dir.path().join("dotfiles");
        std::fs::create_dir(&stow).unwrap();
        let target = stow.join("config.toml");
        let before = "theme = \"terminal\" # mine\n";
        std::fs::write(&target, before).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        let config = dir.path().join("mailypoppins");
        std::fs::create_dir(&config).unwrap();
        let link = config.join("config.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // A reader that opened the file before the save.
        let mut early = std::fs::File::open(&target).unwrap();

        save_theme(&link, "tokyo-night").expect("a save");

        let after = "theme = \"tokyo-night\" # mine\n";
        assert_eq!(std::fs::read_to_string(&link).unwrap(), after);
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let mut seen = String::new();
        early.read_to_string(&mut seen).unwrap();
        assert_eq!(
            seen, before,
            "the file was replaced, not rewritten in place"
        );
        assert_eq!(names(&stow), ["config.toml"]);
        assert_eq!(names(&config), ["config.toml"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_theme_already_set_leaves_the_file_alone() {
        use std::os::unix::fs::MetadataExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "theme = \"terminal\"\n").unwrap();
        let before = std::fs::metadata(&path).unwrap();
        std::thread::sleep(Duration::from_millis(20));
        save_theme(&path, "terminal").expect("nothing to do");
        let after = std::fs::metadata(&path).unwrap();
        assert_eq!(after.ino(), before.ino());
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    }

    #[test]
    fn a_save_waits_for_the_lock_and_gives_up_after_its_budget() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "theme = \"terminal\"\n").unwrap();

        let held = ConfigFileLock::acquire(dir.path()).expect("the lock");
        let error = save_theme(&path, "tokyo-night").expect_err("the lock is held");
        assert!(
            error
                .to_string()
                .contains("being written by another process"),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "theme = \"terminal\"\n"
        );
        drop(held);

        let held = ConfigFileLock::acquire(dir.path()).expect("the lock");
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(held);
        });
        save_theme(&path, "tokyo-night").expect("the lock comes free in time");
        release.join().unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "theme = \"tokyo-night\"\n"
        );
    }
}
