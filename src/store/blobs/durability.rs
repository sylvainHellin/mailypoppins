//! What a test sees of a blob's durability: the `fsync` and `rename` calls
//! the process makes on a [`BlobStore::recording`] store's files, and the
//! row commits a test's own SQLite hooks note beside them, in one ordered log.
//!
//! On Linux the test binary defines `fsync` and `rename` itself, so every
//! call any code makes reaches these wrappers before the kernel: a write that
//! skipped its `sync_all`, or renamed first, shows in the log as it happened,
//! whatever the store's own code says it did. The wrappers pass every call
//! through unchanged (`syscall`), and note only the calls on a temporary blob
//! file under a recording store's root. Elsewhere (`sync_all` is an
//! `F_FULLFSYNC` on macOS) the store notes the two steps after their calls.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use super::{BlobHash, BlobStore};
use crate::store::Store;

/// One step of a blob write, or a commit of `messages` rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DurabilityEvent {
    Synced(BlobHash),
    Renamed(BlobHash),
    /// A directory of the store synced, named relative to the store's root
    /// (`""` for the root, `"ab"`, `"ab/cd"`).
    DirSynced(PathBuf),
    Committed(Vec<i64>),
}

impl DurabilityEvent {
    /// The directory that holds `hash`'s file, relative to the store's root,
    /// as a [`DurabilityEvent::DirSynced`] names it.
    pub(crate) fn dir_of(hash: &BlobHash) -> PathBuf {
        let h = hash.as_str();
        Path::new(&h[0..2]).join(&h[2..4])
    }
}

/// The events of one recording store, in order.
pub(crate) type DurabilityLog = Arc<Mutex<Vec<DurabilityEvent>>>;

/// A recording store's root, canonical, and its log while the store lives.
type Recording = (PathBuf, Weak<Mutex<Vec<DurabilityEvent>>>);

/// The roots of the recording stores alive, each with its log.
static RECORDING: Mutex<Vec<Recording>> = Mutex::new(Vec::new());

/// Note `root`'s blob syncs and renames in `log` from now on.
pub(super) fn register(root: &Path, log: &DurabilityLog) {
    std::fs::create_dir_all(root).unwrap();
    let root = root.canonicalize().unwrap();
    let mut recording = RECORDING.lock().unwrap();
    recording.retain(|(_, log)| log.strong_count() > 0);
    recording.push((root, Arc::downgrade(log)));
}

/// The hash a temporary blob file at `path` is written for, and the log of
/// the recording store it belongs to, if any.
#[cfg(target_os = "linux")]
fn recorded(path: &Path) -> Option<(DurabilityLog, BlobHash)> {
    let name = path.file_name()?.to_str()?;
    let hash = BlobHash::parse(name.strip_prefix('.')?.split(".tmp.").next()?).ok()?;
    let recording = RECORDING.lock().ok()?;
    let log = recording
        .iter()
        .find(|(root, _)| path.starts_with(root))
        .and_then(|(_, log)| log.upgrade())?;
    Some((log, hash))
}

/// Note `event` for the temporary blob file at `path`.
#[cfg(target_os = "linux")]
fn note(path: &Path, event: fn(BlobHash) -> DurabilityEvent) {
    if let Some((log, hash)) = recorded(path) {
        log.lock().unwrap().push(event(hash));
    }
}

/// Note a sync of `path` when it is a directory of a recording store, its
/// root included.
#[cfg(target_os = "linux")]
fn note_dir(path: &Path) {
    let found = {
        let Ok(recording) = RECORDING.lock() else {
            return;
        };
        recording.iter().find_map(|(root, log)| {
            let relative = path.strip_prefix(root).ok()?;
            Some((relative.to_path_buf(), log.upgrade()?))
        })
    };
    if let Some((relative, log)) = found {
        if path.is_dir() {
            log.lock()
                .unwrap()
                .push(DurabilityEvent::DirSynced(relative));
        }
    }
}

