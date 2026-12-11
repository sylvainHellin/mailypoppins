//! The lock every program that rewrites `config.toml` takes (PERSO-440).
//!
//! The daemon's `config.add_account` and the TUI's theme switch each replace
//! the file from their own read of it; holding this lock from the read to the
//! rename keeps either from putting back what the other just wrote. The
//! daemon's `config.init` builds a new document from its request and holds
//! the lock only around its replacement. Only the standard library: the
//! desktop crate links `mp-core` against a lock file of its own.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};

/// The lock file's name, beside `config.toml` in the config directory.
pub const CONFIG_LOCK_FILE: &str = "config.toml.lock";

/// An exclusive advisory lock (`flock`) on [`CONFIG_LOCK_FILE`], held by
/// every program that rewrites `config.toml`: the daemon's
/// `config.add_account` and the TUI's theme switch, each from its own read
/// of the file, and the daemon's `config.init`, which replaces it whole. The
/// user's editor takes no lock. The file is created on first use
/// and never removed; dropping the value releases the lock.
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

    /// The lock of the config directory `dir`, waited for at most `budget`;
    /// past it, the error says another process is writing the file.
    pub fn acquire_within(dir: &Path, budget: Duration) -> Result<Self> {
        let file = Self::open(dir)?;
        let deadline = Instant::now() + budget;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_lock_makes_a_bounded_wait_give_up_and_a_released_one_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        let held = ConfigFileLock::acquire(dir.path()).expect("the lock");
        let error = ConfigFileLock::acquire_within(dir.path(), Duration::from_millis(50))
            .err()
            .expect("the lock is held");
        assert!(
            error
                .to_string()
                .contains("being written by another process"),
            "{error}"
        );
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(held);
        });
        ConfigFileLock::acquire_within(dir.path(), Duration::from_secs(5))
            .expect("the lock comes free in time");
        release.join().unwrap();
    }
}
