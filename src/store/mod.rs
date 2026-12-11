//! Per-account SQLite store.
//!
//! One `store.sqlite3` per account directory, opened in WAL mode with a 5 s
//! busy timeout and `synchronous = NORMAL`. The file is a cache in front of
//! IMAP rather than a system of record (with one exception, the `outbox`
//! below), so there is no migrator: a version mismatch, a failed
//! `integrity_check` or a file that cannot be opened as a database is dropped
//! and rebuilt, with a log line and no user-visible error. The next sync
//! refills it. The `integrity_check` behind that contract is a full walk of
//! the file, so it runs once per file per process (see [`INTEGRITY_CHECKED`])
//! rather than on every open.
//!
//! ## What survives a rebuild
//!
//! "A cache" is true of every table but one, so the rebuild is not quite an
//! empty file (#0066, implemented in [`rebuild`]):
//!
//! - `messages`, `message_blobs`, `messages_fts`, `messages_fts_tri`,
//!   `mailboxes`, `sync_cursors`, `drafts`, `pending_ops` and `meta` are
//!   dropped. The server holds the first six back, the drafts directory on
//!   disk is truth for `drafts`,
//!   `pending_ops` is shape only so far (#0039), and `meta` is stamped afresh
//!   by [`schema::create`].
//! - `outbox` is carried: every row still in `pending_send`,
//!   `sent_pending_append` or `failed` is read out of the old file before it
//!   is deleted and written into the new one, with its raw RFC822 blob
//!   reference. It is the record of what has been submitted to a mail server,
//!   which no sync can reconstruct. `done` rows owe nothing and are not
//!   carried. A row that cannot be carried (its bytes are gone from the blob
//!   store, its columns are unreadable) is named in a
//!   `store-rebuild-<timestamp>.txt` note written next to the store, never
//!   dropped silently, and so is a stretch of the old file that would not be
//!   read at all. A row whose exactly-once marker was written but cannot be
//!   read is carried as `failed`: a message that may already have reached a
//!   mail server is parked for a human, never re-submitted.
//! - `graph_cleanups`, `calendar_prefs`, `calendar_reminders` and
//!   `deleted_addresses` are carried too, each a local record no sync can
//!   restate ([`rebuild`] says why).
//! - Blob *files* whose refcount row did not survive are deleted by the same
//!   pass, so a rebuild cannot leave the blob directory full of orphans that
//!   nothing reclaims. The blobs the carried outbox rows point at are what the
//!   sweep keeps, and every other open of the file waits for the rebuild to
//!   end ([`REBUILD_GATES`]), so no writer's blob is swept with them. It
//!   walks `<account_dir>/blobs/` only when that is a real directory; a
//!   symlinked blob root is left untouched rather than deleted through.
//!
//! This module knows nothing about IMAP, MIME or Markdown. It owns the file,
//! the pragmas and the schema; everything above it speaks SQL.
//!
//! Bodies, raw messages and attachments do not live in the database: they go
//! to the content-addressed blob store in [`blobs`], and rows keep only the
//! hash. The `blobs` table here is that store's refcount index, so a reference
//! can be taken in the same transaction as the row that holds the hash.

pub mod blobs;
pub mod calendar;
pub mod counters;
pub mod draft_sync;
pub mod drafts;
pub mod fts;
pub mod graph_draft_versions;
pub mod mailbox_totals;
pub mod pool;
pub mod read;
pub mod rebuild;
pub mod reminders;
pub mod schema;
pub mod search;
pub mod sweep;
pub mod window;
pub mod write;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use log::{info, warn};
use rusqlite::Connection;

use crate::timing::TimingSpan;

pub use blobs::{BlobHash, BlobStore, Unreferenced};
pub use schema::SCHEMA_VERSION;

/// Busy timeout applied to every store connection, in milliseconds. WAL lets
/// many readers run alongside one writer; this smooths the brief contention
/// when a second process writes.
pub const BUSY_TIMEOUT_MS: u64 = 5000;

/// An open per-account store.
pub struct Store {
    conn: Connection,
    path: PathBuf,
}

impl Store {
    /// Open (or create) the store at `path`, rebuilding it from scratch when
    /// the existing file is unusable. Only a genuine filesystem failure (the
    /// directory cannot be created, the rebuilt file cannot be written) is
    /// reported as an error.
    #[track_caller]
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        counters::opened(std::panic::Location::caller());
        let path = path.as_ref().to_path_buf();
        let mut span = TimingSpan::with_context("store_open", path.display().to_string());

        if let Some(parent) = path.parent() {
            crate::config::create_private_dir_all(parent)
                .with_context(|| format!("creating store directory {}", parent.display()))?;
        }

        // A usable file is opened under a shared hold of its gate, so opens
        // run side by side; one that has to create or rebuild the file waits
        // for the sole hold, so no other open in this process gets a
        // connection to the new file, and writes a blob for a row of it,
        // before its rebuild has swept the blob root.
        let gate = rebuild_gate(&path);
        let (seen, judged) = {
            let generation = gate.read().unwrap_or_else(PoisonError::into_inner);
            let judged = if path.exists() {
                match open_validated(&path) {
                    Ok(conn) => {
                        span.mark("validated");
                        return Ok(Self { conn, path });
                    }
                    Err(err) => Some(err),
                }
            } else {
                None
            };
            (*generation, judged)
        };
        let mut generation = gate.write().unwrap_or_else(PoisonError::into_inner);
        // Another open created or rebuilt the file while this one waited:
        // judge the file that is there now. Otherwise the verdict stands, and
        // a corrupt file is not walked a second time.
        let judged = if *generation == seen {
            judged
        } else if path.exists() {
            match open_validated(&path) {
                Ok(conn) => {
                    span.mark("validated");
                    return Ok(Self { conn, path });
                }
                Err(err) => Some(err),
            }
        } else {
            None
        };
        // Moved before the file is touched, so a waiter that comes after a
        // failure below judges again rather than trusting a stale verdict.
        *generation = generation.wrapping_add(1);

        // Set when the existing file had to go, to the reason it had to go.
        // The salvaged outbox rows travel with it: they are read before the
        // deletion and replayed after the new file exists.
        let mut dropped: Option<(String, rebuild::Salvage)> = None;

