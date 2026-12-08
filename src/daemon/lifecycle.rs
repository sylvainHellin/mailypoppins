//! `mp daemon run | start | status | stop | restart` (P2-U7),
//! `install-service | uninstall-service` (P6-U6), which [`super::service`]
//! owns - they write a login-start unit and call a service manager, and touch
//! a daemon only to hand a running one over to the service they install -
//! and `health | logs | support-bundle`
//! (P6-U8), which [`super::diagnostics`] answers.
//!
//! ## The three diagnostic commands
//!
//! They are the only commands in this file that handshake: health, the log and
//! a support bundle are domain methods behind the `initialize` gate, where
//! `daemon.status` and `daemon.stop` are lifecycle surface that answers in
//! front of it. None of them starts a daemon - `needs_daemon` answers `false`
//! for the whole `daemon` subtree - because a command that reports on a daemon
//! must not conjure the thing it reports on. All three refuse identically when
//! nothing answers, with the two lines `mp daemon status` already prints.
//!
//! ## The startup sequence, in order
//!
//! `run` does exactly this, and the order is load-bearing:
//!
//! 1. logging is already initialised by `main`, so a failure below is on disk;
//! 2. take the start lock, so two starters cannot both reach the bind;
//! 3. run `MIG-04`, before anything reads the config directory;
//! 4. load the config, tolerating a missing `config.toml` as zero accounts;
//! 5. ensure `<data_dir>/runtime` exists at mode 0700;
//! 6. classify whatever is at the socket path and remove it only if stale;
//! 7. bind the socket at mode 0600;
//! 8. write `daemon.pid` and `daemon.json`;
//! 9. serve until `daemon.stop`, SIGTERM or SIGINT, run the eight steps of
//!    [`super::shutdown`], then unlink all three.
//!
//! ## The shutdown sequence, in order
//!
//! `daemon.stop` and a signal run the same eight steps, which
//! [`super::shutdown`] owns and documents: mark, cancel the holds, announce,
//! answer, sit out the grace, stop the watchers and the runtimes, report, and
//! only then unlink. `run` sees the last of them: [`serve`] returns once the
//! sequence is done, and [`cleanup`] removes the three files this daemon
//! wrote and nobody else's.
//!
//! ## Who holds the start lock
//!
//! `start` holds it across spawn *and* readiness, because releasing it at spawn
//! time would let a second starter observe a socket that the first daemon has
//! not bound yet and spawn a second daemon. The child it spawns therefore must
//! not try to take the same lock, and is told so through
//! `MAILYPOPPINS_DAEMON_START_LOCK_HELD=1`, an internal variable no user sets
//! and no flag exposes. A `mp daemon run` typed by hand takes the lock itself
//! and releases it once the socket is bound and the runtime files are written.
//!
//! ## Readiness
//!
//! Readiness is a real `daemon.status` round trip over the socket, not the
//! existence of a file: a socket inode appears before `accept` does, and the
//! whole point of `mp daemon start` returning is that the next command can
//! connect. The round trip goes through `mp-client`, but without an
//! `initialize`: `daemon.status` and `daemon.stop` are lifecycle surface and
//! answer before a handshake, which is exactly what lets these commands
//! describe and end a daemon whose protocol range they cannot negotiate.
//!
//! The wait has two bounds (PERSO-109). Within the answer window
//! (`--timeout-secs`) it waits for an answer whatever it finds. Past the window
//! a socket that accepts the connect is a daemon that is bound and alive and
//! not answering yet, so the wait goes on up to [`STARTUP_CEILING`]; a socket that refuses
//! the connect, a stale file a dead daemon left included, is no daemon at all
//! and ends the wait at the window.