/// The directories whose `fsync` fails, canonical, while their
/// [`FailingDirSync`] guard lives.
#[cfg(target_os = "linux")]
static FAILING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Makes every `fsync` of one directory fail with `EIO` until dropped.
#[cfg(target_os = "linux")]
pub(crate) struct FailingDirSync(PathBuf);

/// Fail every `fsync` of the directory `dir`, which must exist, until the
/// guard drops.
#[cfg(target_os = "linux")]
pub(crate) fn fail_dir_syncs(dir: &Path) -> FailingDirSync {
    let dir = dir.canonicalize().unwrap();
    FAILING.lock().unwrap().push(dir.clone());
    FailingDirSync(dir)
}

#[cfg(target_os = "linux")]
impl Drop for FailingDirSync {
    fn drop(&mut self) {
        let mut failing = FAILING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = failing.iter().position(|dir| *dir == self.0) {
            failing.remove(at);
        }
    }
}

/// Whether a sync of `path` is to fail.
#[cfg(target_os = "linux")]
fn fails(path: &Path) -> bool {
    FAILING
        .lock()
        .map(|failing| failing.iter().any(|dir| dir == path))
        .unwrap_or(false)
}

/// Whether any sync is to fail, without resolving a descriptor.
#[cfg(target_os = "linux")]
fn any_failing() -> bool {
    FAILING.lock().map(|f| !f.is_empty()).unwrap_or(false)
}

/// Where a writer can be stopped on a fan-out level. Each point sits inside
/// the call it names, so a writer reordered around that call stops in the
/// same place relative to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    /// About to look whether the level is a directory.
    Scanning,
    /// Has just created the level, before any sync.
    Created,
}

/// A writer to stop at a stage of a fan-out level: the stage, the level,
/// the signal it sends on stopping, and the one it waits for to go on.
type Hold = (
    Stage,
    PathBuf,
    std::sync::mpsc::Sender<()>,
    std::sync::mpsc::Receiver<()>,
);

/// The holds set and not yet reached.
static HOLDS: Mutex<Vec<Hold>> = Mutex::new(Vec::new());

/// Stop the next writer that reaches `stage` on the directory `level`. The
/// writer signals the first receiver returned when it stops, and goes on
/// once the sender returned sends.
pub(crate) fn hold(
    stage: Stage,
    level: &Path,
) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
    let (stopped, on_stop) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel();
    HOLDS
        .lock()
        .unwrap()
        .push((stage, level.to_path_buf(), stopped, released));
    (on_stop, release)
}

/// Wait for a held writer to stop, failing the test after a generous bound
/// rather than hanging it when the writer never gets there.
pub(crate) fn wait_until_stopped(stopped: &std::sync::mpsc::Receiver<()>, what: &str) {
    if stopped
        .recv_timeout(std::time::Duration::from_secs(30))
        .is_err()
    {
        panic!("{what} did not stop at its hold within 30 s");
    }
}

/// Called by a writer that has reached `stage` on `levels`: stop here if a
/// test holds one of them at that stage.
pub(super) fn reached(stage: Stage, levels: &[&Path]) {
    let hold = {
        let mut holds = HOLDS.lock().unwrap_or_else(|e| e.into_inner());
        holds
            .iter()
            .position(|(at, level, _, _)| *at == stage && levels.contains(&level.as_path()))
            .map(|at| holds.remove(at))
    };
    if let Some((_, _, stopped, released)) = hold {
        let _ = stopped.send(());
        let _ = released.recv();
    }
}

/// What a recording store notes after the call itself where the calls
/// cannot be observed.
#[cfg(not(target_os = "linux"))]
pub(super) fn noted_by_the_store(store: &BlobStore, event: DurabilityEvent) {
    if let Some(log) = &store.log {
        log.lock().unwrap().push(event);
    }
}

#[cfg(target_os = "linux")]
mod observed {
    use std::ffi::{CStr, OsStr};
    use std::os::raw::{c_char, c_int, c_long};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use super::{any_failing, fails, note, note_dir, DurabilityEvent};