        if let Some(err) = judged {
            // Not a user-visible error: the store holds no truth.
            warn!(
                "[store] {} is unusable ({err:#}); dropping and rebuilding",
                path.display()
            );
            let mut salvaged = rebuild::salvage_outbox(&path);
            salvaged.cleanups = rebuild::salvage_cleanups(&path);
            salvaged.calendar_prefs = rebuild::salvage_calendar_prefs(&path);
            salvaged.calendar_reminders = rebuild::salvage_calendar_reminders(&path);
            salvaged.deleted_addresses = rebuild::salvage_deleted_addresses(&path);
            salvaged.mailboxes = rebuild::salvage_mailboxes(&path);
            // The file about to be created is a different file, so the
            // "already checked this incarnation" note must go with the
            // one being deleted.
            forget_integrity_check(&path);
            remove_store_files(&path)?;
            span.mark("dropped");
            dropped = Some((format!("{err:#}"), salvaged));
        }

        let conn = create_fresh(&path)?;
        info!(
            "[store] created schema v{SCHEMA_VERSION} at {}",
            path.display()
        );
        span.mark("created");

        if let Some((reason, mut salvaged)) = dropped {
            let emptied = std::mem::take(&mut salvaged.mailboxes);
            let report = rebuild::finish(&conn, &path, salvaged);
            let notice = rebuild::write_notice(&path, &reason, &report);
            warn!(
                "[store] rebuilt {}: {} outbox row(s), {} Graph cleanup(s), {} calendar \
                 visibility choice(s), {} calendar reminder(s) and {} deleted row(s)' \
                 addresses carried, {} discarded, {} orphaned blob file(s) swept ({} bytes){}",
                path.display(),
                report.carried.len(),
                report.carried_cleanups,
                report.carried_calendar_prefs,
                report.carried_calendar_reminders,
                report.carried_deleted_addresses,
                report.lost.len(),
                report.swept_files,
                report.swept_bytes,
                notice
                    .map(|p| format!("; details in {}", p.display()))
                    .unwrap_or_default(),
            );
            for (row, why) in &report.lost {
                warn!("[store] outbox row {row} did not survive the rebuild: {why}");
            }
            span.mark("salvaged");
            let store = Self { conn, path };
            // Every listed row of the dropped file is gone and none is
            // named, so each mailbox it listed gets a `reset` from the
            // daemon's `list.patch` (D3i), before the refile below records
            // the copies it files again.
            if !emptied.is_empty() {
                crate::sync::listeners::record(
                    &store.path,
                    crate::sync::ListedChanges {
                        rows: Vec::new(),
                        resets: emptied,
                        marked: Vec::new(),
                    },
                );
            }
            // A discarded invitation row carried across keeps the version an
            // attendee may hold only while its local Sent copy is there, and
            // that copy was a `messages` row of the file just dropped
            // (PERSO-304). A call up from the store layer, as the record
            // above is, since the copy is an ingest, and only on a rebuild.
            if let Some(root) = rebuild::blobs_root(&store.path) {
                crate::outbox::refile_discarded(&store, &BlobStore::new(root));
                span.mark("refiled");
            }
            return Ok(store);
        }

        Ok(Self { conn, path })
    }

    /// Open the store for a named account: `<account_dir>/store.sqlite3`.
    #[track_caller]
    pub fn open_account(account_name: &str) -> Result<Self> {
        Self::open(crate::config::store_path(account_name))
    }

    /// The store a sync pass reads and writes: the account's own, except for
    /// a dry run of an account that has none yet, which gets an empty
    /// in-memory store instead.
    ///
    /// A dry run writes nothing, and that includes the store file itself:
    /// [`Store::open_account`] would create it, and an existing store file is
    /// what tells the daemon an account has been synced, so a `mp sync
    /// --dry-run` on a new account used to cancel its first sync and leave it
    /// without mail. Against an empty store every message reads as new, which
    /// is exactly what the dry run of a first sync should report.
    pub fn open_for_pass(account_name: &str, dry_run: bool) -> Result<Self> {
        if dry_run && !crate::config::store_path(account_name).exists() {
            return Self::open_in_memory();
        }
        Self::open_account(account_name)
    }

    /// An empty, schema-complete store that lives only as long as the value.
    ///
    /// Without WAL, which an in-memory database cannot use; nothing else
    /// connects to it, so there is no concurrent reader to serve.
    fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("opening an in-memory store")?;
        conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
        conn.pragma_update(None, "foreign_keys", "ON")
            .context("setting foreign_keys = ON")?;
        register_functions(&conn)?;
        schema::create(&conn)?;
        Ok(Self {
            conn,
            path: PathBuf::from(":memory:"),
        })
    }

    /// The underlying connection. Callers run their own SQL; the store owns
    /// only the file lifecycle and the schema.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// [`Connection::query_row`] through the connection's statement cache.
    ///
    /// For a lookup a daemon request runs on every call: on a pooled
    /// connection the statement is prepared once and reused, where
    /// `query_row` would compile it again each time.
    pub fn cached_row<T, P, F>(&self, sql: &str, params: P, f: F) -> rusqlite::Result<T>
    where
        P: rusqlite::Params,
        F: FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    {
        self.conn.prepare_cached(sql)?.query_row(params, f)
    }

    /// Path of the open database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Begin a write transaction that takes the write lock up front.
    ///
    /// rusqlite's `unchecked_transaction` begins DEFERRED, which takes the
    /// write lock at the first write. Under WAL that is fine for a transaction
    /// that only writes, and wrong for one that *reads to decide whether to
    /// write*: the read pins a snapshot, and if another writer commits before
    /// the upgrade, the write fails with `SQLITE_BUSY_SNAPSHOT` however long
    /// the busy timeout is. Beginning IMMEDIATE serialises those transactions
    /// against each other instead, so the second one reads what the first one
    /// committed (the outbox admission gate, #0063).
    pub fn immediate_transaction(&self) -> Result<rusqlite::Transaction<'_>> {
        rusqlite::Transaction::new_unchecked(&self.conn, rusqlite::TransactionBehavior::Immediate)
            .context("beginning an immediate transaction")
    }

    /// Begin a DEFERRED transaction whose `BEGIN`, `COMMIT` and `ROLLBACK`
    /// come from the connection's statement cache ([`CachedTransaction`]).
    pub fn cached_transaction(&self) -> rusqlite::Result<CachedTransaction<'_>> {
        CachedTransaction::begin(&self.conn)
    }

    /// The schema version stamped in `meta`. Always [`SCHEMA_VERSION`] for a
    /// store that just came back from [`Store::open`].
    pub fn schema_version(&self) -> Result<Option<i64>> {
        schema::stamped_version(&self.conn)
    }
}