use std::fs::{self, File, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use colored::Colorize;
use log::{error, info, warn};
use serde_json::{json, Value};
use tokio::sync::watch;

use mp_client::{ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::{PROTOCOL_MAX, PROTOCOL_MIN};

use super::config::{start_configured, ConfigState, ConfigStore};
use super::runtime::{
    self, acquire_restart_lock, acquire_start_lock, ensure_runtime_dir, instance_path, pid_path,
    probe_socket, remove_stale_socket, socket_path, InstanceMeta, SocketProbe, StartLock,
};
use super::server::{serve, DaemonState};
use super::shutdown::DEFAULT_GRACE_SECS;

/// Test-only hook: make `run` exit nonzero after logging is up and before the
/// socket is bound, so `mp daemon start` has a deterministic dead child to
/// report. Pinned by `tests/daemon_lifecycle.rs`; no flag exposes it.
pub const FAIL_START_ENV: &str = "MAILYPOPPINS_DAEMON_FAIL_START";

/// Test-only hook: how long, in milliseconds, a daemon on a profile waits
/// with no client before it stops ([`IDLE_EXIT_AFTER`] when unset). Pinned by
/// `tests/cli_profile.rs`; no flag exposes it.
pub const IDLE_EXIT_ENV: &str = "MAILYPOPPINS_DAEMON_IDLE_EXIT_MS";

/// How long a daemon on a profile waits after its last client left before it
/// stops (PERSO-176): long enough for a chain of commands or a TUI restart to
/// find it still there, short enough that a demo leaves nothing running.
pub const IDLE_EXIT_AFTER: Duration = Duration::from_secs(60);

/// Test-only hook: wait this many milliseconds before the login gate reads
/// the refusals the daemon before this one kept, so a start that dialled
/// before it read them is seen to (PERSO-309).
///
/// Declared in [`super::config`], where the daemon reads it, and re-exported
/// here with the other hooks. Documented in `docs/daemon-operations.md`.
pub use super::config::FAKE_GATE_DELAY_ENV;

/// Test-only hook: flip every configured account to `ready` this many
/// milliseconds after the **first** `state.bootstrap`, so an `opening`
/// snapshot converges by event without waiting for a runtime to come up.
///
/// Declared in [`super::state`], where the daemon reads it and where
/// `tests/daemon_bootstrap.rs` imports it, and re-exported here so the daemon's
/// four environment hooks are named in one place. Documented in
/// `docs/daemon-operations.md` beside them.
pub use super::state::FAKE_READY_ENV;

/// Test-only hook: commit this many `MailboxCounts` changes against the first
/// configured account after **every** `state.bootstrap`, so a connection's
/// outbound queue can be filled while Phase 3a still commits nothing of its
/// own.
///
/// Declared in [`super::state::events`], where the daemon reads it and where
/// `tests/daemon_events.rs` imports it, and re-exported here with the other
/// hooks. Documented in `docs/daemon-operations.md` beside them.
pub use super::state::events::FAKE_EVENT_BURST_ENV;

/// Test-only hook: register the fake `test.operation` method, so a client can
/// start, watch and cancel a long-running operation while Phase 3a still has no
/// real one to start.
///
/// Declared in [`super::operations`], where the daemon reads it and where
/// `tests/daemon_operations.rs` imports it, and re-exported here with the other
/// hooks. Documented in `docs/daemon-operations.md` beside them.
pub use super::operations::FAKE_OPERATIONS_ENV;

/// Test-only hook: commit one `sync.completed` outcome per element of a JSON
/// array after **every** `state.bootstrap`, so a client can watch a tick's
/// typed outcome arrive while Phase 3b still schedules no tick.
///
/// Declared in [`super::sync_outcome`], where the daemon reads it and where
/// `tests/daemon_sync_outcome.rs` imports it, and re-exported here with the
/// other hooks. Documented in `docs/daemon-operations.md` beside them.
pub use super::sync_outcome::FAKE_SYNC_OUTCOME_ENV;

/// Internal handshake between `start` and the `run` it spawns: the parent holds
/// the start lock, so the child must not block on it.
const START_LOCK_HELD_ENV: &str = "MAILYPOPPINS_DAEMON_START_LOCK_HELD";

/// Success.
const EXIT_OK: i32 = 0;
/// Generic failure, and `status` when no daemon runs.
const EXIT_ERROR: i32 = 1;
/// Daemon unavailable or failed to start (plan section 3.0). Public because a
/// routed client command (`mp list-messages`, say) exits with it too, and the two must
/// not drift apart.
pub const EXIT_UNAVAILABLE: i32 = 4;

/// How often a bounded wait re-checks its condition.
const POLL: Duration = Duration::from_millis(25);

/// Timeout for a single request/response on the admin socket.
const RPC_TIMEOUT: Duration = Duration::from_secs(5);

/// The default answer window of `mp daemon start` and `mp daemon restart`, in
/// seconds: how long they wait for an answer from a socket nothing has bound.
const ANSWER_WINDOW_SECS: u64 = 10;

/// How long a start waits, in all, for a daemon that has bound its socket but
/// not answered yet (PERSO-109). The daemon used to open every store before it
/// answered, and a 1.6 GB store's integrity check took about 10 s; it now
/// answers first and opens the stores account by account, so this bounds what
/// is left of its startup, which a busy machine can still stretch past the
/// window. A window longer than this is the bound instead.
pub const STARTUP_CEILING: Duration = Duration::from_secs(120);

/// The line `mp daemon start` and `restart` print on stderr once the answer
/// window has passed with a daemon bound and not answering yet.
const STILL_OPENING: &str = "daemon is up and not answering yet, waiting";

/// The file `mp daemon start` points a detached daemon's stdio at.
///
/// Public because the client's exit-4 diagnostic names it too
/// ([`super::client::unavailable`]), and two spellings of the same path would
/// eventually become two paths.
pub fn daemon_log_path() -> PathBuf {
    crate::config::logs_dir().join("daemon.log")
}

/// `mp daemon <action>`.
#[derive(Clone, Debug, clap::Subcommand)]
pub enum DaemonAction {
    /// Run the daemon in the foreground; never connects to another daemon
    Run {
        /// Echo lifecycle logs to stderr as well as to the log directory
        #[arg(long)]
        foreground_logs: bool,
    },
    /// Start the daemon (via the login service if installed) and return once it answers
    Start {
        /// Seconds to wait for the daemon to answer; one that has bound its socket gets up to 120
        #[arg(long, default_value_t = ANSWER_WINDOW_SECS)]
        timeout_secs: u64,
        /// The caller met a daemon shutting down, so a login service is restarted rather than started.
        ///
        /// The desktop app passes it after a daemon refused it as shutting
        /// down (PERSO-176): that daemon may be gone by the time this command
        /// probes, and the service manager may still count it running, so this
        /// command could not tell on its own. Hidden, since only a client that
        /// saw the refusal can know it.
        #[arg(long, hide = true)]
        after_stopping: bool,
    },
    /// Report whether a daemon is running against this data directory
    Status {
        /// Print one JSON object instead of a human-readable summary
        #[arg(long)]
        json: bool,
    },
    /// Ask the running daemon to shut down
    Stop {
        /// Seconds to wait for the daemon to go away, counted after the grace
        #[arg(long, default_value_t = 10)]
        timeout_secs: u64,
        /// Seconds the daemon may spend settling work in flight (0 waits none)
        #[arg(long)]
        grace_secs: Option<u64>,
    },
    /// Stop the running daemon and start this executable's (via the login service if installed)
    Restart {
        /// Seconds the daemon may spend settling work in flight (0 waits none)
        #[arg(long)]
        grace_secs: Option<u64>,
        /// Seconds to wait for the new daemon to answer; one that has bound its socket gets up to 120
        #[arg(long, default_value_t = ANSWER_WINDOW_SECS)]
        timeout_secs: u64,
    },
    /// Install the login-start service for this user and enable it
    InstallService {
        /// Replace a service file whose content differs from this version's
        #[arg(long)]
        force: bool,
        /// Report whether a service is installed and is the file this version
        /// writes, and write nothing
        #[arg(long)]
        check: bool,
    },
    /// Disable the login-start service and remove its file
    UninstallService,
    /// Report the running daemon's health, its counters and its checks
    Health {
        /// Print one JSON object instead of a human-readable block
        #[arg(long)]
        json: bool,
    },
    /// Print the tail of the daemon's own structured log
    Logs {
        /// How many lines to print, at most 5000
        #[arg(long, default_value_t = 200)]
        lines: u64,
        /// Print only lines at or above this level (trace, debug, info, warn, error)
        #[arg(long)]
        level: Option<String>,
        /// Print the wire answer as one JSON object instead of the lines
        #[arg(long)]
        json: bool,
    },
    /// Write a redacted support bundle and say what went into it
    SupportBundle {
        /// Where the bundle directory goes; below the data directory by default
        out: Option<PathBuf>,
        /// Copy every value verbatim, credentials included
        #[arg(long)]
        no_redact: bool,
    },
}

/// Run one lifecycle command and return the process exit code.
pub async fn dispatch(action: DaemonAction) -> i32 {
    let outcome = match action {
        DaemonAction::Run { foreground_logs } => run(foreground_logs).await.map(|()| EXIT_OK),
        DaemonAction::Start {
            timeout_secs,
            after_stopping,
        } => {
            let before = if after_stopping {
                Before::Stopping
            } else {
                Before::Unknown
            };
            start_command(Duration::from_secs(timeout_secs), before).await
        }
        DaemonAction::Status { json } => status(json).await,
        DaemonAction::Stop {
            timeout_secs,
            grace_secs,
        } => stop(Duration::from_secs(timeout_secs), grace_secs).await,
        DaemonAction::Restart {
            grace_secs,
            timeout_secs,
        } => restart(grace_secs, Duration::from_secs(timeout_secs)).await,
        DaemonAction::InstallService { force, check } => {
            super::service::install(force, check).await
        }
        DaemonAction::UninstallService => super::service::uninstall(),
        DaemonAction::Health { json } => health(json).await,
        DaemonAction::Logs { lines, level, json } => logs(lines, level, json).await,
        DaemonAction::SupportBundle { out, no_redact } => support_bundle(out, no_redact).await,
    };
    match outcome {
        Ok(code) => code,
        Err(e) => {
            error!("[daemon] {e:#}");
            eprintln!("{} {e:#}", "\u{2717}".red());
            EXIT_ERROR
        }
    }
}

// ---------------------------------------------------------------------------
// run
// ---------------------------------------------------------------------------

/// Foreground daemon mode.
async fn run(foreground_logs: bool) -> Result<()> {
    let echo = |line: &str| {
        info!("[daemon] {line}");
        if foreground_logs {
            eprintln!("{line}");
        }
    };
    echo("starting");

    // The test hook lives here on purpose: after logging, before the lock and
    // before the socket, so a forced failure leaves nothing on disk to clean up.
    if env_flag(FAIL_START_ENV) {
        bail!("{FAIL_START_ENV} is set: failing before the socket is bound");
    }

    // The parent of a detached start already holds the lock (see the module
    // docs); a hand-typed `run` takes it here and releases it below.
    let start_lock = if env_flag(START_LOCK_HELD_ENV) {
        None
    } else {
        match acquire_start_lock()? {
            Some(guard) => Some(guard),
            None => bail!(
                "another daemon is starting against {}; wait for it or run `mp daemon status`",
                crate::config::mailypoppins_data_dir().display()
            ),
        }
    };

    // MIG-04 before the first config read, and fatal: the alternative is a
    // daemon serving an empty config while the real one sits in the old place.
    crate::config::migrate_legacy_config_dir()?;

    // A missing config.toml is not a startup failure: the daemon serves zero
    // accounts until one is written (the plan's Daemon-lifecycle section). The
    // handshake reports which of the three cases this daemon is in, so a client
    // can tell "no accounts yet" from "your config does not parse".
    let config_path = crate::config::config_path();
    let (state, loaded) = if !config_path.exists() {
        echo(&format!("no config at {}", config_path.display()));
        (ConfigState::Absent, crate::config::GlobalConfig::default())
    } else {
        match crate::config::load_global_config_with_warnings() {
            Ok((config, warnings)) => {
                echo(&format!(
                    "config loaded, {} accounts",
                    config.accounts.len()
                ));
                // Already in the log through the load; a foreground daemon
                // says it on the terminal too (PERSO-118).
                if foreground_logs {
                    for warning in &warnings {
                        eprintln!("{}: {warning}", config_path.display());
                    }
                }
                (ConfigState::Ok, config)
            }
            Err(e) => {
                warn!("[daemon] no usable config, serving zero accounts: {e:#}");
                if foreground_logs {
                    eprintln!("no usable config, serving zero accounts: {e:#}");
                }
                (
                    ConfigState::Invalid(format!("{e:#}")),
                    crate::config::GlobalConfig::default(),
                )
            }
        }
    };
    // Before any account runtime starts: the watchers and the scheduled ticks
    // read passwords with no client call to open the backend for them
    // (PERSO-170).
    super::config::open_secrets_backend(&state, &loaded).await;

    // The daemon owns the configuration from here: `config.*` reads and swaps
    // this store, and nothing else re-reads the file.
    // Account runtimes are on (P5-U8): a daemon that started none would be a
    // daemon that is nobody's engine, which is what the TUI cutover ends.
    // The one exception is the test-only readiness hook, which reports every
    // account's state itself: a runtime starting beside it would be a second
    // writer of the same state, landing before or after the hook's commit by
    // the wall clock, together with the health check its report refreshes.
    let account_runtimes = super::state::fake_ready_delay().is_none();
    let config = Arc::new(ConfigStore::new(
        config_path.clone(),
        state,
        loaded,
        account_runtimes,
    ));

    ensure_runtime_dir()?;
    let socket = socket_path();
    match probe_socket(&socket) {
        SocketProbe::Live => bail!(
            "a daemon is already listening on {}; stop it first with `mp daemon stop`",
            socket.display()
        ),
        SocketProbe::Stale => remove_stale_socket(&socket)?,
        SocketProbe::Unsafe { reason } => bail!("refusing to bind {}: {reason}", socket.display()),
        SocketProbe::Absent => {}
    }
    // No daemon answers and the start lock is ours, so whatever a previous
    // daemon materialised is nobody's any more.
    super::handles::remove_leftover_handles();
    // A wizard abandoned and never run again would keep its staged sign-in
    // forever if only a candidate sign-in swept them; the same day of grace
    // holds here, so a wizard still running in a client keeps its own.
    if let Err(e) = crate::oauth2::sweep_staged_tokens() {
        warn!("[daemon] could not drop the abandoned staged sign-ins: {e:#}");
    }
    // Before any runtime dials, and after the secrets backend opened above,
    // which holds the key their file is hashed under: the refused logins
    // the daemon before this one kept are held on, so no start sends a
    // refused password again (PERSO-309). On a blocking thread, as the
    // backend opened: a keyring answers in its own time.
    super::config::login_gate_task(crate::login_gate::keep).await;

    let listener = bind_socket(&socket)?;
    echo(&format!("listening on {}", socket.display()));

    let meta = InstanceMeta {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        protocol_min: PROTOCOL_MIN,
        protocol_max: PROTOCOL_MAX,
        instance_id: new_instance_id(),
        pid: std::process::id(),
        started_at: Utc::now().to_rfc3339(),
        data_dir: canonical(&crate::config::mailypoppins_data_dir()),
        config_dir: canonical(&crate::config::config_dir()),
    };
    write_runtime_files(&meta)?;

    // The lock covered exactly the start sequence; from here the bound socket
    // is what excludes a second daemon.
    drop(start_lock);

    let state = Arc::new(DaemonState::new(meta, config));
    if state.config.account_runtimes {
        spawn_account_runtimes(Arc::clone(&state));
    }
    // Watching drafts opens no store and takes no engine lock (P3b-U10), so it
    // is started beside the runtimes rather than by one. It stops at step 6 of
    // the shutdown, which is what "closes watchers" means for the one watcher
    // that is not an account runtime's.
    super::watch::spawn(
        Arc::clone(&state.watch),
        Arc::clone(&state.canonical),
        Arc::clone(&state.runtimes),
        state.shutdown.watchers_stopped(),
    );
    spawn_diagnostic_sweep(Arc::clone(&state));
    // The reminder task reads the calendar cache and takes no engine lock,
    // so it starts beside the runtimes and stops with the watchers.
    super::reminders::spawn(
        Arc::clone(&state.reminders),
        Arc::clone(&state.canonical),
        Arc::clone(&state.config),
        state.shutdown.watchers_stopped(),
    );
    let (shutdown, _) = watch::channel(false);
    spawn_signal_watch(Arc::clone(&state), shutdown.clone())?;
    if let Some(after) = idle_exit_after() {
        echo(&format!(
            "on profile {}: stopping {} ms after the last client leaves",
            mp_core::profile::active().unwrap_or_default(),
            after.as_millis()
        ));
        spawn_idle_exit(Arc::clone(&state), shutdown.clone(), after);
    }

    let result = serve(listener, Arc::clone(&state), shutdown).await;
    cleanup(&state.meta);
    echo("stopped");
    result
}

/// Bind the Unix socket at mode 0600 with no window at a looser mode.
///
/// `umask` is set around the bind because the kernel applies it to the socket
/// inode at creation time; the explicit `set_permissions` afterwards is the
/// belt to that braces, since [`probe_socket`] treats any other mode as unsafe.
fn bind_socket(path: &Path) -> Result<tokio::net::UnixListener> {
    // SAFETY: `umask` cannot fail and takes no pointer. The daemon has no other
    // thread creating files at this point in startup.
    let previous = unsafe { libc::umask(0o177) };
    let bound = tokio::net::UnixListener::bind(path);
    // SAFETY: as above; restores what the process had.
    unsafe { libc::umask(previous) };
    let listener =
        bound.with_context(|| format!("binding the daemon socket {}", path.display()))?;
    fs::set_permissions(path, Permissions::from_mode(0o600))
        .with_context(|| format!("setting mode 0600 on {}", path.display()))?;
    Ok(listener)
}

/// Write `daemon.pid` (a bare decimal pid) and `daemon.json` ([`InstanceMeta`]).
fn write_runtime_files(meta: &InstanceMeta) -> Result<()> {
    let pid_file = pid_path();
    fs::write(&pid_file, format!("{}\n", meta.pid))
        .with_context(|| format!("writing {}", pid_file.display()))?;
    fs::set_permissions(&pid_file, Permissions::from_mode(0o600)).ok();

    let instance_file = instance_path();
    let json = serde_json::to_string_pretty(meta).context("serialising daemon.json")?;
    fs::write(&instance_file, format!("{json}\n"))
        .with_context(|| format!("writing {}", instance_file.display()))?;
    fs::set_permissions(&instance_file, Permissions::from_mode(0o600)).ok();
    Ok(())
}

/// Unlink the socket, the pid file and the instance file, but only the ones
/// this daemon owns.
///
/// "Removes only its own socket" is a plan requirement, and the same reasoning
/// covers the other two: a daemon that started after us must not have its
/// metadata deleted by our shutdown.
///
/// Two guards, not one. The socket and `daemon.json` go only while
/// `daemon.json` still names *this* instance, which is what says whose runtime
/// directory this currently is; `daemon.pid` goes only while it still holds
/// *this* process's pid, which is the fact that file carries and the one a
/// successor would have overwritten. The socket used to be removed
/// unconditionally, which is the one path by which a slow shutdown could
/// unlink a *successor's* socket: a daemon that started after us wrote its own
/// `daemon.json` over ours, so the file that named us names it, and the check
/// that already protected its metadata now protects its socket too.
fn cleanup(meta: &InstanceMeta) {
    let ours = read_instance_meta().is_some_and(|other| other.instance_id == meta.instance_id);
    if ours {
        let socket = socket_path();
        if let Err(e) = fs::remove_file(&socket) {
            if e.kind() != std::io::ErrorKind::NotFound {
                warn!("[daemon] could not remove {}: {e}", socket.display());
            }
        }
        let _ = fs::remove_file(instance_path());
    }
    if fs::read_to_string(pid_path())
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .is_some_and(|pid| pid == meta.pid)
    {
        let _ = fs::remove_file(pid_path());
    }
}

/// Shut the daemon down on SIGTERM or SIGINT.
///
/// A signal is a `daemon.stop` with the default grace and nobody to answer: it
/// runs the same eight steps, so a service manager stopping a unit gets the
/// same announcement, the same cancelled holds and the same released locks a
/// typed command gets. The only step it skips is the report, which has no
/// connection to travel on.
fn spawn_signal_watch(state: Arc<DaemonState>, shutdown: watch::Sender<bool>) -> Result<()> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut term = signal(SignalKind::terminate()).context("installing the SIGTERM handler")?;
    let mut interrupt = signal(SignalKind::interrupt()).context("installing the SIGINT handler")?;
    tokio::spawn(async move {
        let which = tokio::select! {
            _ = term.recv() => "SIGTERM",
            _ = interrupt.recv() => "SIGINT",
        };
        info!("[daemon] {which} received, shutting down");
        super::shutdown::request(&state, &shutdown, None, false);
    });
    Ok(())
}

/// How long this daemon waits with no client before it stops: never on the
/// default profile, whose daemon is the long-lived one the login service
/// runs, and [`IDLE_EXIT_AFTER`] (or [`IDLE_EXIT_ENV`]) on a profile, whose
/// daemon starts on demand and stops once its last window closes (PERSO-176).
/// An unparseable or zero hook means the default, as with the other hooks.
fn idle_exit_after() -> Option<Duration> {
    mp_core::profile::active()?;
    let hook = std::env::var(IDLE_EXIT_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0);
    Some(hook.map_or(IDLE_EXIT_AFTER, Duration::from_millis))
}

/// Stop the daemon through the orderly shutdown once it has had no client for
/// `after`, counting from the moment the last one left.
///
/// It polls rather than hooking the disconnect: the count of accepted
/// connections moving tells a command that came and went between two polls
/// from no client at all, and a daemon nobody ever connected to waits, since
/// no window has closed yet.
fn spawn_idle_exit(state: Arc<DaemonState>, shutdown: watch::Sender<bool>, after: Duration) {
    let poll = (after / 4).clamp(Duration::from_millis(10), Duration::from_secs(1));
    tokio::spawn(async move {
        let mut seen = super::server::connections_accepted();
        let mut idle_since: Option<Instant> = None;
        loop {
            tokio::time::sleep(poll).await;
            let accepted = super::server::connections_accepted();
            let busy = accepted != seen || state.canonical.subscriber_count() > 0;
            seen = accepted;
            if accepted == 0 || busy {
                idle_since = None;
                continue;
            }
            let since = *idle_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= after {
                info!(
                    "[daemon] no client for {} ms on a profile, shutting down",
                    after.as_millis()
                );
                super::shutdown::request(&state, &shutdown, None, false);
                return;
            }
        }
    });
}

/// Start one account runtime per configured account, off the startup path
/// (P3b-U4).
///
/// Off it on purpose: `start` takes the account's engine lock and opens SQLite,
/// so it runs on `spawn_blocking` and the socket is accepting connections
/// while the stores open. Until a start comes back its account is `opening`,
/// which is exactly what an empty [`RuntimeTable`](super::server::RuntimeTable)
/// entry reports, so a client that connects during the window sees a state
/// rather than a gap.
///
/// Each result is committed through [`CanonicalState::apply`], so a
/// bootstrapped client learns about it as an `account.state_changed` event
/// rather than by polling. The table is filled *before* the change is applied,
/// so a client that reacts to the event and immediately asks `daemon.status`
/// cannot be told the account is still opening.
///
/// No tick is scheduled here. A periodic tick is the Phase 5/6 scheduler's; a
/// runtime this phase holds the engine lock, drains nothing on its own and
/// serves reads.
///
/// Each start runs under a shared hold on the configuration's swap lock
/// ([`start_configured`]), because the socket is already open: a `config.set`
/// that removed or changed an account while its startup start was in flight
/// would otherwise race it. The hold is shared, so the starts still run in
/// parallel with one another.
fn spawn_account_runtimes(state: Arc<DaemonState>) {
    for account_config in state.config.accounts().iter() {
        let state = Arc::clone(&state);
        let account = account_config.name.clone();
        // Marked here, before the daemon serves, rather than by the task: a
        // call that arrived before the task ran would otherwise find the
        // account unmarked and open the store itself (PERSO-109).
        let mark = super::opening::begin(&account);
        tokio::spawn(async move {
            let started =
                start_configured(&state.config, &state.runtimes, &state.canonical, &account).await;
            // The start lifts the mark before it commits; this covers the
            // account that left the configuration, or that a swap started,
            // before this start ran, and a start that panicked.
            drop(mark);
            if !started {
                return;
            }
            super::config::spawn_first_sync_if_new(
                &state.config,
                &state.runtimes,
                &state.canonical,
                &account,
            );
            // The runtime that just reported is half of `account:<name>`'s
            // verdict and all of `store_open`'s, so this is where a check flips
            // and where the event that announces it belongs.
            state.diagnostics.refresh();
        });
    }
}

/// Re-evaluate the health checks every
/// [`REFRESH_INTERVAL`](super::diagnostics::REFRESH_INTERVAL) until the daemon
/// stops (P6-U8).
///
/// A safety net rather than the trigger: an account runtime that reported and a
/// configuration reload both refresh at once, and what this catches is the
/// socket or the log file going away under a daemon nobody is talking to. It
/// stops at the same signal the draft watcher does, so a shutdown does not
/// publish a check about a daemon that is already leaving.
fn spawn_diagnostic_sweep(state: Arc<DaemonState>) {
    let mut stopping = state.shutdown.watchers_stopped();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = stopping.changed() => {
                    if changed.is_err() || *stopping.borrow() {
                        return;
                    }
                }
                _ = tokio::time::sleep(super::diagnostics::REFRESH_INTERVAL) => {
                    state.diagnostics.refresh();
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------
// start
// ---------------------------------------------------------------------------

/// On-demand start: bring a daemon up the way `mp daemon start` does, and
/// print nothing.
///
/// Public because on-demand auto-start ([`super::client::client_session`])
/// uses this exact routine rather than a second one. Where this `mp`'s login
/// service is installed, the start is the service manager's ([`start_via`]),
/// so the daemon is the service's own and the service does not crash-loop
/// against a detached one holding the socket (PERSO-219). Anywhere else it is
/// the detached start: the start lock that makes two racing starters produce
/// one daemon, the stale-socket sweep, the `current_exe()` spawn into its own
/// session, and the early exit on a child that died.
///
/// `timeout` is the answer window, and a daemon that has bound its socket gets
/// up to [`STARTUP_CEILING`]; on-demand start passes its budget and no notice,
/// since it may not print into another command's output. `before` is what the
/// caller already met at the socket.
pub async fn start(timeout: Duration, before: Before) -> Result<i32> {
    start_via(
        super::service::start_route(super::service::StartKind::Start)?,
        timeout,
        Notice::Quiet,
        before,
    )
    .await
}

/// What the caller of a start already met at the socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Before {
    /// Nothing the start's own probe would not find.
    Unknown,
    /// A daemon that refused the caller as shutting down (PERSO-176), which
    /// may have gone by the time the start probes. A start through a login
    /// service is then the manager's restart, which [`start_via`] explains.
    Stopping,
}

/// The detached start, saying on stderr when it waits past the window if
/// `notice` asks.
async fn start_noting(timeout: Duration, notice: Notice) -> Result<i32> {
    let socket = socket_path();
    match probe(&socket, RPC_TIMEOUT).await {
        Probe::Answered => {
            info!("[daemon] start: a daemon is already running");
            return Ok(EXIT_OK);
        }
        // On its way out: once it has gone, this start is the one that brings
        // the next daemon up.
        Probe::Stopping => {
            if !outlast_stopping(&socket, timeout).await {
                return Ok(EXIT_UNAVAILABLE);
            }
        }
        // Bound and silent: a daemon that is still starting up, whose
        // start lock is already released. A second one spawned now would only
        // find the socket taken and exit.
        Probe::Bound => {
            info!("[daemon] start: a daemon is bound and not answering yet; waiting for it");
            return waited_for_another(timeout, notice).await;
        }
        Probe::Unbound => {}
    }

    let Some(_lock) = acquire_start_lock()? else {
        // Another starter is ahead of us; its daemon is the one daemon.
        return waited_for_another(timeout, notice).await;
    };

    // The socket may have outlived a crashed daemon; `run` would refuse to bind
    // over it, and this is the moment we hold the lock that makes removing it
    // safe.
    if matches!(probe_socket(&socket), SocketProbe::Stale) {
        remove_stale_socket(&socket)?;
    }

    let mut child = spawn_detached()?;
    let readiness = wait_ready(timeout, Some(&mut child), notice).await?;
    if let Readiness::Answered = readiness {
        return Ok(EXIT_OK);
    }
    // The child may still be alive but wedged; it is ours until we return, so
    // it does not get to outlive a failed start.
    let _ = child.kill();
    let _ = child.wait();
    report_start_failure(&match readiness {
        Readiness::Silent => silent_daemon(timeout),
        _ => "the daemon did not become ready in time".to_string(),
    });
    Ok(EXIT_UNAVAILABLE)
}

/// Wait up to `budget` for nothing to be listening on `socket`, and say
/// whether that happened.
///
/// What a client does with a daemon that refused its handshake as shutting
/// down, and what a start does with one whose `daemon.status` says it is
/// stopping, before starting the next one (PERSO-176): the stopping daemon
/// still holds the socket, and a daemon spawned beside it would refuse to
/// bind. A socket file nobody listens on counts as gone, since the start
/// sweeps it under its lock.
pub async fn wait_until_gone(socket: &Path, budget: Duration) -> bool {
    let deadline = Instant::now() + budget;
    loop {
        let listening = matches!(
            tokio::time::timeout(RPC_TIMEOUT, Connection::connect(socket)).await,
            Ok(Ok(_))
        );
        if !listening {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(POLL).await;
    }
}

/// Wait out a daemon whose `daemon.status` said it is stopping, reporting it
/// when it is still listening after `timeout`.
async fn outlast_stopping(socket: &Path, timeout: Duration) -> bool {
    info!("[daemon] start: the daemon is shutting down; waiting for it to go");
    if wait_until_gone(socket, timeout).await {
        return true;
    }
    report_start_failure(&format!(
        "the daemon is shutting down and was still listening after {}s",
        timeout.as_secs()
    ));
    false
}

/// Wait for a daemon this start did not spawn, and say why when it never
/// answers.
async fn waited_for_another(timeout: Duration, notice: Notice) -> Result<i32> {
    let what = match wait_ready(timeout, None, notice).await? {
        Readiness::Answered => return Ok(EXIT_OK),
        Readiness::Silent => silent_daemon(timeout),
        Readiness::Unbound | Readiness::Exited => {
            "the daemon another `mp daemon start` launched never became ready".to_string()
        }
    };
    report_start_failure(&what);
    Ok(EXIT_UNAVAILABLE)
}

/// The failure of a daemon that bound its socket and never answered, which
/// names the ceiling it was given.
fn silent_daemon(window: Duration) -> String {
    format!(
        "the daemon is listening but did not answer within {}s",
        STARTUP_CEILING.max(window).as_secs()
    )
}

/// Launch `mp daemon run` with its stdio in the daemon log and its own session.
fn spawn_detached() -> Result<Child> {
    let exe = std::env::current_exe().context("resolving this executable")?;
    let logs = crate::config::logs_dir();
    crate::config::create_private_dir_all(&logs)
        .with_context(|| format!("creating the log directory {}", logs.display()))?;
    let log_path = daemon_log_path();
    let out = File::options()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("opening the daemon log {}", log_path.display()))?;
    let err = out.try_clone().context("duplicating the daemon log")?;

    let mut command = Command::new(&exe);
    command
        .args(["daemon", "run"])
        .env(START_LOCK_HELD_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    // SAFETY: `setsid` is async-signal-safe and is the whole body of the hook;
    // it detaches the daemon from the launching terminal's session so a closed
    // terminal cannot take it down.
    unsafe {
        use std::os::unix::process::CommandExt;
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let child = command
        .spawn()
        .with_context(|| format!("spawning {} daemon run", exe.display()))?;
    info!("[daemon] spawned pid {} for `mp daemon run`", child.id());
    Ok(child)
}

/// Whether a start may say on stderr that it is waiting past the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Notice {
    /// `mp daemon start` and `restart`: one line, once.
    Stderr,
    /// On-demand start inside another command: the log only.
    Quiet,
}

impl Notice {
    /// Where a supervised start's service-manager commands print: on the
    /// terminal for `mp daemon start` and `restart`, and nowhere for an
    /// on-demand start, whose failure note carries what the manager said.
    fn manager_output(self) -> super::service::ManagerOutput {
        match self {
            Self::Stderr => super::service::ManagerOutput::Terminal,
            Self::Quiet => super::service::ManagerOutput::Captured,
        }
    }
}

/// What one readiness probe found at a socket.
#[derive(Debug)]
enum Probe {
    /// A daemon answered `daemon.status`.
    Answered,
    /// A daemon answered `daemon.status` and said it is stopping: it refuses
    /// every handshake and is about to unbind, so it is not a running daemon
    /// (PERSO-176).
    Stopping,
    /// The connect succeeded and no answer came: a daemon is bound and alive,
    /// and not serving yet.
    Bound,
    /// The connect failed: nothing is there, or a file nobody listens on.
    Unbound,
}

/// How a readiness wait ended.
#[derive(Debug)]
enum Readiness {
    /// A daemon answered `daemon.status`.
    Answered,
    /// Nothing accepted the connect at the end of the answer window.
    Unbound,
    /// A daemon accepted the connect and did not answer within the ceiling.
    Silent,
    /// The child this start spawned exited, and the wait has said so.
    Exited,
}

/// One `daemon.status` round trip on `socket`, each half bounded by `budget`,
/// that tells a bound daemon that has not answered from no daemon.
///
/// The connect alone is the proof of life: a listener's backlog accepts it
/// before the daemon's accept loop runs, and a socket file whose daemon died
/// refuses it.
async fn probe(socket: &Path, budget: Duration) -> Probe {
    let Ok(Ok(mut connection)) = tokio::time::timeout(budget, Connection::connect(socket)).await
    else {
        return Probe::Unbound;
    };
    match tokio::time::timeout(budget, connection.call("daemon.status", json!({}))).await {
        Ok(Ok(status)) if is_stopping(&status) => Probe::Stopping,
        Ok(Ok(_)) => Probe::Answered,
        _ => Probe::Bound,
    }
}

/// Whether a `daemon.status` answer comes from a daemon that accepted a stop;
/// one that predates the key is taken at its word as running.
fn is_stopping(status: &Value) -> bool {
    status["stopping"].as_bool() == Some(true)
}

/// Wait for this data directory's daemon to answer, failing early if `child`
/// dies: up to `window` whatever the socket holds, and up to
/// [`STARTUP_CEILING`] while a daemon is bound to it.
async fn wait_ready(
    window: Duration,
    child: Option<&mut Child>,
    notice: Notice,
) -> Result<Readiness> {
    wait_ready_at(&socket_path(), window, STARTUP_CEILING, child, notice).await
}

/// [`wait_ready`] on `socket` with `ceiling` for the bound daemon's bound,
/// which a `window` longer than it replaces.
///
/// Each probe's call is bounded by what is left of the window, and past it of
/// the ceiling, so the notice comes when the window ends rather than when a
/// call that started inside it gives up.
async fn wait_ready_at(
    socket: &Path,
    window: Duration,
    ceiling: Duration,
    mut child: Option<&mut Child>,
    notice: Notice,
) -> Result<Readiness> {
    let began = Instant::now();
    let window_end = began + window;
    let ceiling_end = began + ceiling.max(window);
    let mut noted = false;
    loop {
        let now = Instant::now();
        let deadline = if now < window_end {
            window_end
        } else {
            ceiling_end
        };
        let budget = deadline
            .saturating_duration_since(now)
            .clamp(POLL, RPC_TIMEOUT);
        let bound = match probe(socket, budget).await {
            Probe::Answered => return Ok(Readiness::Answered),
            // Not the daemon being waited for, and bound until it leaves.
            Probe::Stopping | Probe::Bound => true,
            Probe::Unbound => false,
        };
        if let Some(child) = child.as_mut() {
            if let Some(exit) = child.try_wait().context("polling the daemon child")? {
                report_start_failure(&format!("`mp daemon run` exited with {exit}"));
                return Ok(Readiness::Exited);
            }
        }
        let now = Instant::now();
        if now >= window_end {
            if !bound {
                return Ok(Readiness::Unbound);
            }
            if now >= ceiling_end {
                return Ok(Readiness::Silent);
            }
            if !noted {
                noted = true;
                info!(
                    "[daemon] start: the daemon is bound and has not answered within {}s; \
                     waiting up to {}s",
                    window.as_secs(),
                    ceiling.max(window).as_secs()
                );
                if notice == Notice::Stderr {
                    eprintln!("{STILL_OPENING} up to {}s", ceiling.max(window).as_secs());
                }
            }
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The exit-4 diagnostic: what happened, where the log is, and how to see it
/// happen in the foreground.
fn report_start_failure(what: &str) {
    let log = daemon_log_path();
    error!("[daemon] start failed: {what} (log {})", log.display());
    eprintln!("{} the daemon failed to start: {what}", "\u{2717}".red());
    eprintln!("  daemon log: {}", log.display());
    if let Some(latest) = crate::config::latest_log_file() {
        eprintln!("  structured log: {}", latest.display());
    }
    eprintln!("  run it in the foreground to see why: mp daemon run");
}

// ---------------------------------------------------------------------------
// status
// ---------------------------------------------------------------------------

/// Report whether a daemon answers, as JSON or as one human-readable block.
async fn status(as_json: bool) -> Result<i32> {
    let running = query_status().await.ok();
    let object = status_object(running.as_ref());
    let code = if running.is_some() {
        EXIT_OK
    } else {
        EXIT_ERROR
    };

    if as_json {
        println!("{}", serde_json::to_string(&object)?);
        return Ok(code);
    }

    match &running {
        Some(_) => {
            println!("{} daemon running", "\u{2713}".green());
            println!("  instance:   {}", string_of(&object["instance_id"]));
            println!("  version:    {}", string_of(&object["app_version"]));
            println!(
                "  protocol:   {}..{}",
                object["protocol"]["min"], object["protocol"]["max"]
            );
            println!("  pid:        {}", object["pid"]);
            println!("  started at: {}", string_of(&object["started_at"]));
            println!("  data dir:   {}", string_of(&object["data_dir"]));
            println!("  config dir: {}", string_of(&object["config_dir"]));
            let accounts = object["accounts"].as_array().cloned().unwrap_or_default();
            if accounts.is_empty() {
                println!("  accounts:   none");
            } else {
                for account in accounts {
                    println!(
                        "  account:    {} ({}{})",
                        string_of(&account["name"]),
                        string_of(&account["state"]),
                        stuck_turn_suffix(&account)
                    );
                }
            }
            for line in backlog_lines(&object["connections"]) {
                println!("  backlog:    {line}");
            }
        }
        None => {
            println!("{} no daemon running", "\u{2717}".red());
            println!("  data dir:   {}", string_of(&object["data_dir"]));
            println!("  config dir: {}", string_of(&object["config_dir"]));
            println!("  start one:  mp daemon start");
        }
    }
    Ok(code)
}

/// The `status --json` object.
///
/// The keys never change with the answer: a client parsing this must not have
/// to branch on which fields exist, only on `running`.
fn status_object(running: Option<&Value>) -> Value {
    match running {
        Some(status) => json!({
            "running": true,
            "instance_id": status["instance_id"],
            "app_version": status["app_version"],
            "protocol": status["protocol"],
            "pid": status["pid"],
            "started_at": status["started_at"],
            "data_dir": status["data_dir"],
            "config_dir": status["config_dir"],
            "accounts": status.get("accounts").cloned().unwrap_or_else(|| json!([])),
            // An older daemon answers no `connections`, which reads as none.
            "connections": status.get("connections").cloned().unwrap_or_else(|| json!([])),
        }),
        None => json!({
            "running": false,
            "instance_id": Value::Null,
            "app_version": Value::Null,
            "protocol": Value::Null,
            "pid": Value::Null,
            "started_at": Value::Null,
            "data_dir": canonical(&crate::config::mailypoppins_data_dir()).display().to_string(),
            "config_dir": canonical(&crate::config::config_dir()).display().to_string(),
            "accounts": json!([]),
            "connections": json!([]),
        }),
    }
}

/// The `backlog:` lines of the human-readable block: one per connection whose
/// outbound queue holds events or has overflowed (PERSO-221).
///
/// A client that reads keeps its queue empty within a frame, so an empty one
/// is the healthy case and says nothing: a daemon with every client keeping up
/// prints the block it always printed, and a line appears only for the client
/// that is falling behind or has fallen behind. `--json` lists every
/// connection.
fn backlog_lines(connections: &Value) -> Vec<String> {
    let Ok(connections) =
        serde_json::from_value::<Vec<mp_protocol::daemon::ConnectionQueue>>(connections.clone())
    else {
        return Vec::new();
    };
    connections
        .iter()
        .filter(|queue| queue.events > 0 || queue.overflowed)
        .map(|queue| {
            let plural = if queue.events == 1 { "" } else { "s" };
            let mut line = format!(
                "connection {} ({}): {} event{plural} queued, {} bytes",
                queue.connection, queue.client, queue.events, queue.bytes
            );
            if queue.overflowed {
                line.push_str(", overflowed: waiting for the client to bootstrap again");
            }
            line
        })
        .collect()
}

/// A JSON string without its quotes, for the human-readable block.
fn string_of(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| value.to_string())
}

// ---------------------------------------------------------------------------
// stop and restart
// ---------------------------------------------------------------------------

/// Ask the daemon to stop, and wait until it is really gone: its socket
/// removed, nothing answering, and its process exited.
///
/// The process is the last of the three, because the daemon removes its
/// socket before it finishes exiting. A caller that went on as soon as the
/// socket was gone could still find the old process in the process table, and
/// a `mp daemon start` straight after would race its cleanup.
///
/// Exit 0 whatever the daemon reported: the daemon stopped, which is what was
/// asked. A nonzero code would make [`restart`] refuse to start the
/// replacement, and would turn "a sync was still running" into a failure of the
/// command that succeeded.
async fn stop(timeout: Duration, grace_secs: Option<u64>) -> Result<i32> {
    let socket = socket_path();
    if query_status().await.is_err() {
        // Nothing answers. A leftover socket from a crashed daemon is swept
        // here, because "stop" is exactly when a user expects that tidying.
        if matches!(probe_socket(&socket), SocketProbe::Stale) {
            let _ = remove_stale_socket(&socket);
        }
        eprintln!("no daemon running");
        return Ok(EXIT_OK);
    }

    let pid = read_instance_meta().map(|meta| meta.pid);
    let outcome = match stop_rpc(grace_secs).await {
        Ok(outcome) => {
            info!("[daemon] stop: the daemon acknowledged the shutdown");
            outcome
        }
        Err(e) => {
            // The socket answered `daemon.status` a moment ago, so an
            // unresponsive stop is a wedged daemon rather than an absent one:
            // fall back to the signal the runtime files point at.
            warn!("[daemon] stop over the socket failed ({e:#}), falling back to SIGTERM");
            match pid {
                Some(pid) => {
                    // SAFETY: `kill` with a pid this daemon published in its own
                    // runtime directory, under our uid.
                    unsafe { libc::kill(pid as i32, libc::SIGTERM) };
                }
                None => bail!(
                    "the daemon did not answer and {} names no pid",
                    instance_path().display()
                ),
            }
            // Nothing told us otherwise, so the clean line is what a fallback
            // prints: the daemon stopped and named nothing that prevented it.
            StopOutcome::default()
        }
    };

    // Counted from here rather than from the call, so a long grace cannot make
    // the command give up on a daemon that is doing what it was asked.
    let deadline = Instant::now() + timeout;
    loop {
        if !socket.exists() && query_status().await.is_err() && pid.is_none_or(process_exited) {
            print_stop_outcome(&outcome);
            return Ok(EXIT_OK);
        }
        if Instant::now() >= deadline {
            bail!(
                "the daemon did not shut down within {}s; its log is {}",
                timeout.as_secs(),
                daemon_log_path().display()
            );
        }
        tokio::time::sleep(POLL).await;
    }
}

/// What a stop has to say on stdout: the grace the daemon honoured and what it
/// could not settle inside it.
#[derive(Debug, Default)]
struct StopOutcome {
    /// The effective grace, as the daemon answered it.
    grace_secs: u64,
    /// The operations that prevented a clean stop, in the order the daemon
    /// reported them, as `(method, operation_id)`.
    unsettled: Vec<(String, String)>,
}

/// One line for a clean stop, and one line per casualty for an unclean one.
///
/// *"`mp daemon stop` names the operations that prevented a clean stop"*, and
/// nothing more: a user who has to read a paragraph to learn which sync was cut
/// short will not read it.
///
/// The unclean line carries a warning sign rather than a cross (PERSO-322):
/// the daemon did stop, and in a restart a cross above the start's tick read as
/// a restart that failed.
fn print_stop_outcome(outcome: &StopOutcome) {
    if outcome.unsettled.is_empty() {
        println!("{} daemon stopped", "\u{2713}".green());
        return;
    }
    let n = outcome.unsettled.len();
    let plural = if n == 1 { "operation" } else { "operations" };
    println!(
        "{} daemon stopped, {n} {plural} did not settle within {}s",
        "\u{26a0}".yellow(),
        outcome.grace_secs
    );
    for (method, id) in &outcome.unsettled {
        println!("  {method} ({id})");
    }
}

/// Stop whatever runs and start this executable's daemon.
///
/// Prints the stop's line and then the start's, so a restart that worked reads
/// as one.
///
/// The stop is always the socket's, which honours `--grace-secs` and names
/// what it cut short; a daemon a service manager runs exits 0 on it, so the
/// manager records the service as stopped rather than failed and does not
/// restart it behind our back. The start is [`start_via`]'s, decided before
/// anything is stopped, so a restart under systemd or launchd brings the
/// service back instead of leaving it dead beside a detached daemon
/// (PERSO-109).
///
/// Under a service that start is the manager's restart, not its start: the
/// stop returns once the old process has exited, a zombie included, which can
/// be before the manager has processed the exit, and a start sent while the
/// manager still counts the service running is a no-op that leaves it dead.
///
/// `timeout` is the start's answer window, as `mp daemon start` takes it.
async fn restart(grace_secs: Option<u64>, timeout: Duration) -> Result<i32> {
    let route = super::service::start_route(super::service::StartKind::Restart)?;
    replace(route, grace_secs, timeout).await
}

/// Stop the daemon over its socket, then start one the way `route` says.
async fn replace(
    route: super::service::StartRoute,
    grace_secs: Option<u64>,
    timeout: Duration,
) -> Result<i32> {
    // The stop returns once the old process has exited, so the new daemon
    // does not race the old one's cleanup for the socket it just created.
    let code = stop(Duration::from_secs(10), grace_secs).await?;
    if code != EXIT_OK {
        return Ok(code);
    }
    start_via(route, timeout, Notice::Stderr, Before::Unknown).await
}

/// The pid of the daemon answering on this data directory's socket, as
/// `daemon.status` reports it, or `None` when nothing answers.
pub(crate) async fn running_pid() -> Option<String> {
    query_status()
        .await
        .ok()
        .map(|status| status["pid"].to_string())
}

/// Hand the running daemon over to the service `install-service` just
/// enabled (PERSO-219): [`restart`]'s stop and start, with the default grace
/// and answer window, and `route` decided by the caller, which is the
/// manager's restart for the reason [`restart`] gives.
pub(crate) async fn hand_over(route: super::service::StartRoute) -> Result<i32> {
    replace(route, None, Duration::from_secs(ANSWER_WINDOW_SECS)).await
}

/// `mp daemon start`: [`start`], and one line saying what it found or did.
///
/// The line is this command's and not [`start`]'s, because on-demand start
/// runs the same routine inside every other command and may not print into
/// their output.
async fn start_command(timeout: Duration, before: Before) -> Result<i32> {
    if let Some(status) = query_status().await.ok().filter(|s| !is_stopping(s)) {
        println!(
            "{} daemon already running (pid {})",
            "\u{2713}".green(),
            status["pid"]
        );
        return Ok(EXIT_OK);
    }
    start_via(
        super::service::start_route(super::service::StartKind::Start)?,
        timeout,
        Notice::Stderr,
        before,
    )
    .await
}

/// Bring a daemon up the way `route` says, and print the start's line unless
/// `notice` is [`Notice::Quiet`], which an on-demand start inside another
/// command passes: its notes, the command it ran and what that command printed
/// then go to the log only, the last inside the note of a command that failed.
///
/// A supervised start runs the service manager's command, does not take the
/// start lock (the `mp daemon run` the manager spawns takes it itself), and
/// then waits for the socket exactly as a detached start does; the command it
/// ran follows the `✓` line, indented, as `install-service` prints its own.
///
/// A service command that fails is a `note:` and a detached start, never an
/// exit with nothing running: a restart has already stopped the daemon by
/// then. A service command that succeeded but whose daemon never answers is
/// still exit 4, since a second, detached daemon would race the service's.
///
/// A supervised start that met a daemon shutting down, at its own probe or
/// at the caller's handshake (`before`), waits for it to unbind and then asks
/// for the manager's restart instead of its start ([`after_stopping`]).
async fn start_via(
    route: super::service::StartRoute,
    timeout: Duration,
    notice: Notice,
    before: Before,
) -> Result<i32> {
    use super::service::StartRoute;
    match route {
        StartRoute::Detached { note } => start_detached(note, timeout, notice).await,
        StartRoute::Supervised(plan) => {
            let socket = socket_path();
            let stopping = before == Before::Stopping
                || matches!(probe(&socket, RPC_TIMEOUT).await, Probe::Stopping);
            // Held until the restart's daemon answers, so a second client
            // that met the same stopping daemon waits for it.
            let (plan, _restart_lock) = if stopping {
                match after_stopping(plan, &socket, timeout, notice).await? {
                    AfterStopping::Restart(plan, lock) => (plan, Some(lock)),
                    AfterStopping::Done(code) => {
                        if code == EXIT_OK && notice == Notice::Stderr {
                            print_started();
                        }
                        return Ok(code);
                    }
                }
            } else {
                (plan, None)
            };
            info!(
                "[daemon] start: through the service manager {:?}",
                plan.lines()
            );
            if let Err(e) = plan.run(notice.manager_output()) {
                return start_detached(
                    Some(format!("{e:#}, so this daemon starts outside the service")),
                    timeout,
                    notice,
                )
                .await;
            }
            let unanswered = match wait_ready(timeout, None, notice).await? {
                Readiness::Answered => None,
                Readiness::Silent => Some(format!(
                    "the service started and its daemon is listening, \
                     but it did not answer within {}s",
                    STARTUP_CEILING.max(timeout).as_secs()
                )),
                // `Exited` needs a child, and a supervised start has none.
                Readiness::Unbound | Readiness::Exited => Some(format!(
                    "the service started but its daemon did not answer within {}s",
                    timeout.as_secs()
                )),
            };
            if let Some(what) = unanswered {
                report_start_failure(&format!("{what}; see `{}`", plan.status_hint()));
                return Ok(EXIT_UNAVAILABLE);
            }
            if notice == Notice::Stderr {
                print_started();
                for line in plan.lines() {
                    println!("{line}");
                }
            }
            Ok(EXIT_OK)
        }
    }
}

/// How a supervised start that met a daemon shutting down goes on.
enum AfterStopping {
    /// Ask the manager for this restart, holding the restart lock until its
    /// daemon answers.
    Restart(super::service::SupervisedStart, StartLock),
    /// Another client's daemon settled it, with this exit code.
    Done(i32),
}

/// Wait for a daemon shutting down under a login service to unbind, and turn
/// `plan` into the manager's restart (PERSO-176).
///
/// The daemon unbinds before its process exits, and the manager may still
/// count the service running after that exit, so its start would be a no-op:
/// the old daemon exits 0, `Restart=on-failure` does not bring it back, and
/// the start ends with nothing answering. The manager's restart waits for that
/// exit, as `mp daemon restart`'s does ([`restart`]).
///
/// A restart stops what the manager runs, so two clients that met the same
/// stopping daemon must not both send one: the second would stop the daemon
/// the first brought up and may already be using. The restart lock serialises
/// them, and the probe under it settles the race: a daemon that answers is
/// another client's, and one that is bound and silent is still coming up.
async fn after_stopping(
    plan: super::service::SupervisedStart,
    socket: &Path,
    timeout: Duration,
    notice: Notice,
) -> Result<AfterStopping> {
    if !outlast_stopping(socket, timeout).await {
        return Ok(AfterStopping::Done(EXIT_UNAVAILABLE));
    }
    let Some(lock) = acquire_restart_lock()? else {
        info!("[daemon] start: another client is restarting the service; waiting for its daemon");
        return waited_for_another(timeout, notice)
            .await
            .map(AfterStopping::Done);
    };
    match probe(socket, RPC_TIMEOUT).await {
        Probe::Answered => {
            info!("[daemon] start: another client's daemon answers; nothing to restart");
            return Ok(AfterStopping::Done(EXIT_OK));
        }
        Probe::Bound => {
            info!("[daemon] start: a daemon is bound and not answering yet; waiting for it");
            return waited_for_another(timeout, notice)
                .await
                .map(AfterStopping::Done);
        }
        Probe::Stopping => {
            if !outlast_stopping(socket, timeout).await {
                return Ok(AfterStopping::Done(EXIT_UNAVAILABLE));
            }
        }
        Probe::Unbound => {}
    }
    Ok(AfterStopping::Restart(plan.restarting(), lock))
}

/// A detached start, after the `note:` saying why the service was passed
/// over, and the start's line; both only on [`Notice::Stderr`].
async fn start_detached(note: Option<String>, timeout: Duration, notice: Notice) -> Result<i32> {
    if let Some(note) = note {
        info!("[daemon] start: {note}");
        if notice == Notice::Stderr {
            eprintln!("note: {note}");
        }
    }
    let code = start_noting(timeout, notice).await?;
    if code == EXIT_OK && notice == Notice::Stderr {
        print_started();
    }
    Ok(code)
}

/// The start's line, in the voice of the stop's.
fn print_started() {
    match read_instance_meta() {
        Some(meta) => println!("{} daemon started (pid {})", "\u{2713}".green(), meta.pid),
        None => println!("{} daemon started", "\u{2713}".green()),
    }
}

/// Whether `pid` still exists (signal 0 probes without delivering).
fn process_alive(pid: u32) -> bool {
    // SAFETY: signal 0 delivers nothing and only reports whether the pid exists
    // and is signalable by this uid.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// Whether `pid` has exited: nothing answers to it, or what answers is a
/// zombie waiting for its parent.
///
/// A zombie counts as exited because it holds nothing any more: its socket,
/// its engine locks and its files went when it exited. A daemon whose parent
/// started it in the foreground (a test fixture, the desktop app) stays one
/// until that parent waits for it, so a stop that waited for the pid to vanish
/// would wait out its whole timeout.
fn process_exited(pid: u32) -> bool {
    !process_alive(pid) || is_zombie(pid)
}

/// Whether the process `pid` names is a zombie, from its BSD info.
///
/// A process the kernel no longer describes counts as one: `kill` found the
/// pid a moment earlier, so it is on its way out.
#[cfg(target_os = "macos")]
fn is_zombie(pid: u32) -> bool {
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: an all-zero `proc_bsdinfo` is a valid value of a plain C struct.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    // SAFETY: the buffer is a `proc_bsdinfo` of exactly `size` bytes, which is
    // what `PROC_PIDTBSDINFO` writes, and it outlives the call.
    let filled = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::addr_of_mut!(info).cast(),
            size,
        )
    };
    filled < size || info.pbi_status == libc::SZOMB
}

/// Whether the process `pid` names is a zombie, from the state field of
/// `/proc/<pid>/stat`, which follows the last `)` because the command name
/// before it may hold spaces and parentheses. A process with no `stat` any
/// more counts as one, for the reason the macOS probe gives.
#[cfg(target_os = "linux")]
fn is_zombie(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
        stat.rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            == Some("Z")
    })
}

/// No zombie probe on other systems: the pid has to vanish.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn is_zombie(_pid: u32) -> bool {
    false
}

// ---------------------------------------------------------------------------
// health, logs and the support bundle (P6-U8)
// ---------------------------------------------------------------------------

/// The width every label in this file's blocks is padded to, which is what
/// makes `mp daemon status`, `mp daemon health` and `mp daemon support-bundle`
/// read as one command's output.
const LABEL: usize = 12;

/// The two lines all three diagnostic commands print when nothing answers, and
/// the exit code that goes with them.
fn no_daemon() -> i32 {
    println!("{} no daemon running", "\u{2717}".red());
    println!("  {:<LABEL$}mp daemon start", "start one:");
    EXIT_ERROR
}

/// A handshaken connection to the running daemon, or `None` when none answers.
///
/// Unlike [`rpc`] this one *does* `initialize`: the `diagnostic.*` family is
/// domain surface and the gate refuses it otherwise. It never starts a daemon,
/// which is the whole point of these three commands.
async fn attach() -> Option<Connection> {
    let socket = socket_path();
    let handshake = async {
        let mut connection = Connection::connect(&socket).await.ok()?;
        connection
            .initialize(
                ClientInfo {
                    kind: ClientKind::Cli,
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                },
                Identity {
                    data_dir: crate::config::mailypoppins_data_dir(),
                    config_dir: crate::config::config_dir(),
                },
                &[],
                &[],
            )
            .await
            .ok()?;
        Some(connection)
    };
    tokio::time::timeout(RPC_TIMEOUT, handshake).await.ok()?
}

/// One call on an attached connection, as an `anyhow` failure.
async fn ask(connection: &mut Connection, method: &str, params: Value) -> Result<Value> {
    match tokio::time::timeout(RPC_TIMEOUT, connection.call(method, params)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => bail!("{method}: {e}"),
        Err(_) => bail!(
            "the daemon did not answer {method} within {}s",
            RPC_TIMEOUT.as_secs()
        ),
    }
}

/// `mp daemon health`: the verdict, the block, the accounts, the checks.
///
/// A warning is not a failure and does not cost an exit code: a lock held
/// elsewhere is a normal state of this machine. A failing check is exit 1, so a
/// script running this as a probe learns something.
async fn health(as_json: bool) -> Result<i32> {
    let Some(mut connection) = attach().await else {
        return Ok(no_daemon());
    };
    let report = ask(&mut connection, "diagnostic.health", json!({})).await?;
    if as_json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        print_health(&report);
    }
    let failing = counted(&report, "fail");
    Ok(if failing > 0 { EXIT_ERROR } else { EXIT_OK })
}

