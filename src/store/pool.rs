//! The per-account read pool (P3b-U4, sized by P1a-U5).
//!
//! `docs/baselines/decisions/read-pool.md` measured the question this module
//! answers: how many read connections one account's runtime holds so that a
//! preview read is not stuck behind a 5000-row listing. It found two; the
//! daemon's main read methods now go through the pool (the decision record
//! lists which, and which still open a store per request), and four clients
//! reading at once queue behind two connections, so
//! [`DEFAULT_READ_POOL_SIZE`] is four. The
//! writer connection is not one of them: a sync transaction must never
//! occupy a read slot.
//!
//! ## Why a pool of whole connections and not one shared connection
//!
//! `rusqlite::Connection` is `Send` but not `Sync`, which
//! `.agents/plans/preview-latency.md` records twice. A connection cannot be parked
//! behind a shared reference and used from several tasks; it can only be
//! *moved* to whoever is reading right now and moved back afterwards, which is
//! why a checkout is a guard ([`PooledRead`]) rather than a borrow.
//!
//! The measurement's own prototype pinned each connection to a dedicated thread
//! and dispatched jobs to it over a channel. This one hands the connection to
//! the calling thread instead, because the signature the plan fixes,
//! `read_conn(&self) -> PooledRead`, gives the caller a connection rather than
//! taking its query. The property the numbers depend on is the same either way:
//! it is the bound on concurrent readers per account that keeps a preview
//! off the back of a long read, not where the connection lives.
//!
//! ## Why exhaustion is a bounded wait
//!
//! [`ReadPool::get`] blocks on a condition variable until a connection comes
//! back; an error at once would push a retry loop into every caller for a
//! condition that resolves in milliseconds. The wait is bounded by
//! [`READ_WAIT`], though, so a connection that never comes back (a reader
//! stuck in a query, a checkout leaked into a long-lived value) fails the
//! requests behind it with an error that names the store instead of
//! hanging them for good. [`ReadPool::try_get`] is the non-blocking form,
//! for a caller that needs to know rather than wait.
//!
//! ## How a request finds its runtime's pool
//!
//! A daemon method knows its account's store path and nothing of the
//! runtime serving it. Every open pool is therefore registered, for its
//! lifetime, under the identity (device and inode) of the file its
//! connections were opened on, and [`read_store`] looks the file up there:
//! a request reads on a pooled connection when a runtime serves the file,
//! and opens a store of its own only when none does (a one-shot CLI
//! command, a test with no runtime). Keying by the file rather than by the
//! path means a path spelled differently still finds the pool, and a store
//! file replaced under the runtime (a rebuild writes a new file) no longer
//! matches the pool's connections, which still read the old one.
//!
//! Opening a store per request was what this replaces, and it was not only
//! the cost of the open (the validation, about fifty statements): SQLite's
//! unix VFS keeps the descriptor of a closed connection open while another
//! connection of the process holds a lock on the file, and hands it to a
//! later open, so a daemon kept one descriptor per request that had ever
//! run concurrently with another.
//!
//! Every connection is opened through [`Store::open`], so it carries the
//! store's pragmas - WAL, `busy_timeout`, `synchronous = NORMAL`,
//! `foreign_keys = ON` - and its SQL functions (`mp_fold`), and a pool
//! opened over a path that has no store yet creates one, which is how a
//! runtime's first read also brings the account's store into existence.

use std::collections::BTreeMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};

use super::Store;

/// Read connections per account runtime. `docs/baselines/decisions/read-pool.md`
/// chose two when only the runtime read through the pool; with the daemon's
/// main read methods on it, two made four concurrent clients queue (the search-churn soak
/// test's median read at 3.1 to 3.7 times a lone client's) and four does not
/// (1.5 to 2.0). The writer connection is separate and outside the pool.
pub const DEFAULT_READ_POOL_SIZE: usize = 4;

/// How long [`ReadPool::get`] waits for a connection before it gives up. A
/// read holds its connection for milliseconds, the longest (a whole 50k-row
/// mailbox) for under a second, so a wait this long means a connection that
/// is not coming back.
pub const READ_WAIT: Duration = Duration::from_secs(30);

/// How many prepared statements a pooled connection keeps. rusqlite's default
/// of 16 is less than the reads the daemon serves cache between them (the
/// listings, the thread, the bodies, the drafts index, the counts), so a
/// request mix evicted one read's statements before it came round again and
/// it compiled them afresh. A statement costs a few kilobytes.
const STATEMENT_CACHE: usize = 64;

