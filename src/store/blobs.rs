//! Content-addressed blob store: `<account_dir>/blobs/ab/cd/<sha256>`.
//!
//! Every raw RFC822 message, decoded body and attachment is a file named by
//! the lowercase hex SHA-256 of its own bytes, fanned out over the first two
//! hex pairs so no directory grows to a hundred thousand entries. The name is
//! the content, which buys three things for free: dedup (a forwarded
//! attachment is stored once), verification ([`BlobStore::read`] re-hashes and
//! refuses to return bytes that no longer match their name) and immutability
//! (a hash never points at different bytes later).
//!
//! Refcounts live in the per-account `store.sqlite3` (`blobs` table), not on
//! disk, so a reference can be taken in the *same transaction* as the
//! `messages` / `outbox` row that holds the hash. See
//! [`BlobStore::acquire`] for that contract, and [`BlobStore::release`] with
//! [`Unreferenced`] for its mirror: a file goes only after the transaction
//! that dropped its last reference has committed.
//!
//! Like the rest of `src/store/`, this module knows nothing about IMAP, MIME
//! or Markdown: it moves bytes and counts references.

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use anyhow::{anyhow, Context, Result};
use log::warn;
use rusqlite::Connection;
use sha2::{Digest, Sha256};

use crate::timing::TimingSpan;

/// Distinguishes concurrent temp files inside one process; the pid separates
/// processes.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The blob directories of this process (roots, `ab`, `ab/cd`) created and
/// not yet synced into their parent, whatever store wrote them: a writer
/// that finds one already there cannot tell it from an old one by looking,
/// and the row it commits may come before its creator's sync.
static UNSYNCED_LEVELS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The SHA-256 of a blob's bytes, lowercase hex, 64 characters.
///
/// Parsing is validated because the hash becomes a path component: an
/// unchecked string from the database would let `../../` escape the blob root.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlobHash(String);

impl BlobHash {
    /// Hash `bytes`. Never fails, and is the only way a blob name is minted.
    pub fn of(bytes: &[u8]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        Self(hex(&hasher.finalize()))
    }

    /// Parse a stored hash (a `body_blob` / `raw_blob` column, a CLI argument).
    /// Rejects anything that is not 64 lowercase hex characters.
    pub fn parse(s: &str) -> Result<Self> {
        if s.len() != 64
            || !s
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(anyhow!(
                "'{s}' is not a blob hash (expected 64 lowercase hex characters)"
            ));
        }
        Ok(Self(s.to_string()))
    }

    /// The hex digest, as stored in the `blobs` table and in `*_blob` columns.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BlobHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// A blob store rooted at one account's `blobs/` directory.
///
/// Cheap to construct: the root directory is created lazily on the first
/// write, so building one for an account that has never synced touches
/// nothing.
pub struct BlobStore {
    root: PathBuf,
    #[cfg(all(test, not(target_os = "linux")))]
    log: Option<DurabilityLog>,
}

/// How many threads [`BlobStore::write_many`] writes with at most, its
/// caller's included: enough for a sync batch's blobs (three or four per
/// message, twenty messages) to wait on the disk in a few rounds, few enough
/// that a batch does not start a thread and hold a temporary file open per
/// blob. The bytes are the caller's and held already, so the thread count
/// does not bound memory; `ingest::STAGE_BYTES` does.
pub const MAX_WRITERS: usize = 16;

#[cfg(test)]
pub(crate) mod durability;
#[cfg(test)]
pub(crate) use durability::{DurabilityEvent, DurabilityLog};

/// The blob reads of the calling thread, for a test that pins which reads
/// touch the disk: a daemon read runs inline on the caller's thread, as the
/// data-root override a test sets does.
#[cfg(test)]
pub(crate) mod reads {
    use std::cell::Cell;

    thread_local! {
        pub(super) static READS: Cell<usize> = const { Cell::new(0) };
    }

    /// The [`super::BlobStore::read`] calls this thread made so far.
    pub(crate) fn on_this_thread() -> usize {
        READS.with(Cell::get)
    }
}

