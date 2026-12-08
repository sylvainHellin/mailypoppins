//! The account turn's watchdog (PERSO-394).
//!
//! On 2026-12-07 the tum account's turn was held for hours by a drafts
//! reconcile waiting on a dead IMAP connection, and the only sign of it was
//! the absence of log lines. An operation that holds an account's turn past
//! the threshold is now logged once at WARN, again once per further threshold
//! period, at INFO when it lets go, and reported by
//! [`AccountRuntime::stuck_turn`], which `daemon.status` and
//! `diagnostic.health` carry per account.
//!
//! Every test drives a runtime with injected hooks under tokio's paused
//! clock: a hook that stays pending is a turn held for as long as the test
//! advances the clock, with no network and no real waiting. Each test uses an
//! account name of its own, since the captured log is the whole binary's.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures::future::FutureExt;
use tempfile::TempDir;

use mailypoppins::config::AccountConfig;
use mailypoppins::daemon::runtime::account::{
    AccountRuntime, DraftsHook, DrainHook, TickHooks, TickKind,
};

/// The threshold for an account with no body-fetch budget, derived from the
/// issue rather than from the code: fifteen minutes.
const THRESHOLD: Duration = Duration::from_secs(15 * 60);

/// Every INFO-or-worse line the crate logged in this test binary, as
/// `LEVEL message`, captured by a logger installed once.
fn logged() -> Vec<String> {
    struct Capture(Mutex<Vec<String>>);
    impl log::Log for Capture {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() <= log::Level::Info
        }
        fn log(&self, record: &log::Record<'_>) {
            if self.enabled(record.metadata()) && record.target().starts_with("mailypoppins") {
                self.0
                    .lock()
                    .unwrap()
                    .push(format!("{} {}", record.level(), record.args()));
            }
        }
        fn flush(&self) {}
    }
    static CAPTURE: OnceLock<&'static Capture> = OnceLock::new();
    let capture = CAPTURE.get_or_init(|| {
        let capture: &'static Capture = Box::leak(Box::new(Capture(Mutex::new(Vec::new()))));
        log::set_logger(capture).expect("no other logger in this test binary");
        log::set_max_level(log::LevelFilter::Info);
        capture
    });
    capture.0.lock().unwrap().clone()
}

/// The captured lines at `level` that name `account` and mention the turn.
fn turn_lines(level: &str, account: &str) -> Vec<String> {
    logged()
        .into_iter()
        .filter(|line| {
            line.starts_with(&format!("{level} "))
                && line.contains(&format!("{account}:"))
                && line.contains("turn")
        })
        .collect()
}

/// A configured account with no server and no body-fetch budget.
fn account_config(name: &str) -> AccountConfig {
    let mut cfg = AccountConfig {
        name: name.to_string(),
        default_from: format!("{name}@example.com"),
        ..Default::default()
    };
    cfg.imap.body_fetch_deadline_secs = 0;
    cfg
}

/// Drains that do nothing and a body that returns at once.
fn quiet_hooks() -> TickHooks {
    let quiet: DrainHook = Arc::new(|_ctx| async { String::new() }.boxed());
    TickHooks {
        outbox: Arc::clone(&quiet),
        mutations: quiet,
        body: Arc::new(|_ctx| async { Ok(()) }.boxed()),
    }
}

/// A started runtime for `name` built from `hooks`, in a tempdir the caller
/// keeps alive.
fn runtime(name: &str, hooks: TickHooks) -> (TempDir, AccountRuntime) {
    logged();
    let root = TempDir::new().expect("tempdir");
    let dir = root.path().join("accounts").join(name);
    std::fs::create_dir_all(&dir).expect("account dir");
    let runtime =
        AccountRuntime::start_at_with_hooks(&dir, account_config(name), 1, hooks).expect("start");
    (root, runtime)
}