/// A bounded set of read connections over one account's store.
pub struct ReadPool {
    inner: Arc<PoolInner>,
}

/// The shared half, held by the pool and by every checked-out connection so a
/// [`PooledRead`] can hand its connection back after the pool value itself has
/// been dropped.
struct PoolInner {
    /// How many connections exist, checked out or not. Fixed at open time.
    size: usize,
    /// The connections nobody is using. Never longer than `size`.
    idle: Mutex<Vec<Store>>,
    /// Signalled whenever a connection returns to `idle`.
    free: Condvar,
    /// The path the pool was opened with, for an error.
    path: PathBuf,
    /// How long a checkout waits for a connection: [`READ_WAIT`], shorter
    /// only in a test ([`ReadPool::open_with_wait`]).
    wait: Duration,
    /// The file the connections were opened on, which is the pool's key in
    /// [`POOLS`]; `None` when it could not be read, and then the pool is
    /// not registered.
    file: Option<FileId>,
}

/// A file by device and inode: what a connection is open on, whatever path
/// named it.
type FileId = (u64, u64);

/// The identity of the file at `path`, `None` when there is none.
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// The pools open in this process, by the file they read. A dropped pool
/// takes its own entry out; the `Weak` only keeps a registry entry from
/// keeping a pool's connections alive.
static POOLS: Mutex<BTreeMap<FileId, Weak<PoolInner>>> = Mutex::new(BTreeMap::new());

/// Take a lock whose holder may have panicked. A poisoned pool is still a
/// correct pool: the data behind the mutex is a list of connections, and a
/// panic between `pop` and `push` cannot leave one half-moved.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl ReadPool {
    /// Open `size` connections over the store at `store_path`, clamped to at
    /// least one: a pool of zero connections could never serve a read.
    ///
    /// The connections are opened serially, so the first one creates the store
    /// (and validates it) before the rest attach to it.
    pub fn open(store_path: &Path, size: usize) -> Result<Self> {
        Self::open_waiting(store_path, size, READ_WAIT)
    }

    /// [`ReadPool::open`] whose checkouts give up after `wait` rather than
    /// [`READ_WAIT`]: the seam a test exhausts a pool through without
    /// waiting half a minute for every read it fails.
    #[cfg(test)]
    pub(crate) fn open_with_wait(store_path: &Path, size: usize, wait: Duration) -> Result<Self> {
        Self::open_waiting(store_path, size, wait)
    }

    fn open_waiting(store_path: &Path, size: usize, wait: Duration) -> Result<Self> {
        let size = size.max(1);
        let mut idle = Vec::with_capacity(size);
        for _ in 0..size {
            let store = Store::open(store_path).with_context(|| {
                format!(
                    "opening a pooled read connection on {}",
                    store_path.display()
                )
            })?;
            store
                .conn()
                .set_prepared_statement_cache_capacity(STATEMENT_CACHE);
            idle.push(store);
        }
        let inner = Arc::new(PoolInner {
            size,
            idle: Mutex::new(idle),
            free: Condvar::new(),
            path: store_path.to_path_buf(),
            wait,
            file: file_id(store_path),
        });
        if let Some(file) = inner.file {
            lock(&POOLS).insert(file, Arc::downgrade(&inner));
        }
        Ok(ReadPool { inner })
    }

    /// How many connections this pool owns.
    pub fn size(&self) -> usize {
        self.inner.size
    }

    /// Check a connection out, waiting [`READ_WAIT`] at most for one to be
    /// free.
    ///
    /// Blocking only while every connection is out, and then with its
    /// runtime worker handed on ([`checkout`]), so a caller on an async
    /// runtime calls it in place.
    pub fn get(&self) -> Result<PooledRead> {
        self.get_within(self.inner.wait)
    }

    /// [`ReadPool::get`], giving up after `wait`.
    pub fn get_within(&self, wait: Duration) -> Result<PooledRead> {
        checkout(&self.inner, wait)
    }

    /// Check a connection out if one is free right now, `None` if every
    /// connection is out.
    pub fn try_get(&self) -> Option<PooledRead> {
        let store = lock(&self.inner.idle).pop()?;
        Some(PooledRead {
            store: Some(store),
            pool: Arc::clone(&self.inner),
        })
    }
}