    /// The path behind an open descriptor, as the kernel names it.
    fn path_of(fd: c_int) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()
    }

    /// `fsync(2)`, noting a successful sync of a recording store's
    /// temporary blob file or directory, and failing with `EIO` a sync of a
    /// directory [`super::fail_dir_syncs`] names.
    #[no_mangle]
    pub extern "C" fn fsync(fd: c_int) -> c_int {
        if any_failing() && path_of(fd).is_some_and(|path| fails(&path)) {
            // SAFETY: this thread's `errno`.
            unsafe { *libc::__errno_location() = libc::EIO };
            return -1;
        }
        // SAFETY: the system call `fsync` itself, with the caller's argument.
        let done = unsafe { libc::syscall(libc::SYS_fsync, fd as c_long) } as c_int;
        if done == 0 {
            if let Some(path) = path_of(fd) {
                note(&path, DurabilityEvent::Synced);
                note_dir(&path);
            }
        }
        done
    }

    /// `rename(2)`, noting a successful rename of a recording store's
    /// temporary blob file into place.
    ///
    /// # Safety
    /// `old` and `new` are NUL-terminated paths, as `rename(2)` requires.
    #[no_mangle]
    pub unsafe extern "C" fn rename(old: *const c_char, new: *const c_char) -> c_int {
        // SAFETY: `renameat` relative to the working directory is `rename`.
        let done = unsafe {
            libc::syscall(
                libc::SYS_renameat,
                libc::AT_FDCWD as c_long,
                old,
                libc::AT_FDCWD as c_long,
                new,
            )
        } as c_int;
        if done == 0 {
            // SAFETY: the caller's NUL-terminated path.
            let old = Path::new(OsStr::from_bytes(unsafe { CStr::from_ptr(old) }.to_bytes()));
            // The source is gone; its directory still resolves.
            if let (Some(dir), Some(name)) = (old.parent(), old.file_name()) {
                if let Ok(dir) = dir.canonicalize() {
                    note(&dir.join(name), DurabilityEvent::Renamed);
                }
            }
        }
        done
    }
}

impl BlobStore {
    /// A store whose blob syncs and renames are noted, in the order they
    /// happen, for a test that checks what comes before a commit.
    pub(crate) fn recording(root: impl Into<PathBuf>) -> (Self, DurabilityLog) {
        let log = DurabilityLog::default();
        let store = Self::new(root);
        register(store.root(), &log);
        #[cfg(not(target_os = "linux"))]
        let store = Self {
            log: Some(log.clone()),
            ..store
        };
        (store, log)
    }
}

/// The `messages` rows a transaction writes, noted by an update hook and
/// handed to the log as one `Committed` event by a commit hook.
struct CommitWatch {
    log: DurabilityLog,
    rows: std::cell::RefCell<Vec<i64>>,
}

unsafe extern "C" fn note_row(
    watch: *mut std::os::raw::c_void,
    _op: std::os::raw::c_int,
    _db: *const std::os::raw::c_char,
    table: *const std::os::raw::c_char,
    rowid: i64,
) {
    // SAFETY: `watch` is the `CommitWatch` `watching_commits` registered,
    // alive until it unregisters the hooks; `table` is a NUL-terminated
    // name valid for the callback.
    let (watch, table) = unsafe {
        (
            &*(watch as *const CommitWatch),
            std::ffi::CStr::from_ptr(table),
        )
    };
    if table.to_bytes() == b"messages" {
        watch.rows.borrow_mut().push(rowid);
    }
}

unsafe extern "C" fn note_commit(watch: *mut std::os::raw::c_void) -> std::os::raw::c_int {
    // SAFETY: as in `note_row`.
    let watch = unsafe { &*(watch as *const CommitWatch) };
    let rows = std::mem::take(&mut *watch.rows.borrow_mut());
    if !rows.is_empty() {
        watch
            .log
            .lock()
            .unwrap()
            .push(DurabilityEvent::Committed(rows));
    }
    0
}