/// A drafts reconcile that never returns on its own: a dead IMAP connection
/// nobody wakes. It holds the turn until the test lets it go, and is warned
/// about once past the threshold and not before, then once per further
/// threshold period rather than on every tick; `stuck_turn` reports it from
/// the threshold on, and its release is logged once it lets go.
#[tokio::test(start_paused = true)]
async fn a_reconcile_that_never_returns_is_warned_once_past_the_threshold() {
    let account = "watched-reconcile";
    let release = Arc::new(tokio::sync::Notify::new());
    let hook: DraftsHook = {
        let release = Arc::clone(&release);
        Arc::new(move || {
            let release = Arc::clone(&release);
            async move { release.notified().await }.boxed()
        })
    };
    let (_root, runtime) = runtime(account, quiet_hooks());
    let runtime = Arc::new(runtime.with_drafts_hook(hook));
    let reconcile = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        async move { runtime.reconcile_drafts().await }
    });
    tokio::time::sleep(Duration::from_millis(1)).await;
    assert!(runtime.turn_held(), "the reconcile holds the turn");

    tokio::time::sleep(THRESHOLD - Duration::from_secs(2)).await;
    assert_eq!(runtime.stuck_turn(), None, "not stuck before the threshold");
    assert!(
        turn_lines("WARN", account).is_empty(),
        "no warning before the threshold: {:?}",
        turn_lines("WARN", account)
    );

    tokio::time::sleep(Duration::from_secs(3)).await;
    let stuck = runtime.stuck_turn().expect("stuck past the threshold");
    assert_eq!(stuck.operation, "the drafts reconcile");
    assert!(
        (900..=902).contains(&stuck.held_secs),
        "held for the threshold, got {}s",
        stuck.held_secs
    );
    assert!(
        chrono::DateTime::parse_from_rfc3339(&stuck.since).is_ok(),
        "since is RFC3339: {}",
        stuck.since
    );
    let warned = turn_lines("WARN", account);
    assert_eq!(warned.len(), 1, "one warning: {warned:?}");
    assert!(
        warned[0].contains("the drafts reconcile") && warned[0].contains("15m"),
        "the warning names the operation and how long: {}",
        warned[0]
    );

    // Most of a further threshold period: no second line yet.
    tokio::time::sleep(THRESHOLD - Duration::from_secs(60)).await;
    assert_eq!(
        turn_lines("WARN", account).len(),
        1,
        "not repeated per tick"
    );
    tokio::time::sleep(Duration::from_secs(120)).await;
    let warned = turn_lines("WARN", account);
    assert_eq!(warned.len(), 2, "once per further period: {warned:?}");
    assert!(warned[1].contains("30m"), "{}", warned[1]);
    assert!(
        turn_lines("INFO", account).is_empty(),
        "no release line while it holds the turn"
    );

    release.notify_one();
    assert!(reconcile.await.unwrap(), "the reconcile ran");
    assert!(!runtime.turn_held());
    assert_eq!(runtime.stuck_turn(), None, "released");
    let released = turn_lines("INFO", account);
    assert_eq!(released.len(), 1, "one release line: {released:?}");
    assert!(
        released[0].contains("the drafts reconcile")
            && released[0].contains("released")
            && released[0].contains("31m"),
        "the release names the operation and how long: {}",
        released[0]
    );

    // The watchdog went with the turn: nothing more however long it waits.
    tokio::time::sleep(THRESHOLD * 3).await;
    assert_eq!(turn_lines("WARN", account).len(), 2);
    assert_eq!(turn_lines("INFO", account).len(), 1);
}

/// A tick whose sync body never returns is reported as that tick's body,
/// so the status line says which part of the tick is stuck.
#[tokio::test(start_paused = true)]
async fn a_sync_body_that_never_returns_is_named_as_the_body_of_its_tick() {
    let account = "watched-body";
    let hooks = TickHooks {
        body: Arc::new(|_ctx| std::future::pending().boxed()),
        ..quiet_hooks()
    };
    let (_root, runtime) = runtime(account, hooks);
    let runtime = Arc::new(runtime);
    let tick = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        async move { runtime.tick(TickKind::Quick).await }
    });

    tokio::time::sleep(THRESHOLD - Duration::from_secs(2)).await;
    assert_eq!(runtime.stuck_turn(), None);
    assert!(turn_lines("WARN", account).is_empty());

    tokio::time::sleep(Duration::from_secs(3)).await;
    let stuck = runtime.stuck_turn().expect("stuck past the threshold");
    assert_eq!(stuck.operation, "the sync body of a Quick tick");
    let warned = turn_lines("WARN", account);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(
        warned[0].contains("the sync body of a Quick tick"),
        "{}",
        warned[0]
    );
    tick.abort();
}

/// An operation that lets go of the turn before the threshold leaves no
/// trace: neither a warning nor a release line.
#[tokio::test(start_paused = true)]
async fn a_turn_held_under_the_threshold_logs_nothing() {
    let account = "watched-short";
    let hooks = TickHooks {
        body: Arc::new(|_ctx| {
            async {
                tokio::time::sleep(THRESHOLD - Duration::from_secs(10)).await;
                Ok(())
            }
            .boxed()
        }),
        ..quiet_hooks()
    };
    let (_root, runtime) = runtime(account, hooks);
    let outcome = runtime.tick(TickKind::Full).await;
    assert_eq!(outcome.error, None);
    assert_eq!(runtime.stuck_turn(), None);
    tokio::time::sleep(THRESHOLD * 2).await;
    assert!(turn_lines("WARN", account).is_empty());
    assert!(turn_lines("INFO", account).is_empty());
}