/// A DEFERRED transaction begun and ended through the connection's statement
/// cache.
///
/// rusqlite's `unchecked_transaction` compiles `BEGIN DEFERRED` and its
/// `COMMIT` or `ROLLBACK` afresh on every call, which a statement the daemon
/// runs per request on a pooled connection would pay each time. The shape is
/// the same: it begins DEFERRED, and dropped while the connection is still in
/// the transaction (never committed, or a `COMMIT` that failed) it rolls back.
pub struct CachedTransaction<'c>(&'c rusqlite::Connection);

impl<'c> CachedTransaction<'c> {
    pub(crate) fn begin(conn: &'c rusqlite::Connection) -> rusqlite::Result<Self> {
        conn.prepare_cached("BEGIN DEFERRED")?.execute([])?;
        Ok(Self(conn))
    }

    /// Commit the transaction.
    pub fn commit(self) -> rusqlite::Result<()> {
        self.0.prepare_cached("COMMIT")?.execute([])?;
        Ok(())
    }
}

impl Drop for CachedTransaction<'_> {
    fn drop(&mut self) {
        if self.0.is_autocommit() {
            return;
        }
        if let Err(e) = self
            .0
            .prepare_cached("ROLLBACK")
            .and_then(|mut end| end.execute([]))
        {
            log::warn!("[store] rolling back a transaction: {e:#}");
        }
    }
}

/// Open the account's store, or `None` when there is not one yet.
///
/// A missing file is the normal state of an account that has never synced, so
/// it is not logged; anything else is, because [`Store::open`] already rebuilds
/// every recoverable case and only reports genuine filesystem failures.
///
/// This is the read-only opener: unlike [`Store::open_account`] it never
/// creates a store file, which is why a caller that only wants to look at what
/// has already synced uses it.
///
/// Stores are opened per call rather than parked on `AccountState`, because
/// `rusqlite::Connection` is not `Sync` and the TUI clones account state
/// across threads. This follows `crate::outbox::counts_for_account`.
#[track_caller]
pub fn open_store(account: &str) -> Option<Store> {
    // An account with no name has no directory of its own: its store would be
    // `accounts/store.sqlite3`, which in a test without a `TestDataDir` on
    // its thread is in the user's real data directory (PERSO-329). The config
    // never holds such an account, so only a test reaches this.
    #[cfg(test)]
    assert!(
        !account.trim().is_empty(),
        "open_store with an empty account name opens <data dir>/accounts/store.sqlite3; give \
         the test a named account and a TestDataDir (PERSO-329)"
    );
    open_store_in(&crate::config::account_dir(account))
}

/// [`open_store`] for a caller that only reads: a connection of the read
/// pool of the runtime serving the account when this process runs one (the
/// daemon), a store opened for the read otherwise ([`pool::read_existing`]).
///
/// `Ok(None)` when the account has no store; unlike [`open_store`], a store
/// that cannot be read is an error, because under the pool it can also be
/// one that is only busy, and the caller decides whether to answer with it
/// or to serve less.
#[track_caller]
pub fn read_account_store(account: &str) -> Result<Option<pool::Reader>> {
    // The same guard as `open_store`'s, for the same reason (PERSO-329).
    #[cfg(test)]
    assert!(
        !account.trim().is_empty(),
        "read_account_store with an empty account name reads <data dir>/accounts/store.sqlite3; \
         give the test a named account and a TestDataDir (PERSO-329)"
    );
    pool::read_existing(&crate::config::store_path(account))
}

/// [`open_store`] for an account directory the caller already resolved, which
/// is what a blocking task spawned off the caller's thread needs.
#[track_caller]
pub fn open_store_in(account_dir: &std::path::Path) -> Option<Store> {
    let path = crate::config::store_path_in(account_dir);
    if !path.exists() {
        return None;
    }
    match Store::open(&path) {
        Ok(store) => Some(store),
        Err(e) => {
            warn!(
                "[store] could not open the store at {}: {e:#}",
                path.display()
            );
            None
        }
    }
}

/// Files whose `integrity_check` this process has already run and passed,
/// keyed by canonical path, with the number of checks run against each.
///
/// `PRAGMA integrity_check` walks every page of the database file: 240 ms on a
/// 44 MB store. The TUI opens a store per call rather than parking one (see
/// [`open_store`]), so an unconditional check ran once per keypress and ten
/// times before the first paint. The check stays load-bearing for the
/// drop-and-rebuild contract in the module docs, so it is amortised
/// rather than removed: the first open of a given file in a given process
/// still validates it in full and still triggers the rebuild on failure, and
/// every later open of that same file trusts the earlier verdict. A file that
/// rots underneath a long-lived process is caught by the next process, which
/// is the same guarantee the pre-store build gave.
static INTEGRITY_CHECKED: OnceLock<Mutex<HashMap<PathBuf, u32>>> = OnceLock::new();

fn integrity_registry() -> &'static Mutex<HashMap<PathBuf, u32>> {
    INTEGRITY_CHECKED.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Canonical identity of a store file. Canonicalisation needs the file to
/// exist, which it does on every path that reaches here; the raw path is a
/// safe fallback because a miss only means one extra check.
fn integrity_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn integrity_check_count(path: &Path) -> u32 {
    let registry = integrity_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    registry.get(&integrity_key(path)).copied().unwrap_or(0)
}

fn note_integrity_check(path: &Path) {
    let mut registry = integrity_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *registry.entry(integrity_key(path)).or_insert(0) += 1;
}

/// Per store file, the gate [`Store::open`] passes: a shared hold to open a
/// usable file, the sole hold to create or rebuild one. The count it guards
/// moves each time a sole holder goes on to touch the file, so an open that
/// waited for the sole hold knows whether the verdict it reached under the
/// shared one is still about the file that is there.
///
/// It is what keeps a rebuild's orphan sweep ([`rebuild`]) from deleting a
/// blob of this process: every connection to a store comes from
/// [`Store::open`], and a blob is written for a row of a connection, so no
/// writer of the rebuilt file exists until the sweep is over. The blob write
/// path takes nothing. A second process is not excluded; the daemon is the
/// only process that opens a store.
static REBUILD_GATES: OnceLock<Mutex<HashMap<PathBuf, Arc<RwLock<u64>>>>> = OnceLock::new();