/// How many checks carry `status`.
fn counted(report: &Value, status: &str) -> usize {
    report["checks"]
        .as_array()
        .map(|checks| {
            checks
                .iter()
                .filter(|check| check["status"] == json!(status))
                .count()
        })
        .unwrap_or(0)
}

/// The human-readable block, in the style `mp daemon status` prints its own.
fn print_health(report: &Value) {
    let failing = counted(report, "fail");
    let warning = counted(report, "warn");
    if failing > 0 {
        println!(
            "{} daemon unhealthy, {failing} {} failing",
            "\u{2717}".red(),
            if failing == 1 { "check" } else { "checks" }
        );
    } else if warning > 0 {
        println!(
            "{} daemon healthy, {warning} {} attention",
            "\u{2713}".green(),
            if warning == 1 {
                "check needs"
            } else {
                "checks need"
            }
        );
    } else {
        println!("{} daemon healthy", "\u{2713}".green());
    }

    label("instance:", string_of(&report["instance_id"]));
    label("version:", string_of(&report["version"]));
    label("protocol:", string_of(&report["protocol_version"]));
    label("pid:", string_of(&report["pid"]));
    label(
        "uptime:",
        human_uptime(report["uptime_secs"].as_u64().unwrap_or(0)),
    );
    label("socket:", string_of(&report["socket"]));
    label("log:", string_of(&report["log_path"]));
    label("clients:", string_of(&report["clients"]));
    label("holds:", string_of(&report["holds"]));
    label("operations:", string_of(&report["operations"]["active"]));
    label(
        "store:",
        format!(
            "{} ({})",
            string_of(&report["store"]["path"]),
            crate::store::sweep::human_bytes(report["store"]["size_bytes"].as_u64().unwrap_or(0))
        ),
    );
    for account in report["accounts"].as_array().cloned().unwrap_or_default() {
        label(
            "account:",
            format!(
                "{} ({}, watcher {}, last sync {}{})",
                string_of(&account["name"]),
                string_of(&account["runtime"]),
                string_of(&account["watcher"]),
                match account["last_sync"]["finished_at"].as_str() {
                    Some(at) => format!("{at} {}", string_of(&account["last_sync"]["outcome"])),
                    None => "never".to_string(),
                },
                stuck_turn_suffix(&account)
            ),
        );
    }
    for check in report["checks"].as_array().cloned().unwrap_or_default() {
        let mark = match check["status"].as_str() {
            Some("ok") => "\u{2713}".green(),
            Some("warn") => "\u{26a0}".yellow(),
            _ => "\u{2717}".red(),
        };
        println!(
            "  {mark} {}: {}",
            string_of(&check["name"]),
            string_of(&check["detail"])
        );
    }
}