impl Drop for ReadPool {
    /// Take the pool out of the registry, unless another pool over the same
    /// file replaced it there: no request borrows a connection of a pool
    /// whose runtime is gone, while a checkout still out keeps its own.
    fn drop(&mut self) {
        let Some(file) = self.inner.file else { return };
        let mut pools = lock(&POOLS);
        let ours = pools
            .get(&file)
            .is_some_and(|entry| Weak::ptr_eq(entry, &Arc::downgrade(&self.inner)));
        if ours {
            pools.remove(&file);
        }
    }
}

/// Check a connection of `pool` out, waiting `wait` at most.
///
/// A free connection is taken at once, for the cost of the lock. Only a
/// checkout that has to wait leaves its runtime worker first
/// ([`crate::blocking::in_place`]): a daemon request borrows on the
/// runtime's thread, and a wait of up to [`READ_WAIT`] there would stall
/// every other task that worker runs. The pool is almost never busy, so
/// the requests pay nothing for that protection, where a hop to the
/// blocking pool on every read cost about 60 µs of a 0.15 ms `message.get`.
fn checkout(pool: &Arc<PoolInner>, wait: Duration) -> Result<PooledRead> {
    if let Some(store) = lock(&pool.idle).pop() {
        return Ok(PooledRead {
            store: Some(store),
            pool: Arc::clone(pool),
        });
    }
    crate::blocking::in_place(|| wait_for(pool, wait))
}

/// [`checkout`] once no connection was free: wait for one to come back,
/// `wait` at most.
fn wait_for(pool: &Arc<PoolInner>, wait: Duration) -> Result<PooledRead> {
    let deadline = Instant::now() + wait;
    let mut idle = lock(&pool.idle);
    loop {
        if let Some(store) = idle.pop() {
            return Ok(PooledRead {
                store: Some(store),
                pool: Arc::clone(pool),
            });
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(anyhow!(
                "every read connection of {} stayed checked out for {wait:?}; a reader is stuck \
                 or holds its connection past its read",
                pool.path.display(),
            ));
        }
        idle = pool
            .free
            .wait_timeout(idle, left)
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .0;
    }
}

impl std::fmt::Debug for ReadPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadPool")
            .field("size", &self.inner.size)
            .field("idle", &lock(&self.inner.idle).len())
            .finish()
    }
}

/// One checked-out read connection, returned to its pool on drop.
///
/// Derefs to the [`rusqlite::Connection`] underneath, so a caller runs its own
/// SQL as it does through [`Store::conn`].
pub struct PooledRead {
    /// `None` only between [`Drop`] taking the store out and the value dying.
    store: Option<Store>,
    pool: Arc<PoolInner>,
}

impl Deref for PooledRead {
    type Target = rusqlite::Connection;

    fn deref(&self) -> &Self::Target {
        self.store
            .as_ref()
            .expect("a checked-out connection is only taken back in Drop")
            .conn()
    }
}

impl PooledRead {
    /// The [`Store`] the connection belongs to, for the store's own read
    /// functions.
    pub fn store(&self) -> &Store {
        self.store
            .as_ref()
            .expect("a checked-out connection is only taken back in Drop")
    }
}

impl Drop for PooledRead {
    fn drop(&mut self) {
        if let Some(store) = self.store.take() {
            lock(&self.pool.idle).push(store);
            // One waiter, because one connection came back.
            self.pool.free.notify_one();
        }
    }
}

/// A store to read from: a connection of the pool of the runtime serving
/// the file, or a store opened for this read alone when no runtime does.
pub enum Reader {
    Pooled(PooledRead),
    Owned(Store),
}

impl Deref for Reader {
    type Target = Store;

    fn deref(&self) -> &Store {
        match self {
            Reader::Pooled(read) => read.store(),
            Reader::Owned(store) => store,
        }
    }
}

/// The store at `path` to read from, on a pooled connection when a pool of
/// this process reads that file.
///
/// A pool's connections are opened, validated and migrated by
/// [`Store::open`] once, when its runtime starts, so a read through one
/// opens nothing; a store opened here pays that open and is closed with the
/// [`Reader`]. A pool all of whose connections stay out longer than
/// [`READ_WAIT`] is an error, not an open beside it: the bound on concurrent
/// readers is the pool's point.
#[track_caller]
pub fn read_store(path: &Path) -> Result<Reader> {
    let file = file_id(path);
    let pool = file.and_then(|file| lock(&POOLS).get(&file).and_then(Weak::upgrade));
    match pool {
        Some(pool) => Ok(Reader::Pooled(checkout(&pool, pool.wait)?)),
        None => Ok(Reader::Owned(Store::open(path)?)),
    }
}