/// The gate of the store file at `path`, keyed by its folder's canonical
/// path, since the file itself may not exist yet.
fn rebuild_gate(path: &Path) -> Arc<RwLock<u64>> {
    let key = match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => {
            let parent = if parent.as_os_str().is_empty() {
                Path::new(".")
            } else {
                parent
            };
            fs::canonicalize(parent).map_or_else(|_| path.to_path_buf(), |dir| dir.join(name))
        }
        _ => path.to_path_buf(),
    };
    let mut gates = REBUILD_GATES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    Arc::clone(gates.entry(key).or_default())
}

/// Drop the note for a file that is about to be deleted, so the replacement
/// created at the same path is validated on its own first open.
fn forget_integrity_check(path: &Path) {
    let key = integrity_key(path);
    let mut registry = integrity_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    registry.remove(&key);
}

/// Test-only hook: a directory in which the first open of an account's store
/// waits before its `integrity_check` for as long as `<dir>/<account>.hold`
/// exists, after recording `<dir>/<account>.held` (PERSO-109).
///
/// The integrity check of a large store takes seconds and a test store's takes
/// a millisecond, so nothing else would let a test hold an account `opening`
/// while another is `ready` and ask the daemon what it answers meanwhile. The
/// account is the name of the directory the store file sits in, which is how
/// [`crate::config::store_path`] lays it out. On the daemon's other hooks'
/// precedent no flag exposes it and an unset or empty value is no hook at
/// all; a hold is released after [`FAKE_OPEN_HOLD_LIMIT`] whatever the file
/// says, so a test that forgets to release fails on an assertion rather than
/// hanging.
pub const FAKE_OPEN_HOLD_ENV: &str = "MAILYPOPPINS_DAEMON_FAKE_OPEN_HOLD";

/// How long [`FAKE_OPEN_HOLD_ENV`] holds an open at most.
pub const FAKE_OPEN_HOLD_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Wait at [`FAKE_OPEN_HOLD_ENV`]'s gate, when it is armed for this store's
/// account; return at once otherwise.
fn hold_first_open(path: &Path) {
    let Some(dir) = std::env::var_os(FAKE_OPEN_HOLD_ENV).filter(|dir| !dir.is_empty()) else {
        return;
    };
    let Some(account) = path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
    else {
        return;
    };
    let dir = PathBuf::from(dir);
    let gate = dir.join(format!("{account}.hold"));
    if !gate.exists() {
        return;
    }
    if let Err(e) = fs::write(dir.join(format!("{account}.held")), b"") {
        warn!("[store] open hold marker for {account}: {e}");
    }
    let started = std::time::Instant::now();
    while gate.exists() && started.elapsed() < FAKE_OPEN_HOLD_LIMIT {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Open an existing file and prove it is a usable store of the current schema
/// version: readable as a
/// database, passing `integrity_check` (once per file per process, see
/// [`INTEGRITY_CHECKED`]), stamped with the current version and structurally
/// complete.
fn open_validated(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    counters::watch(&conn);
    apply_pragmas(&conn)?;

    if integrity_check_count(path) == 0 {
        hold_first_open(path);
        let integrity: String = conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .context("running integrity_check")?;
        if !integrity.eq_ignore_ascii_case("ok") {
            return Err(anyhow!("integrity_check returned {integrity}"));
        }
        // Only a passing check is worth remembering: noting a failed one would
        // mark the file as checked for the rest of the process, and a caller
        // that recovers without going through `forget_integrity_check` would
        // then skip the check on the very file that failed it.
        note_integrity_check(path);
    }

    match schema::stamped_version(&conn)? {
        Some(SCHEMA_VERSION) => {}
        Some(other) => return Err(anyhow!("schema version {other}, expected {SCHEMA_VERSION}")),
        None => return Err(anyhow!("no schema version stamp")),
    }

    if !schema::all_tables_present(&conn)? {
        return Err(anyhow!("schema v{SCHEMA_VERSION} is incomplete"));
    }

    // Unlike a missing index, a missing column fails the drafts refresh and
    // every ingest, so the warning is the one place it is reported; the next
    // open tries again. Columns first, since an additive index may cover one.
    if let Err(e) = schema::ensure_additive_columns(&conn) {
        warn!(
            "[store] could not add an additive column to {}: {e:#}",
            path.display()
        );
    }
    // Not a reason to reject the file either: without the index a listing is
    // slower, not wrong, and the next open tries again.
    if let Err(e) = schema::ensure_additive_indexes(&conn) {
        warn!(
            "[store] could not add an additive index to {}: {e:#}",
            path.display()
        );
    }
    // Not fatal either: without its table the Graph attachment repair logs
    // and skips its pass, and `mp outbox discard` of a Graph row refuses
    // rather than leave a draft nothing names; the next open tries again.
    if let Err(e) = schema::ensure_additive_tables(&conn) {
        warn!(
            "[store] could not add an additive table to {}: {e:#}",
            path.display()
        );
    }

    // One-shot, and not a reason to reject the file: a store that cannot be
    // written to here is still perfectly readable, and the sweep is a fix for
    // rows an earlier build wrote, not a validity requirement (#0072).
    match schema::sweep_first_contact_arrival_marks(&conn) {
        Ok(0) => {}
        Ok(cleared) => info!(
            "[store] cleared {cleared} first-sync arrival mark(s) of 0 in {}: they held the \
             prune gate shut for the whole account (#0072)",
            path.display()
        ),
        Err(e) => warn!(
            "[store] could not clear the pre-fix arrival marks in {}: {e:#}",
            path.display()
        ),
    }

    // Not fatal either: until it runs, the cache keeps serving what an older
    // build read, and the next open tries again (PERSO-255).
    match calendar::rebaseline_on_model_change(&conn) {
        Ok(false) => {}
        Ok(true) => info!(
            "[store] calendar model v{} in {}: the next calendar sync is a baseline",
            calendar::MODEL_VERSION,
            path.display()
        ),
        Err(e) => warn!(
            "[store] could not drop the calendar sync tokens in {}: {e:#}",
            path.display()
        ),
    }

    Ok(conn)
}

/// Create the file and stamp the current schema version.
fn create_fresh(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path).with_context(|| format!("creating {}", path.display()))?;
    counters::watch(&conn);
    apply_pragmas(&conn)?;
    schema::create(&conn)?;
    Ok(conn)
}

/// The SQL function [`fold_case`] is registered under, as `mp_fold(text)`.
pub const FOLD_FUNCTION: &str = "mp_fold";

/// Fold `text` for a case-insensitive comparison that covers more than ASCII:
/// each character's Unicode lowercase, with the final sigma folded to `σ`
/// as Unicode case folding does.
///
/// Per character rather than [`str::to_lowercase`], whose final-sigma rule
/// depends on what follows: `ΟΔΟΣ` alone and `ΟΔΟΣ.pdf` would fold to
/// different letters, and a substring match must fold a needle and the text
/// it is found in the same way. One character to many still folds (`ẞ` to
/// `ß`, `İ` to `i̇`), but a one-to-many *case fold* does not: `ß` and `SS`
/// stay different.
pub fn fold_case(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| if c == 'ς' { 'σ' } else { c })
        .collect()
}

