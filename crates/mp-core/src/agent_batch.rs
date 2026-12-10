//! The batch files a hand-off writes for the coding agent (PERSO-315): the
//! TUI, `mp notes send` and the desktop app each write the batch prompt to a
//! new file named `batch-<stamp>.md` (`batch-<stamp>-2.md` and on for a
//! second hand-off of the same moment) under `<data_dir>/notes/` and give the
//! agent it, then prune the ones an agent has long read, with this one rule.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long a batch file is kept: an agent has long read it by then.
pub const BATCH_KEPT_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Where the batch files go: `<data_dir>/notes/`, beside the daemon's
/// `notes.json`.
pub fn batch_dir() -> PathBuf {
    crate::config::mailypoppins_data_dir().join("notes")
}

/// How many hand-offs of one moment get a file of their own before the
/// write gives up.
const SAME_MOMENT_MAX: u32 = 1000;

/// The `n`th batch file of the moment `stamp` under `dir`:
/// `batch-<stamp>.md`, then `batch-<stamp>-2.md`, `-3` and on. The suffix
/// is digits and a dash only, so the line naming the file stays typeable key
/// by key (`agent_send::keys`).
pub fn batch_path(dir: &Path, stamp: &str, n: u32) -> PathBuf {
    if n <= 1 {
        dir.join(format!("batch-{stamp}.md"))
    } else {
        dir.join(format!("batch-{stamp}-{n}.md"))
    }
}

/// Write the batch prompt to a new file at the first free [`batch_path`] of
/// `stamp`, created exclusively, so a second hand-off of the same second
/// never rewrites the file an agent may not have read yet; create `dir`
/// private to the user (the notes quote mail), and prune the batch files
/// there older than [`BATCH_KEPT_FOR`].
pub fn write_batch(dir: &Path, stamp: &str, text: &str) -> Result<PathBuf, String> {
    use std::io::Write;
    crate::config::create_private_dir_all(dir)
        .map_err(|e| format!("creating {}: {e:#}", dir.display()))?;
    for n in 1..=SAME_MOMENT_MAX {
        let path = batch_path(dir, stamp, n);
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("creating {}: {e}", path.display())),
        };
        file.write_all(text.as_bytes())
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
        prune_batches(dir, SystemTime::now());
        return Ok(path);
    }
    Err(format!(
        "{SAME_MOMENT_MAX} batch files of {stamp} already exist in {}",
        dir.display()
    ))
}

/// Whether `name` is a batch file's, `batch-<stamp>.md` with a stamp of
/// digits and dashes, as both clients name them.
pub fn is_batch_name(name: &str) -> bool {
    name.strip_prefix("batch-")
        .and_then(|rest| rest.strip_suffix(".md"))
        .is_some_and(|stamp| {
            !stamp.is_empty() && stamp.chars().all(|c| c.is_ascii_digit() || c == '-')
        })
}

