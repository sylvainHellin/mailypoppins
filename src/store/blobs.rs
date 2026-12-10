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

use anyhow::{anyhow, Context, Result};
use log::warn;
use rusqlite::Connection;
use sha2::{Digest, Sha256};

use crate::timing::TimingSpan;

/// Distinguishes concurrent temp files inside one process; the pid separates
/// processes.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
    #[cfg(test)]
    log: Option<DurabilityLog>,
}

/// How many threads [`BlobStore::write_many`] writes with at most, its
/// caller's included: enough for a sync batch's blobs (three or four per
/// message, twenty messages) to wait on the disk in a few rounds, few enough
/// that a batch of large attachments does not hold that many buffers in
/// flight at once.
pub const MAX_WRITERS: usize = 16;

/// One step of a blob write, as a [`BlobStore::recording`] store notes it;
/// `Committed` is for a test's own commit hook to note beside them, with the
/// `messages` rows the commit wrote.
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DurabilityEvent {
    Synced(BlobHash),
    Renamed(BlobHash),
    Committed(Vec<i64>),
}

/// The events a [`BlobStore::recording`] store notes, in order.
#[cfg(test)]
pub(crate) type DurabilityLog = std::sync::Arc<std::sync::Mutex<Vec<DurabilityEvent>>>;

impl BlobStore {
    /// A store rooted at `root` (the directory that holds the `ab/cd/` fan-out).
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            #[cfg(test)]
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
    /// Dedup checks the file already under the name: one that holds exactly
    /// `bytes` ([`holds_exactly`]) returns the same hash and is not touched,
    /// so writing identical bytes twice touches the disk once. Any other file
    /// under the name (truncated, flipped, unreadable) is corrupt and is
    /// replaced, so a write of the right bytes repairs it. The write itself
    /// goes to a `.tmp` sibling in the destination directory (same
    /// filesystem, so the rename is atomic) and is fsynced before the rename,
    /// so a crash mid-write can never leave a truncated blob under its final,
    /// content-addressed name.
    ///
    /// This does not take a reference; call [`BlobStore::acquire`] in the
    /// transaction that writes the row holding the hash.
    pub fn write(&self, bytes: &[u8]) -> Result<BlobHash> {
        let hash = BlobHash::of(bytes);
        self.write_hashed(&hash, bytes)?;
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
    /// still synced before its rename, and every one of them has been both by
    /// the time this returns, so a caller commits the rows that reference
    /// them only after the call, exactly as it does after [`BlobStore::write`].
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
        let write_one = |i: usize| self.write_hashed(&hashes[i], items[i]);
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
    /// already holds them.
    fn write_hashed(&self, hash: &BlobHash, bytes: &[u8]) -> Result<()> {
        let mut span = TimingSpan::with_context("blob_write", format!("{} bytes", bytes.len()));

        let final_path = self.path_for(hash);
        if holds_exactly(&final_path, bytes) {
            span.mark("deduped");
            return Ok(());
        }

        let dir = final_path
            .parent()
            .ok_or_else(|| anyhow!("blob path {} has no parent", final_path.display()))?;
        crate::config::create_private_dir_all(dir)
            .with_context(|| format!("creating blob directory {}", dir.display()))?;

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
            #[cfg(test)]
            self.record(DurabilityEvent::Synced(hash.clone()));
            fs::rename(&tmp, &final_path).with_context(|| {
                format!("renaming {} to {}", tmp.display(), final_path.display())
            })?;
            #[cfg(test)]
            self.record(DurabilityEvent::Renamed(hash.clone()));
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        write_result?;

        span.mark("written");
        Ok(())
    }

    /// A store that notes every blob it syncs and renames, in the order it
    /// does, for a test that checks what comes before a commit.
    #[cfg(test)]
    pub(crate) fn recording(root: impl Into<PathBuf>) -> (Self, DurabilityLog) {
        let log = DurabilityLog::default();
        let mut store = Self::new(root);
        store.log = Some(log.clone());
        (store, log)
    }

    #[cfg(test)]
    fn record(&self, event: DurabilityEvent) {
        if let Some(log) = &self.log {
            log.lock().unwrap().push(event);
        }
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
        conn.execute(
            "INSERT INTO blobs (hash, size, refcount) VALUES (?1, ?2, 1)
             ON CONFLICT (hash) DO UPDATE SET refcount = refcount + 1",
            (hash.as_str(), size as i64),
        )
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
            .execute(
                "UPDATE blobs SET refcount = refcount - 1 WHERE hash = ?1 AND refcount > 0",
                [hash.as_str()],
            )
            .with_context(|| format!("releasing blob {hash}"))?;
        if updated == 0 {
            warn!("[store] release of unreferenced blob {hash} ignored");
            return Ok(Unreferenced::default());
        }
        if refcount(conn, hash)? > 0 {
            return Ok(Unreferenced::default());
        }
        conn.execute("DELETE FROM blobs WHERE hash = ?1", [hash.as_str()])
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

/// The current refcount of `hash`; `0` when the store has no row for it.
pub fn refcount(conn: &Connection, hash: &BlobHash) -> Result<i64> {
    let mut stmt = conn.prepare("SELECT refcount FROM blobs WHERE hash = ?1")?;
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

    /// A file under the blob's name whose bytes no longer hash to it, of the
    /// same length (a flipped byte) or shorter (a truncation), is replaced by
    /// a write of the right bytes instead of being trusted as a dedup hit.
    #[test]
    fn writing_the_right_bytes_repairs_a_corrupt_blob() {
        let (_dir, blobs, _store) = fixture();
        let bytes = b"trustworthy bytes";
        let hash = blobs.write(bytes).unwrap();
        let path = blobs.path_for(&hash);

        let mut flipped = bytes.to_vec();
        flipped[3] ^= 0x20;
        for corrupt in [flipped, bytes[..5].to_vec(), Vec::new()] {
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