/// Register the scalar functions the store's queries call, which are
/// per-connection like the pragmas: `mp_fold(text)` is [`fold_case`], NULL
/// in, NULL out. SQLite's own `LIKE` and `lower()` fold ASCII only, which is
/// what made `filename:übersicht` miss `Übersicht.pdf` (PERSO-134).
fn register_functions(conn: &Connection) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    conn.create_scalar_function(
        FOLD_FUNCTION,
        1,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |ctx| Ok(ctx.get::<Option<String>>(0)?.map(|s| fold_case(&s))),
    )
    .with_context(|| format!("registering the {FOLD_FUNCTION} SQL function"))
}

/// How many prepared statements a connection keeps. rusqlite's default of 16
/// is less than what one ingested message runs (about 20 distinct statements:
/// the row, its threading, both full-text indexes, its blobs and the
/// transaction itself) and less than the reads the daemon serves between them
/// (the listings, the thread, the bodies, the drafts index, the counts), so
/// either evicted its own statements before it came round again and compiled
/// them afresh. A statement costs a few kilobytes.
pub(crate) const STATEMENT_CACHE: usize = 64;

/// WAL, busy timeout and `synchronous = NORMAL`, the statement cache of
/// [`STATEMENT_CACHE`], plus the SQL functions of [`register_functions`]. WAL
/// is a property of the file and survives; the rest is per-connection and is
/// set on every open, which is why both open paths ([`open_validated`],
/// [`create_fresh`]) go through here.
fn apply_pragmas(conn: &Connection) -> Result<()> {
    conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
    let mode: String = conn
        .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
        .context("setting journal_mode = WAL")?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(anyhow!("journal_mode is {mode}, expected wal"));
    }
    conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))
        .context("setting busy_timeout")?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .context("setting synchronous = NORMAL")?;
    // Off by default in SQLite, and `message_blobs` leans on it: the cascade
    // is what keeps a message's blob-reference list from outliving the row.
    conn.pragma_update(None, "foreign_keys", "ON")
        .context("setting foreign_keys = ON")?;
    register_functions(conn)?;
    Ok(())
}