impl BlobStore {
    /// A store rooted at `root` (the directory that holds the `ab/cd/` fan-out).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            #[cfg(all(test, not(target_os = "linux")))]
            log: None,
        }
    }

    /// The store for a named account: `<account_dir>/blobs/`.
    pub fn for_account(account_name: &str) -> Self {
        Self::new(crate::config::blobs_dir(account_name))
    }

    /// The blob root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Where `hash` lives, whether or not the file exists.
    pub fn path_for(&self, hash: &BlobHash) -> PathBuf {
        let h = hash.as_str();
        self.root.join(&h[0..2]).join(&h[2..4]).join(h)
    }

    /// True when the blob's bytes are on disk. Cheap: a `stat`, no hashing.
    ///
    /// An interrupted [`BlobStore::write`] can only leave a `.tmp` sibling
    /// behind, never a partial file under the final name, so a hit here means
    /// the whole blob is present.
    pub fn contains(&self, hash: &BlobHash) -> bool {
        self.path_for(hash).is_file()
    }

    /// Store `bytes` and return their hash.
    ///
    /// Dedup checks the file already under the name from its metadata alone:
    /// a regular file of `bytes`' length returns the same hash and is not
    /// touched, so writing identical bytes twice touches the disk once and a
    /// message ingested again costs a `stat` per blob, whatever its size.
    /// A file of another length (truncated, grown, emptied) or anything but
    /// a file is corrupt and is replaced. A file of the right length whose
    /// bytes changed is trusted here; [`BlobStore::read`] finds it by its
    /// hash and [`BlobStore::repair`] replaces it. The write itself
    /// goes to a `.tmp` sibling in the destination directory (same
    /// filesystem, so the rename is atomic) and is fsynced before the rename,
    /// so a crash mid-write can never leave a truncated blob under its final,
    /// content-addressed name. After the rename the directory that holds the
    /// blob is fsynced. The parent of each fan-out level is fsynced too when
    /// this write created the level, or when another writer of this process
    /// created it and has not yet synced it into its parent (still on its
    /// way, or failed). A write that finds its blob stored syncs those
    /// parents as well, and nothing else. Once a call returns, a power cut
    /// cannot lose a level on the blob's path that this process created,
    /// nor the blob's name when the call renamed it.
    ///
    /// Two cases fall outside that guarantee. Another process (the CLI
    /// beside the daemon) may create a level at the same moment; this
    /// process sees that level as an old one and does not sync its parent.
    /// A blob may sit under its name before its directory is synced: its
    /// writer is still on its way to the sync, its sync failed, or its
    /// process died first. A write of the same bytes then is a dedup hit,
    /// which does not sync that directory.
    ///
    /// This does not take a reference; call [`BlobStore::acquire`] in the
    /// transaction that writes the row holding the hash.
    pub fn write(&self, bytes: &[u8]) -> Result<BlobHash> {
        let hash = BlobHash::of(bytes);
        self.write_hashed(&hash, bytes, Trust::Length)?;
        Ok(hash)
    }

    /// [`BlobStore::write`] for a caller that has seen the stored blob fail
    /// [`BlobStore::read`]: the file under the name is kept only when it
    /// holds exactly `bytes` ([`holds_exactly`]), so one of the right length
    /// whose bytes changed is replaced too. It reads the stored file once,
    /// which is why the ingest path does not ask for it.
    pub fn repair(&self, bytes: &[u8]) -> Result<BlobHash> {
        let hash = BlobHash::of(bytes);
        self.write_hashed(&hash, bytes, Trust::Content)?;
        Ok(hash)
    }

    /// [`BlobStore::write`] for every item of `items`, answering one result
    /// per item in their order.
    ///
    /// Bytes that appear twice are written once. The distinct blobs are
    /// written by up to [`MAX_WRITERS`] threads at once, the caller's among
    /// them, so their `fsync`s wait on the disk together instead of one after
    /// the other: on a journaling filesystem the waits of concurrent syncs
    /// share journal commits, which is where the time goes. Each blob is
    /// still synced before its rename and its directory after it, from the
    /// same worker, so the directory syncs wait together too; every blob has
    /// had all three by the time this returns, so a caller commits the rows
    /// that reference them only after the call, exactly as it does after
    /// [`BlobStore::write`].
    pub fn write_many(&self, items: &[&[u8]]) -> Vec<Result<BlobHash>> {
        let hashes: Vec<BlobHash> = items.iter().map(|bytes| BlobHash::of(bytes)).collect();
        // The first item of each distinct hash is the one written.
        let mut first_of: std::collections::HashMap<&BlobHash, usize> =
            std::collections::HashMap::new();
        let mut distinct: Vec<usize> = Vec::new();
        for (i, hash) in hashes.iter().enumerate() {
            first_of.entry(hash).or_insert_with(|| {
                distinct.push(i);
                i
            });
        }

        let mut outcomes: Vec<Option<Result<()>>> = (0..items.len()).map(|_| None).collect();
        let write_one = |i: usize| self.write_hashed(&hashes[i], items[i], Trust::Length);
        let writers = distinct.len().min(MAX_WRITERS);
        if writers <= 1 {
            for &i in &distinct {
                outcomes[i] = Some(write_one(i));
            }
        } else {
            let next = std::sync::atomic::AtomicUsize::new(0);
            let work = || {
                let mut done = Vec::new();
                loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&i) = distinct.get(k) else {
                        return done;
                    };
                    done.push((i, write_one(i)));
                }
            };
            let finished = std::thread::scope(|scope| {
                // A thread the system will not start leaves its share to the
                // others: the caller's own loop below drains whatever is left.
                let helpers: Vec<_> = (1..writers)
                    .filter_map(|_| {
                        std::thread::Builder::new()
                            .name("blob-writer".into())
                            .spawn_scoped(scope, work)
                            .ok()
                    })
                    .collect();
                let mut finished = work();
                for helper in helpers {
                    match helper.join() {
                        Ok(done) => finished.extend(done),
                        Err(panic) => std::panic::resume_unwind(panic),
                    }
                }
                finished
            });
            for (i, outcome) in finished {
                outcomes[i] = Some(outcome);
            }
        }

        let mut results: Vec<Result<BlobHash>> = Vec::with_capacity(items.len());
        for (i, hash) in hashes.iter().enumerate() {
            let first = first_of[hash];
            let result = if i == first {
                match outcomes[i].take() {
                    Some(Ok(())) => Ok(hash.clone()),
                    Some(Err(e)) => Err(e),
                    None => Err(anyhow!("blob {hash} was never written")),
                }
            } else {
                // An error is not `Clone`: a duplicate gets its words.
                match &results[first] {
                    Ok(hash) => Ok(hash.clone()),
                    Err(e) => Err(anyhow!("{e:#}")),
                }
            };
            results.push(result);
        }
        results
    }

    /// Write `bytes`, whose hash is `hash`, unless the file under the name
    /// already holds them, as far as `trust` checks.
    fn write_hashed(&self, hash: &BlobHash, bytes: &[u8], trust: Trust) -> Result<()> {
        let mut span = TimingSpan::with_context("blob_write", format!("{} bytes", bytes.len()));

        let final_path = self.path_for(hash);
        let stored = match trust {
            Trust::Length => fs::metadata(&final_path)
                .is_ok_and(|meta| meta.is_file() && meta.len() == bytes.len() as u64),
            Trust::Content => holds_exactly(&final_path, bytes),
        };
        let dir = final_path
            .parent()
            .ok_or_else(|| anyhow!("blob path {} has no parent", final_path.display()))?;
        // The levels `ab/cd`, `ab` and the root, deepest first. Each one's
        // entry lives in its parent, which must be synced too, or a power
        // cut loses the level and the blob under it.
        let levels: Vec<&Path> = dir
            .ancestors()
            .take_while(|level| level.starts_with(&self.root))
            .collect();
        if stored {
            // A level on the path may still be owed its parent's sync (its
            // creator is on its way, or its sync failed), and the row this
            // hit commits may come first. Found from the paths alone, so a
            // hit with nothing noted touches the disk no further.
            let owed: Vec<PathBuf> = {
                let unsynced = UNSYNCED_LEVELS
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                levels
                    .iter()
                    .filter(|&&level| unsynced.iter().any(|noted| noted == level))
                    .map(|level| level.to_path_buf())
                    .collect()
            };
            self.sync_owed(&owed)?;
            span.mark("deduped");
            return Ok(());
        }

        // How many levels this write is about to create.
        let created = levels
            .iter()
            .take_while(|level| !level_exists(level))
            .count();
        // A level is noted before it is created, so a writer that finds it
        // already there finds the note too, until its creator has synced it
        // into its parent; this write owes that sync for every noted level
        // on its path, its own and those of other writers still on their way.
        let owed: Vec<PathBuf> = {
            let mut unsynced = UNSYNCED_LEVELS
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for &level in &levels[..created] {
                if !unsynced.iter().any(|noted| noted == level) {
                    unsynced.push(level.to_path_buf());
                }
            }
            levels
                .iter()
                .filter(|&&level| unsynced.iter().any(|noted| noted == level))
                .map(|level| level.to_path_buf())
                .collect()
        };
        create_levels(dir, &levels[..created])?;

        let tmp = dir.join(format!(
            ".{}.tmp.{}.{}",
            hash.as_str(),
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let write_result = (|| -> Result<()> {
            let mut file = fs::File::create(&tmp)
                .with_context(|| format!("creating blob temp file {}", tmp.display()))?;
            file.write_all(bytes)
                .with_context(|| format!("writing blob temp file {}", tmp.display()))?;
            file.sync_all()
                .with_context(|| format!("syncing blob temp file {}", tmp.display()))?;
            drop(file);
            #[cfg(all(test, not(target_os = "linux")))]
            durability::noted_by_the_store(self, DurabilityEvent::Synced(hash.clone()));
            fs::rename(&tmp, &final_path).with_context(|| {
                format!("renaming {} to {}", tmp.display(), final_path.display())
            })?;
            #[cfg(all(test, not(target_os = "linux")))]
            durability::noted_by_the_store(self, DurabilityEvent::Renamed(hash.clone()));
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        write_result?;

        // The rename is durable only once the directory holding the new
        // entry is synced, and a new level only once its parent is. A
        // failure fails this blob's write and leaves the levels not yet
        // synced noted for the next writer; the renamed file stays, whole,
        // since a concurrent dedup hit may already rely on it.
        self.sync_dir(dir)?;
        self.sync_owed(&owed)?;

        span.mark("written");
        Ok(())
    }

    /// Sync the parent of each level of `owed`, deepest first, dropping its
    /// note once synced. A failure stops there and leaves the levels not yet
    /// synced noted for the next writer.
    fn sync_owed(&self, owed: &[PathBuf]) -> Result<()> {
        for level in owed {
            if let Some(parent) = level.parent() {
                self.sync_dir(parent)?;
            }
            UNSYNCED_LEVELS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|noted| noted != level);
        }
        Ok(())
    }

    /// `fsync` the directory `dir`, so the entries created in it survive a
    /// power cut. Opening a directory read-only and syncing it works on
    /// Linux and macOS alike (`F_FULLFSYNC` there, through `sync_all`).
    fn sync_dir(&self, dir: &Path) -> Result<()> {
        fs::File::open(dir)
            .and_then(|handle| handle.sync_all())
            .with_context(|| format!("syncing blob directory {}", dir.display()))?;
        #[cfg(all(test, not(target_os = "linux")))]
        if let Ok(relative) = dir.strip_prefix(&self.root) {
            durability::noted_by_the_store(
                self,
                DurabilityEvent::DirSynced(relative.to_path_buf()),
            );
        }
        Ok(())
    }

    /// Read a blob and verify it.
    ///
    /// The bytes are re-hashed and compared against `hash`: a blob that was
    /// corrupted on disk fails the read instead of returning bad bytes to the
    /// parser. Nothing is deleted on mismatch; the caller decides whether to
    /// re-fetch from the server (which is always possible, the server is
    /// truth).
    pub fn read(&self, hash: &BlobHash) -> Result<Vec<u8>> {
        let path = self.path_for(hash);
        #[cfg(test)]
        reads::READS.with(|reads| reads.set(reads.get() + 1));
        let bytes = fs::read(&path).with_context(|| format!("reading blob {}", path.display()))?;
        let actual = BlobHash::of(&bytes);
        if actual != *hash {
            return Err(anyhow!(
                "blob {} is corrupt: bytes hash to {}",
                path.display(),
                actual
            ));
        }
        Ok(bytes)
    }

    /// Take one reference on `hash`, inserting the `blobs` row on first use.
    ///
    /// **Transaction contract.** This is pure SQL on the connection it is
    /// handed, so ingest passes the same `rusqlite::Transaction` it uses for
    /// the `messages` / `outbox` insert:
    ///
    /// ```ignore
    /// let tx = store.conn().unchecked_transaction()?;
    /// let hash = blobs.write(raw)?;              // outside: the file is idempotent
    /// tx.execute("INSERT INTO messages (...) VALUES (...)", params)?;
    /// blobs.acquire(&tx, &hash, raw.len() as u64)?;
    /// tx.commit()?;
    /// ```
    ///
    /// The file is written *before* the transaction on purpose: a blob with no
    /// reference is a harmless orphan that the sweep reclaims, while a row
    /// referencing a missing blob is a hole in the read path.
    ///
    /// `size` is recorded only when the row is created; on later acquires the
    /// stored size wins, because the hash already proves the bytes are the
    /// same. Returns the refcount after the increment.
    pub fn acquire(&self, conn: &Connection, hash: &BlobHash, size: u64) -> Result<i64> {
        // Cached, as every statement here: ingest runs them for each blob of
        // each message it writes.
        conn.prepare_cached(
            "INSERT INTO blobs (hash, size, refcount) VALUES (?1, ?2, 1)
             ON CONFLICT (hash) DO UPDATE SET refcount = refcount + 1",
        )?
        .execute((hash.as_str(), size as i64))
        .with_context(|| format!("acquiring blob {hash}"))?;
        refcount(conn, hash)
    }

    /// Drop one reference on `hash`, deleting its `blobs` row when the last
    /// one goes, and answer the file that reference left without one.
    ///
    /// The file stays on disk: a transaction that fails after the release
    /// rolls the row and the refcount back, and they must still find their
    /// bytes. The caller commits, then calls [`Unreferenced::remove`]; a crash
    /// in between leaves an unreferenced file, never a row pointing at a
    /// missing one. Releasing an unknown hash is a no-op that logs, not an
    /// error, so a double release cannot poison a caller's transaction.
    pub fn release(&self, conn: &Connection, hash: &BlobHash) -> Result<Unreferenced> {
        let updated = conn
            .prepare_cached(
                "UPDATE blobs SET refcount = refcount - 1 WHERE hash = ?1 AND refcount > 0",
            )?
            .execute([hash.as_str()])
            .with_context(|| format!("releasing blob {hash}"))?;
        if updated == 0 {
            warn!("[store] release of unreferenced blob {hash} ignored");
            return Ok(Unreferenced::default());
        }
        if refcount(conn, hash)? > 0 {
            return Ok(Unreferenced::default());
        }
        conn.prepare_cached("DELETE FROM blobs WHERE hash = ?1")?
            .execute([hash.as_str()])
            .with_context(|| format!("deleting blob row {hash}"))?;
        Ok(Unreferenced(vec![self.path_for(hash)]))
    }
}

/// The blob files a transaction's releases left without a reference, to
/// remove once that transaction has committed (PERSO-185).
///
/// Dropping one unremoved only leaves the files on disk, unreferenced: the
/// direction a failure may go, where removing them before the commit would
/// leave a rolled-back row pointing at a missing body.
#[must_use = "remove the files once the transaction that released them has committed"]
#[derive(Debug, Default)]
pub struct Unreferenced(Vec<PathBuf>);

impl Unreferenced {
    /// Take on the files `other` holds, released in the same transaction.
    pub fn absorb(&mut self, other: Unreferenced) {
        self.0.extend(other.0);
    }

    /// The files held, for a caller that checks them.
    pub fn paths(&self) -> &[PathBuf] {
        &self.0
    }

    /// Remove the files, to be called once the transaction that released
    /// them has committed. A file that is already gone is fine; one that
    /// cannot be removed is logged and left, since the commit it follows has
    /// already happened.
    pub fn remove(self) {
        for path in self.0 {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => warn!("[store] could not remove blob {}: {e}", path.display()),
            }
        }
    }
}

/// What a write checks of a file already under a blob's name before it keeps
/// it.
#[derive(Clone, Copy)]
enum Trust {
    /// A regular file of the blob's length, from its metadata: a `stat`.
    Length,
    /// The file's bytes, compared with the blob's ([`holds_exactly`]).
    Content,
}

/// Whether the file at `path` holds exactly `bytes`.
///
/// The size comes first, from the open file's metadata, and settles a
/// truncated or grown file without reading it; a file of the right size is
/// then compared byte for byte in 64 KiB chunks, which costs one read of the
/// file (from the page cache for a blob written recently) and a `memcmp`
/// instead of a second SHA-256 over it. Anything that cannot be read
/// counts as not holding the bytes, so the caller writes them again.
fn holds_exactly(path: &Path, bytes: &[u8]) -> bool {
    use std::io::Read;
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    match file.metadata() {
        Ok(meta) if meta.is_file() && meta.len() == bytes.len() as u64 => {}
        _ => return false,
    }
    let mut chunk = vec![0u8; bytes.len().clamp(1, 64 * 1024)];
    let mut expected = bytes;
    loop {
        match file.read(&mut chunk) {
            Ok(0) => return expected.is_empty(),
            Ok(n) => {
                if n > expected.len() || chunk[..n] != expected[..n] {
                    return false;
                }
                expected = &expected[n..];
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

/// Whether the blob level `level` (the root, `ab`, `ab/cd`) is a directory.
fn level_exists(level: &Path) -> bool {
    #[cfg(test)]
    durability::reached(durability::Stage::Scanning, &[level]);
    level.is_dir()
}

/// Create the blob directory `dir`, whose missing levels are `created`; only
/// a test's hold reads them.
fn create_levels(dir: &Path, created: &[&Path]) -> Result<()> {
    crate::config::create_private_dir_all(dir)
        .with_context(|| format!("creating blob directory {}", dir.display()))?;
    #[cfg(test)]
    durability::reached(durability::Stage::Created, created);
    #[cfg(not(test))]
    let _ = created;
    Ok(())
}

/// The current refcount of `hash`; `0` when the store has no row for it.
pub fn refcount(conn: &Connection, hash: &BlobHash) -> Result<i64> {
    let mut stmt = conn.prepare_cached("SELECT refcount FROM blobs WHERE hash = ?1")?;
    let mut rows = stmt.query([hash.as_str()])?;
    match rows.next()? {
        Some(row) => Ok(row.get(0)?),
        None => Ok(0),
    }
}

/// The recorded size of `hash` in bytes, or `None` when the store has no row
/// for it. Reads the `blobs` table, never the filesystem.
pub fn size(conn: &Connection, hash: &BlobHash) -> Result<Option<u64>> {
    let mut stmt = conn.prepare("SELECT size FROM blobs WHERE hash = ?1")?;
    let mut rows = stmt.query([hash.as_str()])?;
    match rows.next()? {
        Some(row) => {
            let size: i64 = row.get(0)?;
            Ok(Some(size.max(0) as u64))
        }
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use tempfile::{tempdir, TempDir};

    /// A blob store and a store database in one temp directory, laid out the
    /// way an account directory is.
    fn fixture() -> (TempDir, BlobStore, Store) {
        let dir = tempdir().unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        (dir, blobs, store)
    }

    fn count_blob_files(root: &Path) -> usize {
        if !root.exists() {
            return 0;
        }
        walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_file())
            .count()
    }

    #[test]
    fn hash_is_sha256_hex_and_round_trips() {
        let hash = BlobHash::of(b"hello");
        assert_eq!(
            hash.as_str(),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(BlobHash::parse(hash.as_str()).unwrap(), hash);
    }

    #[test]
    fn hash_parsing_rejects_non_hashes() {
        for bad in [
            "",
            "../../etc/passwd",
            "ZZ",
            &"a".repeat(63),
            &"A".repeat(64),
        ] {
            assert!(
                BlobHash::parse(bad).is_err(),
                "{bad:?} should not parse as a blob hash"
            );
        }
    }

    #[test]
    fn fan_out_path_uses_the_first_two_hex_pairs() {
        let (_dir, blobs, _store) = fixture();
        let hash = BlobHash::of(b"hello");
        let path = blobs.path_for(&hash);
        assert_eq!(
            path,
            blobs.root().join("2c").join("f2").join(hash.as_str()),
            "expected <root>/ab/cd/<sha256>"
        );
    }

    #[test]
    fn identical_bytes_dedup_to_one_file() {
        let (_dir, blobs, _store) = fixture();

        let first = blobs.write(b"the same bytes").unwrap();
        let path = blobs.path_for(&first);
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();

        let second = blobs.write(b"the same bytes").unwrap();
        assert_eq!(first, second, "identical bytes must hash the same");
        assert_eq!(
            count_blob_files(blobs.root()),
            1,
            "dedup wrote a second file"
        );
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            mtime,
            "the second write should not have touched the file"
        );

        // Different bytes are a different blob.
        blobs.write(b"other bytes").unwrap();
        assert_eq!(count_blob_files(blobs.root()), 2);
    }

    #[test]
    fn read_returns_the_written_bytes() {
        let (_dir, blobs, _store) = fixture();
        let hash = blobs.write(b"body text").unwrap();
        assert!(blobs.contains(&hash));
        assert_eq!(blobs.read(&hash).unwrap(), b"body text");
    }

    #[test]
    fn corrupted_blob_fails_the_read() {
        let (_dir, blobs, _store) = fixture();
        let hash = blobs.write(b"trustworthy bytes").unwrap();

        fs::write(blobs.path_for(&hash), b"tampered bytes").unwrap();

        let err = blobs.read(&hash).unwrap_err();
        assert!(
            err.to_string().contains("corrupt"),
            "expected a corruption error, got {err:#}"
        );
    }

    /// A file under the blob's name of another length than its bytes (a
    /// truncation, an emptied file, a file that grew) is replaced by a write
    /// of the right bytes instead of being trusted as a dedup hit.
    #[test]
    fn a_write_replaces_a_blob_file_shorter_or_longer_than_its_bytes() {
        let (_dir, blobs, _store) = fixture();
        let bytes = b"trustworthy bytes";
        let hash = blobs.write(bytes).unwrap();
        let path = blobs.path_for(&hash);

        let longer = [&bytes[..], b" and then some"].concat();
        for corrupt in [bytes[..5].to_vec(), Vec::new(), longer] {
            fs::write(&path, &corrupt).unwrap();
            assert!(blobs.read(&hash).is_err(), "the corruption must be visible");

            assert_eq!(blobs.write(bytes).unwrap(), hash);
            assert_eq!(
                blobs.read(&hash).unwrap(),
                bytes,
                "a write of the right bytes must replace {corrupt:?}"
            );
            assert_eq!(count_blob_files(blobs.root()), 1, "no temp file is left");
        }
    }

    /// A file of the blob's length whose bytes changed (a flipped byte)
    /// passes a write's length check and is left for the read to find; a
    /// repair, which the callers that saw that read fail use, replaces it.
    #[test]
    fn a_repair_replaces_a_corrupt_blob_of_the_same_length() {
        let (_dir, blobs, _store) = fixture();
        let bytes = b"trustworthy bytes";
        let hash = blobs.write(bytes).unwrap();
        let path = blobs.path_for(&hash);
        let mut flipped = bytes.to_vec();
        flipped[3] ^= 0x20;
        fs::write(&path, &flipped).unwrap();

        assert_eq!(blobs.write(bytes).unwrap(), hash);
        assert!(
            blobs.read(&hash).is_err(),
            "the write trusted the file's length, the read still finds the flip"
        );
        assert_eq!(blobs.repair(bytes).unwrap(), hash);
        assert_eq!(blobs.read(&hash).unwrap(), bytes, "the repair replaced it");
        assert_eq!(count_blob_files(blobs.root()), 1, "no temp file is left");

        // A repair of a sound blob leaves the file alone.
        let mtime = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(blobs.repair(bytes).unwrap(), hash);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), mtime);
    }

    /// This thread's `rchar` (`/proc/thread-self/io`), the bytes its `read`
    /// calls returned, and the length of the counter's own text, which one
    /// `read` returned and the next count includes.
    #[cfg(target_os = "linux")]
    fn thread_rchar() -> (u64, u64) {
        use std::io::Read;
        let mut file = fs::File::open("/proc/thread-self/io").unwrap();
        let mut text = [0u8; 4096];
        let n = file.read(&mut text).unwrap();
        let rchar = std::str::from_utf8(&text[..n])
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("rchar:"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        (rchar, n as u64)
    }

    /// The bytes this thread read while `f` ran, as the kernel counts them.
    #[cfg(target_os = "linux")]
    fn bytes_read_by(f: impl FnOnce()) -> u64 {
        let (before, own) = thread_rchar();
        f();
        let (after, _) = thread_rchar();
        after - before - own
    }

    /// A write that finds its blob stored reads none of the file: a message
    /// ingested again (Gmail's All Mail beside its folder, a server-side
    /// move, a mailbox whose UIDVALIDITY changed) costs a `stat` per blob,
    /// whatever the size of its attachments.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_write_that_finds_its_blob_stored_reads_none_of_it() {
        let (_dir, blobs, _store) = fixture();
        let bytes = vec![7u8; 1 << 20];
        let hash = blobs.write(&bytes).unwrap();

        let read = bytes_read_by(|| assert_eq!(blobs.write(&bytes).unwrap(), hash));
        assert_eq!(read, 0, "a dedup hit of write read {read} bytes");
        // Two copies of one blob are one write, which runs on this thread.
        let read = bytes_read_by(|| {
            for written in blobs.write_many(&[&bytes, &bytes]) {
                assert_eq!(written.unwrap(), hash);
            }
        });
        assert_eq!(read, 0, "a dedup hit of write_many read {read} bytes");
        // The counter sees a read of the blob.
        let read = bytes_read_by(|| assert_eq!(blobs.read(&hash).unwrap(), bytes));
        assert!(read >= bytes.len() as u64, "read counted {read} bytes");
    }

    /// A batch comes back in its own order, one hash per item, and bytes
    /// that appear twice in it are one file written once.
    #[test]
    fn write_many_answers_in_order_and_writes_each_blob_once() {
        let dir = tempdir().unwrap();
        let (blobs, log) = BlobStore::recording(dir.path().join("blobs"));
        let items: Vec<Vec<u8>> = (0..40)
            .map(|i| format!("blob number {}", i % 30).into_bytes())
            .collect();
        let slices: Vec<&[u8]> = items.iter().map(Vec::as_slice).collect();

        let hashes: Vec<BlobHash> = blobs
            .write_many(&slices)
            .into_iter()
            .map(Result::unwrap)
            .collect();

        for (bytes, hash) in items.iter().zip(&hashes) {
            assert_eq!(*hash, BlobHash::of(bytes));
            assert_eq!(blobs.read(hash).unwrap(), *bytes);
        }
        assert_eq!(count_blob_files(blobs.root()), 30, "no temp file is left");
        let events = log.lock().unwrap();
        let synced = events
            .iter()
            .filter(|e| matches!(e, DurabilityEvent::Synced(_)))
            .count();
        assert_eq!(synced, 30, "each distinct blob is synced once: {events:?}");
    }

    /// Every blob of a batch is synced, then renamed into place, and both
    /// have happened by the time the batch returns.
    #[test]
    fn write_many_syncs_each_blob_before_renaming_it() {
        let dir = tempdir().unwrap();
        let (blobs, log) = BlobStore::recording(dir.path().join("blobs"));
        let items: Vec<Vec<u8>> = (0..25).map(|i| vec![i as u8; 1000 + i]).collect();
        let slices: Vec<&[u8]> = items.iter().map(Vec::as_slice).collect();

        let hashes: Vec<BlobHash> = blobs
            .write_many(&slices)
            .into_iter()
            .map(Result::unwrap)
            .collect();

        let events = log.lock().unwrap().clone();
        for hash in &hashes {
            let synced = events
                .iter()
                .position(|e| *e == DurabilityEvent::Synced(hash.clone()));
            let renamed = events
                .iter()
                .position(|e| *e == DurabilityEvent::Renamed(hash.clone()));
            match (synced, renamed) {
                (Some(s), Some(r)) => assert!(s < r, "{hash} renamed before it was synced"),
                _ => panic!("{hash} was not both synced and renamed: {events:?}"),
            }
        }
    }

    /// The first fan-out level of `hash`, relative to the root (`ab`).
    fn top_of(hash: &BlobHash) -> PathBuf {
        PathBuf::from(&hash.as_str()[0..2])
    }

    /// Where `event` sits in `events`, failing the test when it is absent.
    fn at(events: &[DurabilityEvent], event: &DurabilityEvent) -> usize {
        events
            .iter()
            .position(|e| e == event)
            .unwrap_or_else(|| panic!("no {event:?} in {events:?}"))
    }

    /// A new blob's directory is synced after its rename, by the time
    /// `write` returns, and so are the root and `ab`, whose entries for the
    /// `ab` and `ab/cd` the write created would otherwise be lost with the
    /// blob under them.
    #[test]
    fn a_write_syncs_the_directory_of_a_new_blob_after_its_rename() {
        let dir = tempdir().unwrap();
        let (blobs, log) = BlobStore::recording(dir.path().join("blobs"));

        let hash = blobs.write(b"a new body").unwrap();

        let events = log.lock().unwrap().clone();
        let renamed = at(&events, &DurabilityEvent::Renamed(hash.clone()));
        let dir_synced = at(
            &events,
            &DurabilityEvent::DirSynced(DurabilityEvent::dir_of(&hash)),
        );
        assert!(
            renamed < dir_synced,
            "directory synced before the rename: {events:?}"
        );
        at(&events, &DurabilityEvent::DirSynced(top_of(&hash)));
        at(&events, &DurabilityEvent::DirSynced(PathBuf::new()));
    }

    /// A level that existed before the write has no parent synced for it:
    /// only the levels the write created cost a sync of their parent.
    #[test]
    fn a_write_syncs_the_parent_of_only_the_levels_it_created() {
        let dir = tempdir().unwrap();
        let (blobs, log) = BlobStore::recording(dir.path().join("blobs"));

        // `ab/cd` exists: the blob's own directory is the only sync.
        let first = BlobHash::of(b"into an existing ab/cd");
        fs::create_dir_all(blobs.path_for(&first).parent().unwrap()).unwrap();
        blobs.write(b"into an existing ab/cd").unwrap();
        let events = std::mem::take(&mut *log.lock().unwrap());
        let dirs: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, DurabilityEvent::DirSynced(_)))
            .collect();
        assert_eq!(
            dirs,
            [&DurabilityEvent::DirSynced(DurabilityEvent::dir_of(&first))],
            "{events:?}"
        );

        // `ab` exists, `ab/cd` is new: `ab` is synced, the root is not.
        let second = BlobHash::of(b"into an existing ab only");
        fs::create_dir_all(blobs.root().join(top_of(&second))).unwrap();
        blobs.write(b"into an existing ab only").unwrap();
        let events = std::mem::take(&mut *log.lock().unwrap());
        let dirs: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, DurabilityEvent::DirSynced(_)))
            .collect();
        assert_eq!(dirs.len(), 2, "{events:?}");
        at(
            &events,
            &DurabilityEvent::DirSynced(DurabilityEvent::dir_of(&second)),
        );
        at(&events, &DurabilityEvent::DirSynced(top_of(&second)));
    }

    /// Every new blob of a batch has its directory synced after its rename,
    /// and every `ab` and `ab/cd` the batch created has its parent synced,
    /// all before `write_many` returns.
    #[test]
    fn write_many_syncs_the_directory_of_each_new_blob_after_its_rename() {
        let dir = tempdir().unwrap();
        let (blobs, log) = BlobStore::recording(dir.path().join("blobs"));
        let items: Vec<Vec<u8>> = (0..25).map(|i| vec![i as u8; 700 + i]).collect();
        let slices: Vec<&[u8]> = items.iter().map(Vec::as_slice).collect();

        let hashes: Vec<BlobHash> = blobs
            .write_many(&slices)
            .into_iter()
            .map(Result::unwrap)
            .collect();

        let events = log.lock().unwrap().clone();
        for hash in &hashes {
            let renamed = at(&events, &DurabilityEvent::Renamed(hash.clone()));
            let dir = DurabilityEvent::DirSynced(DurabilityEvent::dir_of(hash));
            assert!(
                events[renamed..].contains(&dir),
                "{hash}'s directory was not synced after its rename: {events:?}"
            );
            at(&events, &DurabilityEvent::DirSynced(top_of(hash)));
        }
        at(&events, &DurabilityEvent::DirSynced(PathBuf::new()));
    }

    /// A write that finds its blob stored syncs nothing, file or directory.
    #[test]
    fn a_write_that_finds_its_blob_stored_syncs_no_directory() {
        let dir = tempdir().unwrap();
        let (blobs, log) = BlobStore::recording(dir.path().join("blobs"));
        let bytes = b"already stored";
        let hash = blobs.write(bytes).unwrap();
        log.lock().unwrap().clear();

        assert_eq!(blobs.write(bytes).unwrap(), hash);
        for written in blobs.write_many(&[bytes.as_slice(), bytes]) {
            assert_eq!(written.unwrap(), hash);
        }
        assert_eq!(blobs.repair(bytes).unwrap(), hash);

        let events = log.lock().unwrap().clone();
        assert!(events.is_empty(), "a dedup hit synced: {events:?}");
    }

    /// A repair that replaces a corrupt blob syncs its directory after the
    /// rename, as a new write does.
    #[test]
    fn a_repair_syncs_the_directory_of_the_blob_it_replaces() {
        let dir = tempdir().unwrap();
        let (blobs, log) = BlobStore::recording(dir.path().join("blobs"));
        let bytes = b"trustworthy bytes";
        let hash = blobs.write(bytes).unwrap();
        fs::write(blobs.path_for(&hash), b"trustworthy bytez").unwrap();
        log.lock().unwrap().clear();

        assert_eq!(blobs.repair(bytes).unwrap(), hash);

        let events = log.lock().unwrap().clone();
        let renamed = at(&events, &DurabilityEvent::Renamed(hash.clone()));
        let dir_synced = at(
            &events,
            &DurabilityEvent::DirSynced(DurabilityEvent::dir_of(&hash)),
        );
        assert!(renamed < dir_synced, "{events:?}");
    }

    /// A directory sync that fails fails the write of the blob it was for,
    /// through `write` and through `write_many`, and only that blob's.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_directory_sync_fails_the_write() {
        let dir = tempdir().unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        let doomed = b"a blob whose directory cannot sync".as_slice();
        let hash = BlobHash::of(doomed);
        let held = blobs.path_for(&hash).parent().unwrap().to_path_buf();
        fs::create_dir_all(&held).unwrap();
        let _failing = durability::fail_dir_syncs(&held);

        let err = blobs.write(doomed).unwrap_err();
        assert!(
            format!("{err:#}").contains("syncing blob directory"),
            "{err:#}"
        );

        // The renamed file is not removed: a concurrent dedup hit may
        // already hold it. A batch's other blobs still succeed.
        fs::remove_file(blobs.path_for(&hash)).unwrap();
        let results = blobs.write_many(&[b"one".as_slice(), doomed, b"two"]);
        assert!(results[0].is_ok(), "{results:?}");
        assert!(results[1].is_err(), "{results:?}");
        assert!(results[2].is_ok(), "{results:?}");
    }

    /// Two distinct byte strings whose blobs share their `ab/cd` directory.
    fn two_in_one_directory() -> (Vec<u8>, Vec<u8>) {
        let mut seen: std::collections::HashMap<String, Vec<u8>> = std::collections::HashMap::new();
        for i in 0u32.. {
            let bytes = format!("blob {i}").into_bytes();
            let prefix = BlobHash::of(&bytes).as_str()[0..4].to_string();
            if let Some(other) = seen.insert(prefix, bytes.clone()) {
                return (other, bytes);
            }
        }
        unreachable!("no two of 2^32 hashes share four hex digits")
    }

    /// A writer that finds an `ab/cd` another writer has just created, before
    /// that one has synced the parents of the levels it created, syncs them
    /// itself before returning: its row may commit before the other's.
    #[test]
    fn a_write_into_levels_another_writer_created_syncs_their_parents_before_returning() {
        let dir = tempdir().unwrap();
        let (blobs, log) = BlobStore::recording(dir.path().join("blobs"));
        let (first, second) = two_in_one_directory();
        let hash = BlobHash::of(&first);
        let level = blobs.root().join(DurabilityEvent::dir_of(&hash));
        let (stopped, release) = durability::hold(durability::Stage::Created, &level);

        let events = std::thread::scope(|scope| {
            let a = scope.spawn(|| blobs.write(&first));
            // A has created `ab` and `ab/cd` and synced nothing yet.
            durability::wait_until_stopped(&stopped, "the writer creating ab/cd");
            let b = blobs.write(&second);
            let events = log.lock().unwrap().clone();
            release.send(()).unwrap();
            a.join().unwrap().unwrap();
            b.unwrap();
            events
        });

        at(&events, &DurabilityEvent::DirSynced(top_of(&hash)));
        at(&events, &DurabilityEvent::DirSynced(PathBuf::new()));
    }

    /// A writer that looked for `ab/cd` before another writer created it, and
    /// finds it there once it looks, owes the parents' syncs all the same:
    /// it reads the noted levels after its look, never before.
    #[test]
    fn a_write_that_finds_a_level_created_during_its_look_syncs_its_parents() {
        let dir = tempdir().unwrap();
        let (blobs, log) = BlobStore::recording(dir.path().join("blobs"));
        let (first, second) = two_in_one_directory();
        let hash = BlobHash::of(&first);
        let level = blobs.root().join(DurabilityEvent::dir_of(&hash));

        let events = std::thread::scope(|scope| {
            // B is about to look at `ab/cd`, which does not exist yet.
            let (b_stopped, b_release) = durability::hold(durability::Stage::Scanning, &level);
            let b = scope.spawn(|| blobs.write(&second));
            durability::wait_until_stopped(&b_stopped, "the writer looking at ab/cd");
            // A creates `ab` and `ab/cd` and stops before any sync.
            let (a_stopped, a_release) = durability::hold(durability::Stage::Created, &level);
            let a = scope.spawn(|| blobs.write(&first));
            durability::wait_until_stopped(&a_stopped, "the writer creating ab/cd");
            b_release.send(()).unwrap();
            b.join().unwrap().unwrap();
            let events = log.lock().unwrap().clone();
            a_release.send(()).unwrap();
            a.join().unwrap().unwrap();
            events
        });

        at(&events, &DurabilityEvent::DirSynced(top_of(&hash)));
        at(&events, &DurabilityEvent::DirSynced(PathBuf::new()));
    }

    /// A write that finds its blob stored under a level whose parent is still
    /// owed a sync (its creator's sync failed) makes that sync before it
    /// returns, since its row may commit next.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_dedup_hit_under_a_level_still_owed_its_parent_sync_makes_it() {
        let dir = tempdir().unwrap();
        let (blobs, log) = BlobStore::recording(dir.path().join("blobs"));
        let (first, _) = two_in_one_directory();
        let hash = BlobHash::of(&first);
        let top = blobs.root().join(top_of(&hash));
        fs::create_dir_all(&top).unwrap();
        {
            let _failing = durability::fail_dir_syncs(&top);
            assert!(blobs.write(&first).is_err());
        }
        assert!(blobs.path_for(&hash).is_file());
        log.lock().unwrap().clear();

        blobs.write(&first).unwrap();
        let events = std::mem::take(&mut *log.lock().unwrap());
        at(&events, &DurabilityEvent::DirSynced(top_of(&hash)));

        // Made once, the sync is owed no more.
        blobs.write(&first).unwrap();
        let events = log.lock().unwrap().clone();
        assert!(events.is_empty(), "a second dedup hit synced: {events:?}");
    }

    /// A level whose parent failed to sync is still owed that sync: the next
    /// writer through it makes it, and once made it costs no writer again.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_level_whose_parent_sync_failed_has_it_synced_by_the_next_writer() {
        let dir = tempdir().unwrap();
        let (blobs, log) = BlobStore::recording(dir.path().join("blobs"));
        let (first, second) = two_in_one_directory();
        let hash = BlobHash::of(&first);
        let top = blobs.root().join(top_of(&hash));
        fs::create_dir_all(&top).unwrap();
        {
            let _failing = durability::fail_dir_syncs(&top);
            let err = blobs.write(&first).unwrap_err();
            assert!(
                format!("{err:#}").contains("syncing blob directory"),
                "{err:#}"
            );
        }
        log.lock().unwrap().clear();

        blobs.write(&second).unwrap();
        let events = std::mem::take(&mut *log.lock().unwrap());
        at(&events, &DurabilityEvent::DirSynced(top_of(&hash)));

        fs::remove_file(blobs.path_for(&hash)).unwrap();
        blobs.write(&first).unwrap();
        let events = log.lock().unwrap().clone();
        let dirs: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, DurabilityEvent::DirSynced(_)))
            .collect();
        assert_eq!(
            dirs,
            [&DurabilityEvent::DirSynced(DurabilityEvent::dir_of(&hash))],
            "{events:?}"
        );
    }

    /// A batch whose blobs cannot be written answers an error for each of
    /// them, the duplicates included.
    #[test]
    fn write_many_answers_an_error_for_every_blob_it_could_not_write() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("blobs");
        fs::write(&root, b"a file where the blob root should be").unwrap();
        let blobs = BlobStore::new(&root);

        let results = blobs.write_many(&[b"one".as_slice(), b"two", b"one"]);

        assert_eq!(results.len(), 3);
        assert!(results.iter().all(Result::is_err), "{results:?}");
    }

    #[test]
    fn missing_blob_fails_the_read() {
        let (_dir, blobs, _store) = fixture();
        let hash = BlobHash::of(b"never written");
        assert!(!blobs.contains(&hash));
        assert!(blobs.read(&hash).is_err());
    }

    #[test]
    fn interrupted_write_leaves_nothing_visible() {
        let (_dir, blobs, _store) = fixture();
        let bytes = b"a large attachment";
        let hash = BlobHash::of(bytes);

        // Simulate a crash between "temp file created" and "renamed into
        // place": half the payload sits in a temp sibling of the final name.
        let dir = blobs.path_for(&hash).parent().unwrap().to_path_buf();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!(".{hash}.tmp.4242.0")), &bytes[..4]).unwrap();

        assert!(
            !blobs.contains(&hash),
            "a partial write must not be visible"
        );
        assert!(blobs.read(&hash).is_err());

        // The retry completes normally and the blob reads back whole.
        assert_eq!(blobs.write(bytes).unwrap(), hash);
        assert_eq!(blobs.read(&hash).unwrap(), bytes);
    }

    #[test]
    fn refcount_lifecycle_unlinks_only_at_zero() {
        let (_dir, blobs, store) = fixture();
        let conn = store.conn();
        let bytes = b"shared attachment";
        let hash = blobs.write(bytes).unwrap();

        assert_eq!(
            refcount(conn, &hash).unwrap(),
            0,
            "write takes no reference"
        );

        assert_eq!(blobs.acquire(conn, &hash, bytes.len() as u64).unwrap(), 1);
        assert_eq!(blobs.acquire(conn, &hash, bytes.len() as u64).unwrap(), 2);
        assert_eq!(size(conn, &hash).unwrap(), Some(bytes.len() as u64));

        assert!(blobs.release(conn, &hash).unwrap().paths().is_empty());
        assert_eq!(refcount(conn, &hash).unwrap(), 1);
        assert!(
            blobs.contains(&hash),
            "a blob with references left must survive"
        );

        let unreferenced = blobs.release(conn, &hash).unwrap();
        assert_eq!(unreferenced.paths(), [blobs.path_for(&hash)]);
        assert!(blobs.contains(&hash), "the release itself unlinks nothing");
        unreferenced.remove();
        assert!(!blobs.contains(&hash), "the last release's file is removed");
        assert_eq!(refcount(conn, &hash).unwrap(), 0);
        assert_eq!(
            size(conn, &hash).unwrap(),
            None,
            "the row goes with the file"
        );
    }

    #[test]
    fn releasing_an_unreferenced_blob_is_a_no_op() {
        let (_dir, blobs, store) = fixture();
        let hash = blobs.write(b"orphan").unwrap();

        let unreferenced = blobs.release(store.conn(), &hash).unwrap();
        assert!(unreferenced.paths().is_empty());
        unreferenced.remove();
        assert!(
            blobs.contains(&hash),
            "releasing a blob nobody acquired must not unlink it"
        );
    }

    /// PERSO-185: a release that rolls back keeps the file its restored
    /// reference reads.
    #[test]
    fn release_rolls_back_with_its_file_on_disk() {
        let (_dir, blobs, store) = fixture();
        let hash = blobs.write(b"body").unwrap();
        blobs.acquire(store.conn(), &hash, 4).unwrap();

        let tx = store.conn().unchecked_transaction().unwrap();
        let unreferenced = blobs.release(&tx, &hash).unwrap();
        assert_eq!(unreferenced.paths().len(), 1);
        tx.rollback().unwrap();

        assert_eq!(refcount(store.conn(), &hash).unwrap(), 1);
        assert_eq!(blobs.read(&hash).unwrap(), b"body");
    }

    #[test]
    fn acquire_rolls_back_with_the_row_that_referenced_it() {
        let (_dir, blobs, store) = fixture();
        let bytes = b"raw rfc822";
        let hash = blobs.write(bytes).unwrap();

        let tx = store.conn().unchecked_transaction().unwrap();
        tx.execute(
            "INSERT INTO messages (account, mailbox, uid, message_id, raw_blob)
             VALUES ('alice', 'inbox', 1, '<m@example.com>', ?1)",
            [hash.as_str()],
        )
        .unwrap();
        blobs.acquire(&tx, &hash, bytes.len() as u64).unwrap();
        tx.rollback().unwrap();

        let rows: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 0);
        assert_eq!(
            refcount(store.conn(), &hash).unwrap(),
            0,
            "the reference must roll back with its row"
        );
        assert!(
            blobs.contains(&hash),
            "the file survives a rollback as an orphan, never a hole"
        );
    }

    #[test]
    fn refcount_never_goes_negative() {
        let (_dir, blobs, store) = fixture();
        let hash = blobs.write(b"bytes").unwrap();
        blobs.acquire(store.conn(), &hash, 5).unwrap();

        assert_eq!(blobs.release(store.conn(), &hash).unwrap().paths().len(), 1);
        assert!(blobs
            .release(store.conn(), &hash)
            .unwrap()
            .paths()
            .is_empty());
        assert_eq!(refcount(store.conn(), &hash).unwrap(), 0);
    }
}