/// Delete the batch files in `dir` last written more than
/// [`BATCH_KEPT_FOR`] before `now`. Only regular files go: any other name, a
/// symlink and a directory stay, and a file that cannot be read or removed is
/// left alone.
pub fn prune_batches(dir: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_str().is_some_and(is_batch_name) {
            continue;
        }
        // `DirEntry::metadata` does not follow a symlink, so one is no file.
        let old = entry
            .metadata()
            .ok()
            .filter(|meta| meta.is_file())
            .and_then(|meta| meta.modified().ok())
            .and_then(|written| now.duration_since(written).ok())
            .is_some_and(|age| age > BATCH_KEPT_FOR);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The batch files older than a week go; a recent one, another name, a
    /// look-alike and a symlink to an old batch stay.
    #[test]
    fn pruning_deletes_only_the_batch_files_older_than_a_week() {
        let dir = tempfile::tempdir().expect("a scratch dir");
        let elsewhere = tempfile::tempdir().expect("a scratch dir");
        let day = Duration::from_secs(24 * 60 * 60);
        let aged = |at: &Path, name: &str, days: u32| {
            let path = at.join(name);
            std::fs::write(&path, "x").unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(SystemTime::now() - day * days).unwrap();
            path
        };
        let old = aged(dir.path(), "batch-20261101-090000.md", 8);
        let old_desktop = aged(dir.path(), "batch-2026-11-01-1761987600000.md", 8);
        let recent = aged(dir.path(), "batch-20261112-090000.md", 6);
        let other = aged(dir.path(), "notes-20261101.md", 30);
        let lookalike = aged(dir.path(), "batch-mine.md", 30);
        let linked = dir.path().join("batch-20261020-090000.md");
        #[cfg(unix)]
        std::os::unix::fs::symlink(aged(elsewhere.path(), "kept.md", 30), &linked).unwrap();
        prune_batches(dir.path(), SystemTime::now());
        assert!(!old.exists() && !old_desktop.exists(), "the old batches go");
        assert!(recent.exists());
        assert!(other.exists() && lookalike.exists(), "only batch files go");
        #[cfg(unix)]
        assert!(linked.symlink_metadata().is_ok(), "a symlink stays");
        assert!(is_batch_name("batch-20261116-101500.md"));
        assert!(is_batch_name("batch-2026-11-16-1763287200000.md"));
        assert!(!is_batch_name("batch-.md"));
        assert!(!is_batch_name("batch-20261116.md.bak"));
    }

    /// The batch file lands in its directory under its moment's name, the
    /// directory created private to the user, since the notes quote mail.
    #[test]
    fn the_batch_file_is_written_under_its_moment() {
        let dir = tempfile::tempdir().expect("a scratch dir");
        let notes = dir.path().join("notes");
        let path = write_batch(&notes, "20261116-101500", "I have notes").expect("written");
        assert_eq!(path, notes.join("batch-20261116-101500.md"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "I have notes");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&notes).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{mode:o}");
        }
    }

    /// Two hand-offs in the same second write two files, each with its own
    /// notes: the second never overwrites the first, which an agent busy with
    /// its turn may not have read yet. Each name stays a batch file's, and
    /// the line naming it stays typeable key by key.
    #[test]
    fn two_batches_of_the_same_moment_keep_their_own_files() {
        let dir = tempfile::tempdir().expect("a scratch dir");
        let first = write_batch(dir.path(), "20261116-101500", "first").expect("written");
        let second = write_batch(dir.path(), "20261116-101500", "second").expect("written");
        let third = write_batch(dir.path(), "20261116-101500", "third").expect("written");
        assert_eq!(first, dir.path().join("batch-20261116-101500.md"));
        assert_eq!(second, dir.path().join("batch-20261116-101500-2.md"));
        assert_eq!(third, dir.path().join("batch-20261116-101500-3.md"));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "first");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "second");
        assert_eq!(std::fs::read_to_string(&third).unwrap(), "third");
        for path in [&first, &second, &third] {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(is_batch_name(name), "{name}");
            let line = crate::agent_send::message(&Path::new("/d/notes").join(name));
            assert!(crate::agent_send::keys(&line).is_some(), "{line}");
        }
    }

    /// Writing a batch deletes the batch files older than a week and keeps
    /// the recent ones and every file not named as a batch.
    #[test]
    fn writing_a_batch_prunes_the_batches_older_than_a_week() {
        let dir = tempfile::tempdir().expect("a scratch dir");
        let day = Duration::from_secs(24 * 60 * 60);
        let aged = |name: &str, days: u32| {
            let path = dir.path().join(name);
            std::fs::write(&path, "x").unwrap();
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(SystemTime::now() - day * days).unwrap();
            path
        };
        let old = aged("batch-20261101-090000.md", 8);
        let recent = aged("batch-20261112-090000.md", 6);
        let other = aged("notes-20261101.md", 30);
        let lookalike = aged("batch-mine.md", 30);
        let written = write_batch(dir.path(), "20261116-101500", "new").expect("written");
        assert!(!old.exists(), "the eight-day-old batch is pruned");
        assert!(recent.exists() && written.exists());
        assert!(other.exists() && lookalike.exists(), "only batch files go");
    }
}