unsafe extern "C" fn forget_rows(watch: *mut std::os::raw::c_void) {
    // SAFETY: as in `note_row`.
    let watch = unsafe { &*(watch as *const CommitWatch) };
    watch.rows.borrow_mut().clear();
}

/// Run `work` with every commit of `messages` rows on `store` noted in `log`.
pub(crate) fn watching_commits<T>(
    store: &Store,
    log: &DurabilityLog,
    work: impl FnOnce() -> T,
) -> T {
    use rusqlite::ffi;
    let watch = CommitWatch {
        log: log.clone(),
        rows: Default::default(),
    };
    let ctx = &watch as *const CommitWatch as *mut std::os::raw::c_void;
    // SAFETY: the handle is the open connection's, which outlives both
    // blocks; the hooks are unregistered below, before `watch` drops, and
    // run on this thread only, the connection's.
    let handle = unsafe { store.conn().handle() };
    unsafe {
        ffi::sqlite3_update_hook(handle, Some(note_row), ctx);
        ffi::sqlite3_commit_hook(handle, Some(note_commit), ctx);
        ffi::sqlite3_rollback_hook(handle, Some(forget_rows), ctx);
    }
    let out = work();
    unsafe {
        ffi::sqlite3_update_hook(handle, None, std::ptr::null_mut());
        ffi::sqlite3_commit_hook(handle, None, std::ptr::null_mut());
        ffi::sqlite3_rollback_hook(handle, None, std::ptr::null_mut());
    }
    out
}

/// Ingest's rule on every `messages` row of `store`: each blob the row
/// references was synced, then renamed into place, before the first commit
/// that wrote the row. Answers the rows checked and, for each, how many
/// blobs it references.
pub(crate) fn assert_rows_commit_after_their_blobs(
    store: &Store,
    log: &DurabilityLog,
) -> Vec<(i64, usize)> {
    let log = log.lock().unwrap().clone();
    let position = |event: &DurabilityEvent| log.iter().position(|e| e == event);
    let conn = store.conn();
    let mut rows = conn
        .prepare("SELECT rowid FROM messages ORDER BY uid")
        .unwrap();
    let rows: Vec<i64> = rows
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut hashes_of = conn
        .prepare("SELECT hash FROM message_blobs WHERE message_row = ?1")
        .unwrap();
    let mut checked = Vec::new();
    for row in rows {
        let committed = log
            .iter()
            .position(|e| matches!(e, DurabilityEvent::Committed(rows) if rows.contains(&row)))
            .unwrap_or_else(|| panic!("row {row} was never committed: {log:?}"));
        let hashes: Vec<String> = hashes_of
            .query_map([row], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for hash in &hashes {
            let hash = BlobHash::parse(hash).unwrap();
            let synced = position(&DurabilityEvent::Synced(hash.clone()));
            let renamed = position(&DurabilityEvent::Renamed(hash.clone()));
            let (Some(synced), Some(renamed)) = (synced, renamed) else {
                panic!(
                    "row {row}: blob {hash} was synced at {synced:?} and renamed at \
                     {renamed:?}: {log:?}"
                );
            };
            assert!(
                synced < renamed && renamed < committed,
                "row {row} committed at {committed}, its blob {hash} synced at {synced} \
                 and renamed at {renamed}: {log:?}"
            );
            let dir = DurabilityEvent::DirSynced(DurabilityEvent::dir_of(&hash));
            let dir_synced = log[renamed..].iter().position(|e| *e == dir);
            assert!(
                dir_synced.is_some_and(|after| renamed + after < committed),
                "row {row} committed at {committed}, the directory of its blob {hash} \
                 renamed at {renamed} was synced {} after: {log:?}",
                dir_synced.map_or("never".to_string(), |after| format!("{after} events"))
            );
        }
        checked.push((row, hashes.len()));
    }
    checked
}