/// What holds an account's turn past the daemon's watchdog threshold and for
/// how long, from the account's `stuck_turn` in `daemon.status` or
/// `diagnostic.health` (PERSO-394): `turn held by the drafts reconcile for
/// 3h12m`. `None` on a free turn and on an older daemon's answer.
fn stuck_turn_note(account: &Value) -> Option<String> {
    let turn: mp_protocol::daemon::StuckTurn =
        serde_json::from_value(account.get("stuck_turn")?.clone()).ok()?;
    Some(format!(
        "turn held by {} for {}",
        turn.operation,
        super::runtime::turn::hours_minutes(turn.held_secs)
    ))
}

/// [`stuck_turn_note`] as the tail of an account line, coloured, or nothing.
fn stuck_turn_suffix(account: &Value) -> String {
    stuck_turn_note(account)
        .map(|note| format!(", {}", note.yellow()))
        .unwrap_or_default()
}

/// One padded label line of a block.
fn label(name: &str, value: impl std::fmt::Display) {
    println!("  {name:<LABEL$}{value}");
}

/// An uptime a person reads, rather than a number of seconds they divide.
fn human_uptime(secs: u64) -> String {
    let (days, hours, minutes, seconds) = (
        secs / 86_400,
        (secs / 3_600) % 24,
        (secs / 60) % 60,
        secs % 60,
    );
    if days > 0 {
        format!("{days}d {hours:02}h {minutes:02}m")
    } else if hours > 0 {
        format!("{hours}h {minutes:02}m {seconds:02}s")
    } else if minutes > 0 {
        format!("{minutes}m {seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

/// `mp daemon logs`: the lines and **nothing** around them.
///
/// No banner, because a header would end up in every `mp daemon logs | grep`.
async fn logs(lines: u64, level: Option<String>, as_json: bool) -> Result<i32> {
    let Some(mut connection) = attach().await else {
        return Ok(no_daemon());
    };
    let mut params = json!({"lines": lines});
    if let Some(level) = level {
        params["level"] = json!(level);
    }
    let answer = ask(&mut connection, "diagnostic.logs", params).await?;
    if as_json {
        println!("{}", serde_json::to_string(&answer)?);
        return Ok(EXIT_OK);
    }
    for line in answer["lines"].as_array().cloned().unwrap_or_default() {
        println!(
            "{}",
            super::diagnostics::render_log_line(
                line["ts"].as_str().unwrap_or(""),
                &line["level"]
                    .as_str()
                    .map(str::to_uppercase)
                    .unwrap_or_default(),
                line["target"].as_str().unwrap_or(""),
                line["message"].as_str().unwrap_or(""),
            )
        );
    }
    Ok(EXIT_OK)
}

/// `mp daemon support-bundle`: what was written, how many files, how many
/// values were struck.
///
/// `--no-redact` says so on the line where the count would have been, never a
/// `0`: a bundle full of credentials must not look like any other bundle.
async fn support_bundle(out: Option<PathBuf>, no_redact: bool) -> Result<i32> {
    let Some(mut connection) = attach().await else {
        return Ok(no_daemon());
    };
    let mut params = json!({"redact": !no_redact});
    if let Some(out) = out {
        // Absolutised here, because the daemon's working directory is not the
        // caller's and a relative path would resolve somewhere nobody chose.
        params["out"] = json!(super::client::absolutise(&out).display().to_string());
    }
    let started = ask(&mut connection, "diagnostic.support_bundle", params).await?;
    let Some(id) = started["operation_id"].as_str().map(str::to_string) else {
        bail!("the daemon answered no operation id: {started}");
    };
    let result = settle(&mut connection, &id).await?;

    println!(
        "{} wrote {}",
        "\u{2713}".green(),
        string_of(&result["path"])
    );
    label(
        "files:",
        result["files"].as_array().map(Vec::len).unwrap_or(0),
    );
    label(
        "redactions:",
        if no_redact {
            "none, --no-redact was given".to_string()
        } else {
            string_of(&result["redactions"])
        },
    );
    Ok(EXIT_OK)
}

/// Poll one operation until it settles, and answer its result.
async fn settle(connection: &mut Connection, id: &str) -> Result<Value> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let status = ask(connection, "operation.status", json!({"operation_id": id})).await?;
        match status["state"].as_str() {
            Some("succeeded") => return Ok(status["result"].clone()),
            Some("failed" | "cancelled") => {
                bail!("{}", string_of(&status["error"]["message"]))
            }
            _ => {}
        }
        if Instant::now() >= deadline {
            bail!("the daemon did not finish the support bundle within 60s");
        }
        tokio::time::sleep(POLL).await;
    }
}

// ---------------------------------------------------------------------------
// The admin client
// ---------------------------------------------------------------------------

/// `daemon.status` against the socket, or an error if nothing usable answers.
async fn query_status() -> Result<Value> {
    rpc("daemon.status").await
}

/// One request/response round trip on the admin socket, through `mp-client`.
///
/// Deliberately **without** an `initialize`: `daemon.status` and `daemon.stop`
/// are lifecycle surface and answer before the handshake, so these commands
/// keep working against a daemon whose protocol range this build cannot
/// negotiate. That is the case `mp daemon restart` exists for.
async fn rpc(method: &str) -> Result<Value> {
    let socket = socket_path();
    let call = async {
        let mut connection = Connection::connect(&socket)
            .await
            .with_context(|| format!("connecting to {}", socket.display()))?;
        connection
            .call(method, json!({}))
            .await
            .with_context(|| format!("{method} failed"))
    };
    match tokio::time::timeout(RPC_TIMEOUT, call).await {
        Ok(result) => result,
        Err(_) => bail!(
            "the daemon did not answer {method} within {}s",
            RPC_TIMEOUT.as_secs()
        ),
    }
}

/// `daemon.stop`, and then the report the daemon sends before it closes.
///
/// The one call in this file that outlives its answer. `daemon.stop` is
/// answered at step 4, long before the daemon knows how the shutdown went, and
/// the `daemon.stopped` notification is the last frame on this connection: a
/// client that hung up on the answer would never learn what was cut short.
///
/// A connection that ends without a report is a clean stop as far as this
/// command is concerned, because nothing told it otherwise.
async fn stop_rpc(grace_secs: Option<u64>) -> Result<StopOutcome> {
    let socket = socket_path();
    let params = match grace_secs {
        Some(secs) => json!({"grace_secs": secs}),
        None => json!({}),
    };
    let call = async {
        let mut connection = Connection::connect(&socket)
            .await
            .with_context(|| format!("connecting to {}", socket.display()))?;
        let answer = connection
            .call("daemon.stop", params)
            .await
            .context("daemon.stop failed")?;
        let mut outcome = StopOutcome {
            grace_secs: answer["grace_secs"].as_u64().unwrap_or_default(),
            unsettled: Vec::new(),
        };
        while let Some(notification) = connection.next_notification().await {
            if notification.method != mp_protocol::METHOD_DAEMON_STOPPED {
                continue;
            }
            outcome.unsettled = unsettled_operations(&notification.params);
            break;
        }
        Ok::<StopOutcome, anyhow::Error>(outcome)
    };
    // The grace is the daemon's to spend and this command asked for it, so the
    // ceiling is the round trip's on top of it rather than instead of it.
    let ceiling = RPC_TIMEOUT + Duration::from_secs(grace_secs.unwrap_or(DEFAULT_GRACE_SECS));
    match tokio::time::timeout(ceiling, call).await {
        Ok(result) => result,
        Err(_) => bail!(
            "the daemon did not finish stopping within {}s",
            ceiling.as_secs()
        ),
    }
}

/// The `(method, operation_id)` pairs a `daemon.stopped` report named, in the
/// order it named them.
fn unsettled_operations(params: &Value) -> Vec<(String, String)> {
    params["unsettled"]
        .as_array()
        .map(|operations| {
            operations
                .iter()
                .map(|operation| {
                    (
                        string_of(&operation["method"]),
                        string_of(&operation["operation_id"]),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `daemon.json`, when it is there and parses.
fn read_instance_meta() -> Option<InstanceMeta> {
    let raw = fs::read_to_string(runtime::instance_path()).ok()?;
    serde_json::from_str(&raw).ok()
}

/// An absolute, symlink-resolved path, falling back to the path itself when it
/// does not exist yet (`status` runs against directories nobody created).
fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// A `1`/`true`-style environment opt-in.
///
/// `pub(crate)` so [`super::operations::fake_operations`] reads its own hook by
/// the same rule rather than by a second copy of it.
pub(crate) fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| flag_value(&value))
}

/// Whether one variable's value means "on".
///
/// Split out of [`env_flag`] so the rule is testable without setting a process
/// environment, which no test may do while the others run beside it. Empty,
/// blank, `0` and `false` in any case are off; anything else is on.
fn flag_value(value: &str) -> bool {
    let value = value.trim();
    !value.is_empty() && value != "0" && !value.eq_ignore_ascii_case("false")
}

/// A fresh instance id: 128 random bits as hex, which is enough for a client to
/// tell a restart from a reconnect and carries nothing about the host.
fn new_instance_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The not-running object has every key the contract lists, all five
    /// nullable ones null, and an empty account array.
    #[test]
    fn the_not_running_status_object_is_complete() {
        let object = status_object(None);
        for key in [
            "running",
            "instance_id",
            "app_version",
            "protocol",
            "pid",
            "started_at",
            "data_dir",
            "config_dir",
            "accounts",
            "connections",
        ] {
            assert!(object.get(key).is_some(), "{key} is present");
        }
        assert_eq!(object["running"], json!(false));
        assert!(object["instance_id"].is_null());
        assert!(object["protocol"].is_null());
        assert_eq!(object["accounts"], json!([]));
    }

    /// The running object copies the daemon's own answer rather than
    /// re-deriving the paths locally, so a daemon started against a different
    /// data directory cannot be reported as if it were ours.
    #[test]
    fn the_running_status_object_mirrors_the_daemon() {
        let answer = json!({
            "instance_id": "id",
            "app_version": "9.9.9",
            "protocol": {"min": 1, "max": 1},
            "pid": 4242,
            "started_at": "2026-01-01T00:00:00Z",
            "data_dir": "/elsewhere/data",
            "config_dir": "/elsewhere/config",
            "accounts": [{"name": "work", "state": "opening"}],
        });
        let object = status_object(Some(&answer));
        assert_eq!(object["running"], json!(true));
        assert_eq!(object["data_dir"], json!("/elsewhere/data"));
        assert_eq!(object["accounts"][0]["state"], json!("opening"));
        assert_eq!(
            object["connections"],
            json!([]),
            "a daemon that predates `connections` reads as having none"
        );
    }

    /// The human-readable block names only the connections that are behind:
    /// an empty queue is a client keeping up and prints nothing.
    #[test]
    fn the_backlog_lines_name_only_a_connection_that_is_behind() {
        let connections = json!([
            {"connection": 3, "client": "tui", "events": 0, "bytes": 0, "overflowed": false},
            {"connection": 5, "client": "cli", "events": 1, "bytes": 90, "overflowed": false},
            {"connection": 7, "client": "gui", "events": 0, "bytes": 0, "overflowed": true},
        ]);
        assert_eq!(
            backlog_lines(&connections),
            [
                "connection 5 (cli): 1 event queued, 90 bytes",
                "connection 7 (gui): 0 events queued, 0 bytes, overflowed: waiting for the client \
                 to bootstrap again",
            ]
        );
        assert!(backlog_lines(&json!([])).is_empty());
        assert!(
            backlog_lines(&Value::Null).is_empty(),
            "an older daemon's answer has no connections"
        );
    }

    /// PERSO-394: an account whose turn is stuck says by what and for how
    /// long, in hours and minutes; a free turn, a `null` and an older
    /// daemon's answer with no `stuck_turn` say nothing.
    #[test]
    fn a_stuck_turn_is_named_with_its_operation_and_how_long() {
        let account = json!({
            "name": "tum",
            "state": "ready",
            "stuck_turn": {
                "operation": "the drafts reconcile",
                "since": "2026-12-07T17:34:06+01:00",
                "held_secs": 3 * 3600 + 12 * 60 + 41,
            },
        });
        assert_eq!(
            stuck_turn_note(&account).as_deref(),
            Some("turn held by the drafts reconcile for 3h12m")
        );
        let short = json!({"stuck_turn": {"operation": "a send", "since": "x", "held_secs": 905}});
        assert_eq!(
            stuck_turn_note(&short).as_deref(),
            Some("turn held by a send for 15m")
        );
        assert_eq!(stuck_turn_note(&json!({"stuck_turn": null})), None);
        assert_eq!(stuck_turn_note(&json!({"name": "tum"})), None);
    }

    /// The opt-in variables are read the same way everywhere: unset, empty,
    /// blank, `0` and `false` are all off, so a shell that exports `FOO=0` does
    /// not turn a hook on.
    #[test]
    fn env_flag_is_off_for_unset_empty_and_zero() {
        assert!(!env_flag("MAILYPOPPINS_A_VARIABLE_NOBODY_SETS"));
        for off in ["", " ", "0", " 0 ", "false", "FALSE", "False"] {
            assert!(!flag_value(off), "{off:?} is off");
        }
        for on in ["1", "true", "TRUE", "yes", " 1 "] {
            assert!(flag_value(on), "{on:?} is on");
        }
    }

    /// Instance ids are unique per call and shaped like the fixture.
    #[test]
    fn instance_ids_are_unique_hex() {
        let a = new_instance_id();
        let b = new_instance_id();
        assert_ne!(a, b);
        assert_eq!(a.len(), 32);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }

    /// A running child has not exited; once it exits it has, while it is still
    /// an unreaped zombie and after it was reaped. The zombie is the case a
    /// stop of a daemon started in the foreground meets.
    #[test]
    fn a_zombie_has_exited_and_a_running_process_has_not() {
        let mut running = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        assert!(!process_exited(running.id()), "a sleeping child is alive");
        running.kill().expect("kill sleep");
        running.wait().expect("reap sleep");

        let mut done = std::process::Command::new("true")
            .spawn()
            .expect("spawn true");
        let pid = done.id();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !process_exited(pid) {
            assert!(Instant::now() < deadline, "`true` never exited");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            process_alive(pid),
            "unreaped, the child is a zombie that still answers signal 0"
        );
        done.wait().expect("reap true");
        assert!(process_exited(pid), "and reaped it is gone");
    }

    /// A socket path in a fresh directory, and the directory that holds it.
    fn scratch_socket() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("daemon.sock");
        (dir, socket)
    }

    /// A socket file whose listener is gone refuses the connect, so the probe
    /// reads it as no daemon, and a listener that has not accepted yet takes
    /// the connect, so the probe reads it as a bound daemon (PERSO-109).
    #[tokio::test]
    async fn the_probe_tells_a_bound_daemon_from_a_stale_socket_file() {
        let (_dir, socket) = scratch_socket();
        assert!(matches!(
            probe(&socket, Duration::from_millis(100)).await,
            Probe::Unbound
        ));

        drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind"));
        assert!(socket.exists(), "the stale file stays behind");
        assert!(matches!(
            probe(&socket, Duration::from_millis(100)).await,
            Probe::Unbound
        ));

        fs::remove_file(&socket).expect("remove the stale file");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
        assert!(matches!(
            probe(&socket, Duration::from_millis(100)).await,
            Probe::Bound
        ));
    }

    /// A stale socket file ends the wait at the window, not at the ceiling.
    #[tokio::test]
    async fn a_stale_socket_ends_the_wait_at_the_window() {
        let (_dir, socket) = scratch_socket();
        drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind"));

        let began = Instant::now();
        let readiness = wait_ready_at(
            &socket,
            Duration::from_millis(200),
            Duration::from_secs(30),
            None,
            Notice::Quiet,
        )
        .await
        .expect("wait");
        assert!(matches!(readiness, Readiness::Unbound), "{readiness:?}");
        assert!(
            began.elapsed() < Duration::from_secs(5),
            "{:?}",
            began.elapsed()
        );
    }

    /// A daemon that binds and never answers is waited for until the ceiling,
    /// and then it is the silent daemon the exit-4 message names.
    #[tokio::test]
    async fn a_bound_daemon_that_never_answers_is_waited_for_until_the_ceiling() {
        let (_dir, socket) = scratch_socket();
        let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");

        let began = Instant::now();
        let readiness = wait_ready_at(
            &socket,
            Duration::from_millis(100),
            Duration::from_millis(600),
            None,
            Notice::Quiet,
        )
        .await
        .expect("wait");
        assert!(matches!(readiness, Readiness::Silent), "{readiness:?}");
        let waited = began.elapsed();
        assert!(
            waited >= Duration::from_millis(600) && waited < Duration::from_secs(5),
            "{waited:?}"
        );
        assert!(
            silent_daemon(Duration::from_secs(10)).ends_with("within 120s"),
            "{}",
            silent_daemon(Duration::from_secs(10))
        );
    }

    /// A daemon that binds at once and answers after the window, as one
    /// opening a large store does, is ready rather than failed.
    #[tokio::test]
    async fn a_bound_daemon_that_answers_after_the_window_is_ready() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (_dir, socket) = scratch_socket();
        let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            loop {
                let (stream, _) = listener.accept().await.expect("accept");
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                if BufReader::new(read).read_line(&mut line).await.unwrap_or(0) == 0 {
                    continue;
                }
                let request: Value = serde_json::from_str(&line).expect("a request");
                let answer = json!({"jsonrpc": "2.0", "id": request["id"], "result": {"pid": 7}});
                let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
            }
        });

        let readiness = wait_ready_at(
            &socket,
            Duration::from_millis(100),
            Duration::from_secs(10),
            None,
            Notice::Quiet,
        )
        .await
        .expect("wait");
        assert!(matches!(readiness, Readiness::Answered), "{readiness:?}");
    }

    /// `start` and `restart` name the ceiling in their `--help`, which has to
    /// be the constant the wait uses.
    #[test]
    fn the_timeout_help_names_the_ceiling() {
        use clap::Subcommand;

        let command = DaemonAction::augment_subcommands(clap::Command::new("daemon"));
        let ceiling = format!("up to {}", STARTUP_CEILING.as_secs());
        for name in ["start", "restart"] {
            let sub = command.find_subcommand(name).expect("subcommand");
            let timeout = sub
                .get_arguments()
                .find(|arg| arg.get_id() == "timeout_secs")
                .expect("--timeout-secs");
            let help = timeout.get_help().expect("help").to_string();
            assert!(help.contains(&ceiling), "{name}: {help}");
            assert_eq!(
                timeout.get_default_values(),
                [ANSWER_WINDOW_SECS.to_string()],
                "{name}"
            );
        }
    }
}
