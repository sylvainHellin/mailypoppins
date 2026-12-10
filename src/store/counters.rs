//! Exact counts of the store work a daemon request does, for the performance
//! harness (`perfbench counts`) and the tests: store connections opened, by
//! call site, and statements prepared.
//!
//! Nothing counts until [`arm`] is called, and [`arm`] does nothing unless
//! `mp-core`'s `test-support` feature is on, which the tests and the examples
//! turn on through the dev-dependency and the shipped `mp` never does. In the
//! shipped binary [`COUNTING`] is `false` and every hook folds away.
//!
//! A prepare is counted at a statement's first step: SQLite's
//! `SQLITE_TRACE_STMT` fires at the start of every run, and a statement whose
//! `SQLITE_STMTSTATUS_RUN` is still zero has never run before, so it was
//! prepared for this run rather than taken from a cache and reset. A
//! statement prepared and never stepped is not counted.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::os::raw::{c_char, c_int, c_uint, c_void};
use std::panic::Location;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use rusqlite::{ffi, Connection};

/// Whether this build can count at all.
pub const COUNTING: bool = mp_core::TEST_SUPPORT;

static ARMED: AtomicBool = AtomicBool::new(false);
static OPENS: AtomicU64 = AtomicU64::new(0);
static PREPARES: AtomicU64 = AtomicU64::new(0);
static SITES: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

thread_local! {
    /// The same two counts for the current thread alone, which a test reads
    /// so that the stores other tests open at the same time stay out of it.
    static ON_THIS_THREAD: Cell<(u64, u64)> = const { Cell::new((0, 0)) };

    /// The SQL of each statement prepared on this thread while [`recording`]
    /// runs, `None` outside it.
    static RECORDED: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Start counting, for every connection opened from now on. A no-op in a
/// build without `test-support`.
pub fn arm() {
    if COUNTING {
        ARMED.store(true, Ordering::SeqCst);
    }
}

fn armed() -> bool {
    COUNTING && ARMED.load(Ordering::Relaxed)
}

/// The counts so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Store connections opened ([`Store::open`](super::Store::open) and the
    /// daemon's read-only probe of a store file).
    pub opens: u64,
    /// Statements prepared and run on a watched connection.
    pub prepares: u64,
    /// Opens by the source location that called `Store::open`.
    pub sites: BTreeMap<String, u64>,
}

impl Counts {
    /// What happened between `earlier` and `self`.
    pub fn since(&self, earlier: &Counts) -> Counts {
        let sites = self
            .sites
            .iter()
            .filter_map(|(site, n)| {
                let before = earlier.sites.get(site).copied().unwrap_or(0);
                (*n > before).then(|| (site.clone(), n - before))
            })
            .collect();
        Counts {
            opens: self.opens - earlier.opens,
            prepares: self.prepares - earlier.prepares,
            sites,
        }
    }
}

/// The counts so far, all zero when not armed.
pub fn snapshot() -> Counts {
    Counts {
        opens: OPENS.load(Ordering::SeqCst),
        prepares: PREPARES.load(Ordering::SeqCst),
        sites: SITES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone(),
    }
}

/// The opens and prepares made on the current thread so far.
pub fn on_this_thread() -> (u64, u64) {
    ON_THIS_THREAD.with(Cell::get)
}

/// Run `f` and answer, beside its result, the SQL of every statement it
/// prepared on this thread, in order: the counted prepares, by name. Empty
/// when not armed.
pub fn recording<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
    RECORDED.with(|r| *r.borrow_mut() = Some(Vec::new()));
    let out = f();
    let sql = RECORDED.with(|r| r.borrow_mut().take()).unwrap_or_default();
    (out, sql)
}

/// Count one store open made from `site`.
pub(crate) fn opened(site: &Location<'_>) {
    if !armed() {
        return;
    }
    OPENS.fetch_add(1, Ordering::SeqCst);
    ON_THIS_THREAD.with(|n| n.set((n.get().0 + 1, n.get().1)));
    let key = format!("{}:{}", site.file(), site.line());
    *SITES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(key)
        .or_default() += 1;
}

/// Count the statements `conn` prepares from now on.
pub(crate) fn watch(conn: &Connection) {
    if !armed() {
        return;
    }
    // SAFETY: the handle is the live connection `conn` owns; the callback is
    // a plain function with no context pointer, and it stays installed until
    // the connection closes, which unregisters it with the connection.
    unsafe {
        ffi::sqlite3_trace_v2(
            conn.handle(),
            ffi::SQLITE_TRACE_STMT as c_uint,
            Some(on_trace),
            std::ptr::null_mut(),
        );
    }
}

/// The `SQLITE_TRACE_STMT` callback: `p` is the statement, `x` its SQL.
unsafe extern "C" fn on_trace(
    kind: c_uint,
    _ctx: *mut c_void,
    p: *mut c_void,
    x: *mut c_void,
) -> c_int {
    if kind != ffi::SQLITE_TRACE_STMT as c_uint {
        return 0;
    }
    // A trigger's body reports itself as a run that starts with `--`; it is
    // part of the statement that fired it, not a prepare of its own.
    let sql = x as *const c_char;
    if !sql.is_null() && *sql == b'-' as c_char && *sql.add(1) == b'-' as c_char {
        return 0;
    }
    let stmt = p as *mut ffi::sqlite3_stmt;
    if ffi::sqlite3_stmt_status(stmt, ffi::SQLITE_STMTSTATUS_RUN, 0) == 0 {
        PREPARES.fetch_add(1, Ordering::SeqCst);
        ON_THIS_THREAD.with(|n| n.set((n.get().0, n.get().1 + 1)));
        RECORDED.with(|r| {
            if let Some(recorded) = r.borrow_mut().as_mut() {
                let text = ffi::sqlite3_sql(stmt);
                recorded.push(if text.is_null() {
                    String::new()
                } else {
                    std::ffi::CStr::from_ptr(text)
                        .to_string_lossy()
                        .into_owned()
                });
            }
        });
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    /// An open is counted once, with its call site, and a statement is
    /// counted when it is prepared, not again when a cached copy runs.
    #[test]
    fn an_open_and_a_fresh_prepare_count_and_a_cached_run_does_not() {
        const { assert!(COUNTING, "the tests build with mp-core's test-support") };
        arm();
        let dir = tempfile::tempdir().expect("tempdir");
        let before = on_this_thread();
        let global = snapshot();
        let store = Store::open(dir.path().join("store.sqlite3")).expect("a store");
        let site = format!("{}:{}", file!(), line!() - 1);
        let after_open = on_this_thread();
        assert_eq!(after_open.0 - before.0, 1, "one open");
        assert!(after_open.1 > before.1, "opening prepares its pragmas");
        assert_eq!(snapshot().since(&global).sites.get(&site), Some(&1));

        let run = |sql: &str| {
            let mut stmt = store.conn().prepare_cached(sql).expect("prepare");
            let _: i64 = stmt.query_row([], |row| row.get(0)).expect("row");
        };
        run("SELECT count(*) FROM messages");
        run("SELECT count(*) FROM messages");
        run("SELECT count(*) FROM messages");
        assert_eq!(
            on_this_thread().1 - after_open.1,
            1,
            "one prepare, two cached runs"
        );

        let _: i64 = store
            .conn()
            .query_row("SELECT count(*) FROM messages", [], |row| row.get(0))
            .expect("row");
        assert_eq!(
            on_this_thread().1 - after_open.1,
            2,
            "an uncached run prepares"
        );
    }
}