/// Delete the database and its WAL sidecars. A leftover `-wal` next to a fresh
/// main file is how a "rebuilt" store comes back haunted.
fn remove_store_files(path: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        let candidate = PathBuf::from(name);
        if candidate.exists() {
            fs::remove_file(&candidate)
                .with_context(|| format!("removing {}", candidate.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test that opens the store of an account with no name has no account
    /// directory of its own: `accounts/store.sqlite3` sits directly under the
    /// data directory, which is the user's real one unless the test armed a
    /// `TestDataDir` on this very thread (PERSO-329). The open fails loudly so
    /// the test gets a named account instead.
    #[test]
    #[should_panic(expected = "empty account name")]
    fn opening_the_store_of_an_unnamed_account_fails_loudly_in_a_test() {
        let _data = crate::config::test_env::TestDataDir::new();
        open_store("");
    }
    use std::io::Write;
    use tempfile::tempdir;

    fn insert_message(
        store: &Store,
        account: &str,
        mailbox: &str,
        uid: i64,
        message_id: &str,
    ) -> rusqlite::Result<usize> {
        store.conn().execute(
            "INSERT INTO messages (account, mailbox, uid, message_id) VALUES (?1, ?2, ?3, ?4)",
            (account, mailbox, uid, message_id),
        )
    }

    /// A cached transaction keeps what it committed and rolls back what it
    /// was dropped holding, as rusqlite's own transaction does.
    #[test]
    fn a_cached_transaction_commits_or_rolls_back() {
        let store = Store::open_in_memory().unwrap();
        let tx = store.cached_transaction().unwrap();
        insert_message(&store, "a", "inbox", 1, "<kept@x>").unwrap();
        tx.commit().unwrap();
        assert!(store.conn().is_autocommit());

        let tx = store.cached_transaction().unwrap();
        insert_message(&store, "a", "inbox", 2, "<dropped@x>").unwrap();
        drop(tx);
        assert!(store.conn().is_autocommit());

        let ids: Vec<String> = store
            .conn()
            .prepare("SELECT message_id FROM messages ORDER BY uid")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(ids, ["<kept@x>"]);
    }

    /// A dry run of an account with no store leaves no store behind: the
    /// daemon reads an existing store file as "this account has synced" and
    /// would skip the account's first sync for good.
    #[test]
    fn a_dry_run_pass_never_creates_the_store_file() {
        let tmp = tempdir().unwrap();
        let _data = crate::config::test_env::DataDirOverride::set(tmp.path());
        let path = crate::config::store_path("alpha");

        let scratch = Store::open_for_pass("alpha", true).unwrap();
        assert_eq!(scratch.schema_version().unwrap(), Some(SCHEMA_VERSION));
        insert_message(&scratch, "alpha", "inbox", 1, "<a@x>").unwrap();
        drop(scratch);
        assert!(!path.exists(), "a dry run created {}", path.display());

        let real = Store::open_for_pass("alpha", false).unwrap();
        assert_eq!(real.path(), path.as_path());
        insert_message(&real, "alpha", "inbox", 1, "<a@x>").unwrap();
        drop(real);
        assert!(path.exists());

        // Once the store exists, a dry run reads it rather than a blank one.
        let reread = Store::open_for_pass("alpha", true).unwrap();
        assert_eq!(reread.path(), path.as_path());
        let rows: i64 = reread
            .conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    /// Every directory a store and its blobs create under the data dir is
    /// owner-only, and a data root left 0755 by an older build is tightened
    /// by the next open, so another local user cannot read the mail.
    #[cfg(unix)]
    #[test]
    fn the_data_dir_tree_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempdir().unwrap();
        let root = tmp.path().join("data");
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let _data = crate::config::test_env::DataDirOverride::set(&root);

        let store = Store::open_account("alpha").unwrap();
        let blobs = super::blobs::BlobStore::for_account("alpha");
        blobs.write(b"hello").unwrap();
        let attachments = crate::config::account_dir("alpha")
            .join("attachments")
            .join("1");
        super::read::materialise_attachments(&store, &blobs, 1, &attachments).unwrap();
        crate::config::create_private_dir_all(crate::config::tokens_dir()).unwrap();

        let mut dirs = vec![root.clone()];
        let mut seen = 0;
        while let Some(dir) = dirs.pop() {
            let mode = fs::metadata(&dir).unwrap().permissions().mode();
            assert_eq!(
                mode & 0o077,
                0,
                "{} is {:04o}",
                dir.display(),
                mode & 0o7777
            );
            seen += 1;
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                }
            }
        }
        // data, accounts, alpha, blobs, the two fan-out levels, attachments,
        // its row directory, tokens.
        assert!(seen >= 9, "only {seen} directories were created");
    }

    #[test]
    fn empty_directory_yields_the_current_schema() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("acct").join("store.sqlite3");
        let store = Store::open(&path).unwrap();

        assert!(path.exists(), "store file was not created");
        assert_eq!(store.schema_version().unwrap(), Some(SCHEMA_VERSION));
        assert!(schema::all_tables_present(store.conn()).unwrap());
    }

    #[test]
    fn version_stamp_round_trips() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");

        {
            let store = Store::open(&path).unwrap();
            assert_eq!(store.schema_version().unwrap(), Some(SCHEMA_VERSION));
        }

        // Reopening an intact store keeps the same file and stamp.
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), Some(SCHEMA_VERSION));
        assert_eq!(
            schema::get_meta(store.conn(), schema::META_APP_VERSION).unwrap(),
            Some(env!("CARGO_PKG_VERSION").to_string())
        );
    }

    /// A store written before the invite index existed gets it on its next
    /// open, with its version and its rows untouched.
    #[test]
    fn an_existing_store_gains_the_invite_index_on_open() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        let has_index = |store: &Store| -> bool {
            store
                .conn()
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1)",
                    [schema::INVITE_INDEX],
                    |row| row.get(0),
                )
                .unwrap()
        };
        {
            let store = Store::open(&path).unwrap();
            assert!(has_index(&store), "a fresh store is created with it");
            insert_message(&store, "alice", "inbox", 1, "<a@example.com>").unwrap();
            store
                .conn()
                .execute_batch(&format!("DROP INDEX {}", schema::INVITE_INDEX))
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert!(has_index(&store), "the reopen added it back");
        assert_eq!(store.schema_version().unwrap(), Some(SCHEMA_VERSION));
        let rows: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1, "and the file was not rebuilt");
    }

    /// A store that already has the invite index but predates the thread
    /// index gains the thread index on open: each additive index is checked
    /// on its own, so the first one being present does not end the pass.
    #[test]
    fn a_store_with_only_the_invite_index_gains_the_thread_index_on_open() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        let has_index = |store: &Store, name: &str| -> bool {
            store
                .conn()
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1)",
                    [name],
                    |row| row.get(0),
                )
                .unwrap()
        };
        {
            let store = Store::open(&path).unwrap();
            assert!(
                has_index(&store, schema::THREAD_INDEX),
                "a fresh store is created with it"
            );
            store
                .conn()
                .execute_batch(&format!("DROP INDEX {}", schema::THREAD_INDEX))
                .unwrap();
            assert!(has_index(&store, schema::INVITE_INDEX));
        }
        let store = Store::open(&path).unwrap();
        assert!(
            has_index(&store, schema::THREAD_INDEX),
            "the reopen added it back"
        );
        assert!(has_index(&store, schema::INVITE_INDEX));
    }

    /// A store that predates the conversation listing's index gains it on
    /// open, with its version and its rows untouched (#0142).
    #[test]
    fn an_existing_store_gains_the_thread_mailbox_index_on_open() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        let has_index = |store: &Store, name: &str| -> bool {
            store
                .conn()
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1)",
                    [name],
                    |row| row.get(0),
                )
                .unwrap()
        };
        {
            let store = Store::open(&path).unwrap();
            assert!(
                has_index(&store, schema::THREAD_MAILBOX_INDEX),
                "a fresh store is created with it"
            );
            insert_message(&store, "alice", "inbox", 1, "<a@example.com>").unwrap();
            store
                .conn()
                .execute_batch(&format!("DROP INDEX {}", schema::THREAD_MAILBOX_INDEX))
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert!(
            has_index(&store, schema::THREAD_MAILBOX_INDEX),
            "the reopen added it back"
        );
        assert!(has_index(&store, schema::THREAD_INDEX));
        assert_eq!(store.schema_version().unwrap(), Some(SCHEMA_VERSION));
        let rows: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1, "and the file was not rebuilt");
    }

    #[test]
    fn truncated_file_is_dropped_and_rebuilt() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");

        {
            let store = Store::open(&path).unwrap();
            insert_message(&store, "alice", "inbox", 1, "<a@example.com>").unwrap();
        }

        // Garbage that SQLite cannot open as a database at all.
        {
            let mut f = fs::File::create(&path).unwrap();
            f.write_all(b"not a database, just bytes").unwrap();
        }

        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), Some(SCHEMA_VERSION));
        let count: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0, "rebuilt store must be empty");
    }

    /// The check is what makes the drop-and-rebuild contract real, so it is
    /// amortised rather than dropped: the first open of a file validates it,
    /// every later open in the same process trusts that verdict. A freshly
    /// created file is intact by construction and is not checked at all.
    #[test]
    fn the_integrity_check_runs_once_per_file_per_process() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");

        drop(Store::open(&path).unwrap());
        assert_eq!(
            integrity_check_count(&path),
            0,
            "a file this process just created needs no integrity check"
        );

        drop(Store::open(&path).unwrap());
        assert_eq!(
            integrity_check_count(&path),
            1,
            "the first reopen validates"
        );

        for _ in 0..5 {
            drop(Store::open(&path).unwrap());
        }
        assert_eq!(
            integrity_check_count(&path),
            1,
            "later opens must skip the full-file walk"
        );
    }

    /// Corruption that only `integrity_check` can see (the header still reads
    /// as a database) still costs the file its contents on the first open of
    /// the process, and the rebuilt file is validated on its own next open
    /// rather than inheriting the dead one's verdict.
    /// A store whose middle pages are scribbled over: page 1 (the header and
    /// the schema) stays readable, so the file still opens and only a full
    /// `integrity_check` walk notices.
    fn store_with_a_corrupted_page(path: &Path) {
        use std::io::{Seek, SeekFrom, Write as _};

        {
            let store = Store::open(path).unwrap();
            for uid in 0..400 {
                insert_message(
                    &store,
                    "alice",
                    "inbox",
                    uid,
                    &format!("<m{uid}@example.com>"),
                )
                .unwrap();
            }
        }
        let page_size: i64 = {
            let conn = Connection::open(path).unwrap();
            conn.query_row("PRAGMA page_size", [], |row| row.get(0))
                .unwrap()
        };
        let mut f = fs::OpenOptions::new().write(true).open(path).unwrap();
        let len = f.metadata().unwrap().len();
        let offset = (len / 2).max(page_size as u64);
        f.seek(SeekFrom::Start(offset)).unwrap();
        f.write_all(&vec![0x5a; page_size as usize]).unwrap();
        f.sync_all().unwrap();
    }

    #[test]
    fn a_corrupted_page_is_still_caught_on_the_first_open() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        store_with_a_corrupted_page(&path);
        assert_eq!(
            integrity_check_count(&path),
            0,
            "nothing in this process has validated this file yet"
        );

        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), Some(SCHEMA_VERSION));
        let count: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0, "a corrupted store must be dropped and rebuilt");
        drop(store);

        assert_eq!(
            integrity_check_count(&path),
            0,
            "the rebuilt file must not inherit the dead one's verdict"
        );
        drop(Store::open(&path).unwrap());
        assert_eq!(integrity_check_count(&path), 1);
    }

    /// A failed check is not a check. The note is recorded on the passing
    /// verdict only, so a file that fails is walked again on its next open
    /// rather than trusted; `Store::open`'s own `forget_integrity_check` covers
    /// the file it deletes, not a caller that recovers some other way.
    #[test]
    fn a_failed_integrity_check_is_not_recorded() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        store_with_a_corrupted_page(&path);

        assert!(
            open_validated(&path).is_err(),
            "a corrupted file must not validate"
        );
        assert_eq!(
            integrity_check_count(&path),
            0,
            "a file that failed the walk must be walked again"
        );

        assert!(open_validated(&path).is_err());
        assert_eq!(integrity_check_count(&path), 0);
    }

    #[test]
    fn wrongly_stamped_version_is_dropped_and_rebuilt() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");

        {
            let store = Store::open(&path).unwrap();
            insert_message(&store, "alice", "inbox", 1, "<a@example.com>").unwrap();
            schema::set_meta(store.conn(), schema::META_SCHEMA_VERSION, "99").unwrap();
        }

        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), Some(SCHEMA_VERSION));
        let count: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0, "rebuilt store must be empty");
    }

    /// A store an earlier build wrote can hold arrival marks of 0, which no
    /// capped pass can ever meet and which suspend the prune for the whole
    /// account (#0072 sweep review B1). They are cleared once, on the first
    /// open by a build that has the fix, and never again: a mark of 0 stays a
    /// legitimate answer for a mailbox that was empty when it was last synced.
    #[test]
    fn pre_fix_arrival_marks_of_zero_are_swept_once() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        let cursor = |conn: &Connection, mailbox: &str, mark: Option<i64>| {
            conn.execute(
                "INSERT INTO sync_cursors (account, mailbox, arrival_mark) VALUES ('alice', ?1, ?2)
                 ON CONFLICT (account, mailbox) DO UPDATE SET arrival_mark = excluded.arrival_mark",
                (mailbox, mark),
            )
            .unwrap();
        };
        let mark = |conn: &Connection, mailbox: &str| -> Option<i64> {
            conn.query_row(
                "SELECT arrival_mark FROM sync_cursors WHERE account = 'alice' AND mailbox = ?1",
                [mailbox],
                |row| row.get(0),
            )
            .unwrap()
        };

        // A file the pre-fix build left behind: the stamp is what marks it as
        // one, so it is removed to reproduce that state.
        {
            let store = Store::open(&path).unwrap();
            cursor(store.conn(), "inbox", Some(0));
            cursor(store.conn(), "archive", Some(100));
            store
                .conn()
                .execute(
                    "DELETE FROM meta WHERE key = ?1",
                    [schema::META_ARRIVAL_MARK_SWEPT],
                )
                .unwrap();
        }

        {
            let store = Store::open(&path).unwrap();
            assert_eq!(mark(store.conn(), "inbox"), None, "the stuck mark is gone");
            assert_eq!(
                mark(store.conn(), "archive"),
                Some(100),
                "a real deferral is not swept with it"
            );
            // A mark of 0 written after the sweep is a genuine one and stays.
            cursor(store.conn(), "inbox", Some(0));
        }

        let store = Store::open(&path).unwrap();
        assert_eq!(
            mark(store.conn(), "inbox"),
            Some(0),
            "the sweep runs once, or the bulk-move hole it guards reopens for good"
        );
    }

    #[test]
    fn unstamped_database_is_dropped_and_rebuilt() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");

        // A valid SQLite file that is not one of ours.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("CREATE TABLE unrelated (x);").unwrap();
        }

        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), Some(SCHEMA_VERSION));
        assert!(schema::all_tables_present(store.conn()).unwrap());
    }

    /// `mp_fold` exists on a connection from either open path, the fresh
    /// file and the validated reopen, and folds beyond ASCII.
    #[test]
    fn fold_function_is_registered_on_every_open() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        for _ in 0..2 {
            let store = Store::open(&path).unwrap();
            let folded: Option<String> = store
                .conn()
                .query_row("SELECT mp_fold('ÜBERSICHT Straẞe ΟΔΟΣ')", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(folded.as_deref(), Some("übersicht straße οδοσ"));
            let null: Option<String> = store
                .conn()
                .query_row("SELECT mp_fold(NULL)", [], |r| r.get(0))
                .unwrap();
            assert_eq!(null, None);
        }
    }

    #[test]
    fn fold_case_folds_a_needle_and_its_haystack_alike() {
        assert_eq!(fold_case("ΟΔΟΣ"), fold_case("ΟΔΟΣ.pdf")[.."οδοσ".len()]);
        assert_eq!(fold_case("οδος"), "οδοσ");
        assert_ne!(fold_case("STRASSE"), fold_case("straße"));
    }

    #[test]
    fn wal_pragmas_are_set() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        let store = Store::open(&path).unwrap();

        let journal_mode: String = store
            .conn()
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal_mode.to_lowercase(), "wal");

        let busy_timeout: i64 = store
            .conn()
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(busy_timeout, BUSY_TIMEOUT_MS as i64);

        // 1 == NORMAL
        let synchronous: i64 = store
            .conn()
            .query_row("PRAGMA synchronous", [], |row| row.get(0))
            .unwrap();
        assert_eq!(synchronous, 1);
    }

    #[test]
    fn pragmas_survive_a_reopen() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        drop(Store::open(&path).unwrap());

        let store = Store::open(&path).unwrap();
        let journal_mode: String = store
            .conn()
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal_mode.to_lowercase(), "wal");
        let busy_timeout: i64 = store
            .conn()
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(busy_timeout, BUSY_TIMEOUT_MS as i64);
    }

    /// The point of the IMMEDIATE begin: the write lock is held from the
    /// first statement, so a second writer is told so up front rather than at
    /// its first write, where under WAL it would be an unretryable
    /// `SQLITE_BUSY_SNAPSHOT` (#0063 review). The second store's busy timeout
    /// is dropped to keep the test instant.
    #[test]
    fn an_immediate_transaction_holds_the_write_lock_from_the_start() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");
        let first = Store::open(&path).unwrap();
        let second = Store::open(&path).unwrap();
        second
            .conn()
            .busy_timeout(Duration::from_millis(20))
            .unwrap();

        let held = first.immediate_transaction().unwrap();
        let err = second
            .immediate_transaction()
            .expect_err("the second writer cannot begin while the first holds the lock");
        assert!(
            crate::outbox::is_store_busy(&err),
            "a held write lock reads as busy, not as a store that will not open: {err:#}"
        );

        held.rollback().unwrap();
        second
            .immediate_transaction()
            .expect("the lock is released with the transaction");
    }

    #[test]
    fn duplicate_account_mailbox_uid_is_rejected() {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();

        insert_message(&store, "alice", "inbox", 7, "<a@example.com>").unwrap();
        let err = insert_message(&store, "alice", "inbox", 7, "<b@example.com>").unwrap_err();
        assert!(
            err.to_string().to_lowercase().contains("unique"),
            "expected a UNIQUE violation, got {err}"
        );

        // The same UID in another mailbox, and another UID in the same
        // mailbox, are both fine.
        insert_message(&store, "alice", "archive", 7, "<c@example.com>").unwrap();
        insert_message(&store, "alice", "inbox", 8, "<d@example.com>").unwrap();
    }

    #[test]
    fn duplicate_message_id_is_accepted() {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();

        // Cross-mailbox copy: same message-id, different (mailbox, uid).
        insert_message(&store, "alice", "inbox", 1, "<shared@example.com>").unwrap();
        insert_message(&store, "alice", "archive", 42, "<shared@example.com>").unwrap();

        let count: i64 = store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE message_id = ?1",
                ["<shared@example.com>"],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn outbox_rejects_an_unknown_state() {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();

        let insert = |state: &str| {
            store.conn().execute(
                "INSERT INTO outbox (account, target_mailbox, message_id, raw_blob, state)
                 VALUES ('alice', 'sent', '<m@example.com>', 'deadbeef', ?1)",
                [state],
            )
        };
        for state in ["pending_send", "sent_pending_append", "done", "failed"] {
            insert(state).unwrap();
        }
        assert!(insert("almost_sent").is_err());
    }

    #[test]
    fn blobs_table_rejects_a_negative_refcount() {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();

        store
            .conn()
            .execute(
                "INSERT INTO blobs (hash, size, refcount) VALUES ('abc', 12, 1)",
                [],
            )
            .unwrap();
        assert!(store
            .conn()
            .execute("UPDATE blobs SET refcount = refcount - 2", [])
            .is_err());

        // A duplicate hash is the same blob, not a second row.
        assert!(store
            .conn()
            .execute(
                "INSERT INTO blobs (hash, size, refcount) VALUES ('abc', 12, 1)",
                [],
            )
            .is_err());
    }

    #[test]
    fn missing_blobs_table_forces_a_rebuild() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("store.sqlite3");

        {
            let store = Store::open(&path).unwrap();
            insert_message(&store, "alice", "inbox", 1, "<a@example.com>").unwrap();
            store.conn().execute_batch("DROP TABLE blobs;").unwrap();
            assert!(!schema::all_tables_present(store.conn()).unwrap());
        }

        let store = Store::open(&path).unwrap();
        assert!(schema::all_tables_present(store.conn()).unwrap());
        let count: i64 = store
            .conn()
            .query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0, "rebuilt store must be empty");
    }

    #[test]
    fn drafts_are_keyed_by_account_and_id() {
        let dir = tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();

        let insert = |account: &str, id: &str| {
            store.conn().execute(
                "INSERT INTO drafts (account, id, slug) VALUES (?1, ?2, 'a-slug')",
                (account, id),
            )
        };
        insert("alice", "d1").unwrap();
        insert("bob", "d1").unwrap();
        assert!(insert("alice", "d1").is_err());
    }
}