/// Whether a live read pool of this process serves the store file at `path`.
///
/// Such a file was opened, and so validated, by [`Store::open`] when the
/// pool was built, and it is still the same file: the registry is keyed by
/// its identity, so a file rebuilt or replaced since is not served.
pub fn serves(path: &Path) -> bool {
    file_id(path).is_some_and(|file| {
        lock(&POOLS)
            .get(&file)
            .is_some_and(|pool| pool.strong_count() > 0)
    })
}

/// [`read_store`] for a caller that wants only a store that already exists,
/// as [`open_store_in`](super::open_store_in) does: `None` when the file is
/// missing, an error when it cannot be read (a pool that stayed busy past
/// its wait among the reasons), which the caller logs or answers with.
#[track_caller]
pub fn read_existing(path: &Path) -> Result<Option<Reader>> {
    if !path.exists() {
        return Ok(None);
    }
    read_store(path).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pool is bounded by its size, and a checkout returns on drop.
    #[test]
    fn a_pool_is_bounded_and_refills_on_drop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("store.sqlite3");

        let pool = ReadPool::open(&path, 2).expect("a pool opens and creates the store");
        assert_eq!(pool.size(), 2);
        assert!(
            path.exists(),
            "the first pooled connection created the store"
        );

        let first = pool.try_get().expect("one");
        let second = pool.try_get().expect("two");
        assert!(pool.try_get().is_none(), "a pool of two hands out two");
        drop(second);
        assert!(pool.try_get().is_some(), "a dropped checkout comes back");
        drop(first);
    }

    /// A pooled connection carries the store's pragmas, `busy_timeout`
    /// included: it is a [`Store::open`] connection and not a bare
    /// `Connection::open`.
    #[test]
    fn a_pooled_connection_carries_the_stores_pragmas() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("store.sqlite3");
        let pool = ReadPool::open(&path, 1).expect("a pool opens");
        let read = pool.get().expect("the one connection is free");

        let journal: String = read
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .expect("journal_mode is readable");
        assert!(journal.eq_ignore_ascii_case("wal"), "got {journal}");

        let busy: i64 = read
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .expect("busy_timeout is readable");
        assert!(busy > 0, "a pooled connection waits on a busy writer");

        let foreign_keys: i64 = read
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .expect("foreign_keys is readable");
        assert_eq!(foreign_keys, 1);
    }

    /// A checkout waits for a busy pool a bounded time and then says why it
    /// gave up, rather than hanging its request for good behind a
    /// connection that never comes back.
    #[test]
    fn a_checkout_gives_up_on_a_pool_that_stays_busy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pool = ReadPool::open(&dir.path().join("store.sqlite3"), 1).expect("a pool opens");
        let held = pool.get().expect("the one connection is free");

        let started = std::time::Instant::now();
        let refused = pool
            .get_within(Duration::from_millis(50))
            .err()
            .expect("a pool whose one connection stays out cannot serve");
        assert!(started.elapsed() >= Duration::from_millis(50));
        let message = format!("{refused:#}");
        assert!(message.contains("checked out"), "{message}");
        assert!(message.contains("store.sqlite3"), "{message}");

        drop(held);
        assert!(pool.get_within(Duration::from_millis(50)).is_ok());
    }

    /// A store file replaced under a live pool (a rebuild or a restore
    /// writes a new file at the same path) is not served by that pool, whose
    /// connections still read the old file: the read opens the new file.
    #[test]
    fn a_replaced_store_file_is_not_served_by_the_old_pool() {
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("account");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("store.sqlite3");
        let pool = ReadPool::open(&path, 1).expect("a pool opens");
        assert!(serves(&path), "the pool serves the file it opened");

        // The old file, its WAL and its shm move away together, and a new
        // store is written where it was.
        std::fs::rename(&dir, root.path().join("account.old")).unwrap();
        std::fs::create_dir(&dir).unwrap();
        drop(Store::open(&path).expect("a new store at the same path"));

        assert!(!serves(&path), "the old pool reads the old file");
        let reader = read_store(&path).expect("the new file opens");
        assert!(
            matches!(reader, Reader::Owned(_)),
            "a read of the new file borrowed the old file's pool"
        );
        drop(reader);
        drop(pool);
    }

    /// Two pools over one file (an account removed and added again while a
    /// read of the old runtime is still out): dropping the older one leaves
    /// the newer one registered, and reads borrow it.
    #[test]
    fn dropping_the_older_of_two_pools_keeps_the_newer_registered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("store.sqlite3");
        let older = ReadPool::open(&path, 1).expect("the older pool opens");
        let newer = ReadPool::open(&path, 1).expect("the newer pool opens");
        drop(older);

        assert!(serves(&path), "the newer pool still serves the file");
        let reader = read_store(&path).expect("a read of the file");
        assert!(
            matches!(reader, Reader::Pooled(_)),
            "the read opened a store beside the newer pool"
        );
        assert!(
            newer.try_get().is_none(),
            "the read borrowed the newer pool's one connection"
        );
        drop(reader);
        assert!(newer.try_get().is_some());
    }

    /// A second path to the same file (a symlinked directory) finds the
    /// pool: the registry is keyed by the file, not by how it is named.
    #[test]
    fn a_second_path_to_the_same_file_finds_the_pool() {
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("account");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("store.sqlite3");
        let link = root.path().join("linked");
        std::os::unix::fs::symlink(&dir, &link).unwrap();
        let other = link.join("store.sqlite3");
        let pool = ReadPool::open(&path, 1).expect("a pool opens");

        assert!(serves(&other), "the other path names the pool's file");
        let reader = read_store(&other).expect("a read through the other path");
        assert!(
            matches!(reader, Reader::Pooled(_)),
            "a read through the other path opened a store of its own"
        );
        assert!(
            pool.try_get().is_none(),
            "it borrowed the pool's connection"
        );
    }

    /// Whether a task beside a checkout that waits 300 ms for `pool` ran
    /// while it waited, on the one worker of a multi-thread runtime as the
    /// daemon's requests run: the checkout runs in a task of its own and
    /// reads the flag as soon as it returns, before its task yields.
    fn ran_beside_a_busy_checkout(pool: Arc<ReadPool>) -> bool {
        use std::sync::atomic::{AtomicBool, Ordering};
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            tokio::spawn(async move {
                let ran = Arc::new(AtomicBool::new(false));
                let flag = Arc::clone(&ran);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    flag.store(true, Ordering::SeqCst);
                });
                let refused = pool.get_within(Duration::from_millis(300));
                let ran = ran.load(Ordering::SeqCst);
                assert!(refused.is_err(), "the one connection stayed out");
                ran
            })
            .await
            .expect("the checkout's task finished")
        })
    }

    /// A checkout that finds every connection out waits with its runtime
    /// worker handed on: the task beside it runs. Every borrow of the daemon
    /// goes through this checkout, so this is the protection of all of them.
    #[test]
    fn a_busy_pool_checkout_leaves_the_runtime_worker_free() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pool = Arc::new(ReadPool::open(&dir.path().join("store.sqlite3"), 1).unwrap());
        let held = pool.try_get().expect("the one connection is free");
        assert!(
            ran_beside_a_busy_checkout(pool),
            "a checkout held the runtime's worker while it waited"
        );
        drop(held);
    }

    /// A current-thread runtime, which the CLI's reads run on, refuses to
    /// hand its one thread on: a checkout there waits in place rather than
    /// panicking, and gets the connection once it comes back.
    #[test]
    fn a_busy_pool_checkout_on_a_current_thread_runtime_waits_in_place() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pool = Arc::new(ReadPool::open(&dir.path().join("store.sqlite3"), 1).unwrap());
        let held = pool.try_get().expect("the one connection is free");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let refused = runtime.block_on(async { pool.get_within(Duration::from_millis(20)) });
        assert!(refused.is_err(), "the one connection stayed out");
        drop(held);
        let read = runtime.block_on(async { pool.get_within(Duration::from_millis(20)) });
        assert!(read.is_ok(), "the connection came back");
    }

    /// Zero is not a pool: it is clamped to one connection.
    #[test]
    fn a_size_below_one_is_clamped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pool = ReadPool::open(&dir.path().join("store.sqlite3"), 0).expect("a pool opens");
        assert_eq!(pool.size(), 1);
        assert!(pool.try_get().is_some());
    }
}
