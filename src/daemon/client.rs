//! The client half of the daemon (P4-U2): who needs one, how one is started on
//! demand, and the single door every migrated command goes through.
//!
//! Phase 4 turns `mp` from a program that opens the store into a program that
//! asks the daemon. Three decisions have to be made once, in one place, or
//! every slice makes them again and they drift:
//!
//! 1. **Does this command need a daemon at all?** [`needs_daemon`] answers it
//!    from the command's name alone, and the answer is the no-daemon list the
//!    plan fixes: `mp daemon *`, `mp util dump-keys`, `mp --help`, `mp --version`,
//!    `mp config path`, plus `mp completions`. Everything else needs one,
//!    `mp config init` included: the daemon owns configuration and secrets,
//!    so an init that wrote `config.toml` behind the daemon's back would
//!    leave the running instance describing a file that no longer exists.
//! 2. **What happens when none is listening?** [`client_session`] starts one,
//!    through the same routine `mp daemon start` uses, and waits a bounded
//!    time for it. There is no fallback: a command that quietly answered from
//!    this process would let the user believe the daemon did the work.
//! 3. **Whose working directory resolves a relative path?** The client's.
//!    [`absolutise`] is applied to every user-supplied path before it crosses
//!    the socket, because the daemon is a long-lived process started from
//!    somewhere else and its own cwd carries no meaning.
//!
//! From P4-U4 on, a migrated command calls [`client_session`] and nothing else:
//! it is the seam the `MAILYPOPPINS_DAEMON_REQUIRE` hook watches, and the seam
//! P4-U15 asserts every CLI handler goes through.
//!
//! # The auto-start bound
//!
//! `client_session` tries once, and on failure spends at most
//! [`AUTOSTART_TIMEOUT`] (5 s, overridable with
//! `MAILYPOPPINS_DAEMON_AUTOSTART_TIMEOUT_MS`) on the whole start-and-connect
//! sequence: the readiness wait inside [`lifecycle::start`] first, then a
//! connect retry that backs off from 25 ms to 400 ms until the same deadline.
//! One budget rather than two, so the worst case a user waits for a daemon that
//! never binds is the number in the variable and not some multiple of it. The
//! budget is the readiness wait's answer window: a daemon that has bound its
//! socket and is not answering yet is waited for up to
//! [`lifecycle::STARTUP_CEILING`] rather than killed at the budget
//! (PERSO-109).
//!
//! `MAILYPOPPINS_DAEMON_AUTOSTART=0` turns the start off and leaves the exit-4
//! diagnostic, which is what a test that wants "no daemon, and none appearing"
//! needs, and what an operator debugging a start loop wants too.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use colored::Colorize;
use log::{info, warn};

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity, VersionRefusal};
use mp_protocol::ErrorCode;

use super::lifecycle::{self, EXIT_UNAVAILABLE};
use super::runtime::socket_path;

/// Opt out of on-demand starting: `0`, `false`, `no` or empty disables it,
/// anything else (and being unset) leaves it on.
///
/// A test that wants to observe "no daemon, and none appeared" sets it, and so
/// does anyone debugging a daemon that dies as fast as it is started.
pub const AUTOSTART_ENV: &str = "MAILYPOPPINS_DAEMON_AUTOSTART";

/// The whole auto-start budget in milliseconds, readiness wait and connect
/// retry together. Unset, unparseable or zero means [`AUTOSTART_TIMEOUT`].
pub const AUTOSTART_TIMEOUT_ENV: &str = "MAILYPOPPINS_DAEMON_AUTOSTART_TIMEOUT_MS";

/// Assert that this run really went through [`client_session`]: set it and a
/// command that answered from this process fails loudly instead of passing a
/// parity test it never earned.
pub const REQUIRE_ENV: &str = "MAILYPOPPINS_DAEMON_REQUIRE";

/// How long the whole start-and-connect sequence may take, absent
/// [`AUTOSTART_TIMEOUT_ENV`].
pub const AUTOSTART_TIMEOUT: Duration = Duration::from_millis(5_000);

/// How long one connect-and-handshake attempt may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// First and last gap between connect attempts after a start.
const RETRY_MIN: Duration = Duration::from_millis(25);
const RETRY_MAX: Duration = Duration::from_millis(400);

/// Set by [`client_session`] the moment a connection is handed out, read by
/// [`enforce_routing`]. Process-global because "this run talked to the daemon"
/// is a property of the run, not of any one call.
static ROUTED: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// The policy
// ---------------------------------------------------------------------------

/// Whether the command named by `command` (and `subcommand`, where the list
/// distinguishes one) has to reach the daemon.
///
/// Pure, so the no-daemon list can be asserted without running anything. The
/// names are the ones typed on the command line, kebab-case included, and
/// `mp --help` / `mp --version` are on the list under their own spellings even
/// though clap answers them before dispatch ever sees them: the list is a
/// statement about the surface, not about clap's internals, and a reader
/// checking whether `mp --version` needs a daemon must find the answer here.
///
/// `mp config init` and `mp config add-account` are deliberately **not** on the
/// list. They run as ordinary daemon clients, because the daemon owns
/// configuration and has to see the file change.
pub fn needs_daemon(command: Option<&str>, subcommand: Option<&str>) -> bool {
    match (command, subcommand) {
        // Lifecycle administration is the one family that must work when no
        // daemon exists; `mp daemon run` *is* the daemon.
        (Some("daemon"), _) => false,
        // A dump of the TUI key table, built from a compiled-in structure.
        (Some("util"), Some("dump-keys")) => false,
        // A completion script, generated from the clap definition alone.
        (Some("completions"), _) => false,
        // clap answers both of these and exits before dispatch.
        (Some("--help" | "-h" | "help" | "--version" | "-V"), _) => false,
        // Printing where the config file would live reads no config.
        (Some("config"), Some("path")) => false,
        _ => true,
    }
}

/// Whether on-demand starting is enabled, i.e. [`AUTOSTART_ENV`] is not an
/// explicit off.
pub fn autostart_enabled() -> bool {
    match std::env::var(AUTOSTART_ENV) {
        Ok(value) => !matches!(value.trim(), "" | "0" | "false" | "no"),
        Err(_) => true,
    }
}

/// The whole auto-start budget: [`AUTOSTART_TIMEOUT_ENV`] when it parses as a
/// nonzero number of milliseconds, [`AUTOSTART_TIMEOUT`] otherwise.
///
/// A stray or unparseable value means the default rather than a failure, the
/// same rule the daemon's other numeric hooks follow: a client may not refuse
/// to run over an environment variable it did not understand.
pub fn autostart_budget() -> Duration {
    match std::env::var(AUTOSTART_TIMEOUT_ENV) {
        Ok(value) => match value.trim().parse::<u64>() {
            Ok(ms) if ms > 0 => Duration::from_millis(ms),
            _ => AUTOSTART_TIMEOUT,
        },
        Err(_) => AUTOSTART_TIMEOUT,
    }
}

/// Whether this run was told to prove it routed through the daemon.
pub fn routing_required() -> bool {
    match std::env::var(REQUIRE_ENV) {
        Ok(value) => !matches!(value.trim(), "" | "0" | "false" | "no"),
        Err(_) => false,
    }
}

/// Whether [`client_session`] has handed out a connection in this process.
pub fn routed() -> bool {
    ROUTED.load(Ordering::SeqCst)
}

/// End the run when [`REQUIRE_ENV`] was set and nothing routed.
///
/// Called on the way out of a successful command, which is where a parity test
/// makes its assertion: a migrated command that answered from this process
/// exits nonzero saying so, instead of producing output that looks like the
/// daemon's. `what` names the command, so the failure is actionable without a
/// rerun.
///
/// It cannot catch a command that leaves through `std::process::exit` or
/// through an error, because neither returns here, and a command that failed
/// proves nothing about routing anyway. A command that returns early from the
/// dispatch owes this call on its own way out; `mp mail list` is the one
/// that does today.
pub fn enforce_routing(what: &str) {
    if !routing_required() || routed() {
        return;
    }
    eprintln!(
        "{} {REQUIRE_ENV} is set, but `mp {what}` answered without opening a daemon session",
        "\u{2717}".red()
    );
    eprintln!("  this command still runs in process: it has not been migrated onto the daemon");
    std::process::exit(1);
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

/// A user-supplied path, made absolute against this process's working
/// directory.
///
/// The client is the process with a meaningful cwd; the daemon is started from
/// wherever the machine happened to start it, so a relative path that reached
/// it would resolve somewhere nobody chose. Absolutising here keeps today's
/// semantics exactly (a relative path still means "below where I am standing")
/// and makes the string that crosses the socket unambiguous.
///
/// Nothing is canonicalised: a path that does not exist yet is the normal case
/// (`mp attachment save -o out/`), and following symlinks would answer a different
/// question than the user asked.
pub fn absolutise(path: &Path) -> PathBuf {
    match std::env::current_dir() {
        Ok(cwd) => absolutise_in(path, &cwd),
        Err(e) => {
            // A deleted cwd is the only realistic cause, and a relative path is
            // then meaningless anyway; passing it through unchanged keeps the
            // failure where it was instead of inventing a root.
            warn!("[client] cannot resolve the working directory ({e}); leaving {path:?} relative");
            path.to_path_buf()
        }
    }
}

/// The name a materialised part is written under, given the names this call has
/// already used.
///
/// The daemon materialises one part per call, into a directory of its own, and
/// never renames: two parts sent under one name come back as two handles
/// carrying that one name. The `_1` rule that turns them into two files belongs
/// where the names become paths, which is here - the same rule
/// [`crate::store::read::materialise_attachments`] applied when the client did
/// the materialising, so `mp attachment save` writes what it always wrote.
///
/// Within one call only, deliberately: a rule that looked at what is already on
/// disk would grow a `_1` copy on every run of the same save.
pub fn unique_name(name: String, used: &[String]) -> String {
    crate::parse::unique_in(name, used)
}

/// [`absolutise`] against an explicit base, for a path whose anchor is not the
/// cwd (a draft's own directory, say) and for tests.
pub fn absolutise_in(path: &Path, base: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

// ---------------------------------------------------------------------------
// The session
// ---------------------------------------------------------------------------

/// Connect to the local daemon, starting one if none is listening, or end the
/// run with exit 4.
///
/// The single entry point for every command that reaches the daemon. It never
/// returns a failure: a caller that has to answer from the daemon has nothing
/// to do with one, and a `Result` here would invite exactly the silent
/// fallback the migration forbids.
pub async fn client_session() -> Connection {
    session_requiring(ClientKind::Cli, &[]).await
}

/// [`client_session`] as a `kind` client requiring `required` at the handshake.
async fn session_requiring(kind: ClientKind, required: &[&str]) -> Connection {
    match open_session(kind, required).await {
        Ok((connection, _instance)) => connection,
        Err(why) => unavailable(&why, &socket_path()),
    }
}

/// The same sequence, answering instead of ending the run, with the daemon's
/// `instance_id` beside the connection (P5-U8).
///
/// What the TUI's session thread reconnects with after a daemon died under it:
/// the auto-start policy, the budget and the `MAILYPOPPINS_DAEMON_REQUIRE`
/// bookkeeping are the same ones, because a reconnect is a connect, but a TUI
/// on the alternate screen may not be ended by a diagnostic printed into a
/// terminal in raw mode. `None` means "still nothing there", which is a state
/// the client shows and retries out of.
pub async fn reopen_session() -> Option<(Connection, String)> {
    reopen_requiring(ClientKind::Cli, &[]).await
}

/// [`reopen_session`] as a `kind` client requiring `required` at the handshake.
async fn reopen_requiring(kind: ClientKind, required: &[&str]) -> Option<(Connection, String)> {
    match open_session(kind, required).await {
        Ok(open) => Some(open),
        Err(why) => {
            info!("[client] no daemon to reconnect to: {why}");
            None
        }
    }
}

/// The two routines above, as the TUI takes them (#0126, P5-U10f).
///
/// `clients/tui` links neither this module nor the lifecycle it calls: the
/// socket path comes from the data directory, the on-demand start spawns
/// `mp daemon run`, and the `MAILYPOPPINS_DAEMON_REQUIRE` bookkeeping is this
/// process's. So the binary hands the TUI the two routines and the TUI calls
/// them on its session thread, which leaves exactly one connect routine in the
/// tree and puts the exit-4 diagnostic where it has always been printed: in
/// the process that owns the terminal, before the alternate screen.
///
/// Both halves require [`TUI_REQUIRED_CAPABILITIES`] at the handshake, which a
/// one-shot command does not: a TUI against a daemon too old to stream a
/// mailbox stops at the connect with `capability_missing` instead of opening
/// every large mailbox empty.
///
/// Both announce [`ClientKind::Tui`] where a one-shot command announces `Cli`
/// (PERSO-224): the daemon elects the presenter of a reminder or a new-mail
/// notification from the TUIs and desktop apps attached to it, so a TUI that
/// called itself a CLI would never raise one.
pub fn tui_connector() -> mp_tui::session::Connector {
    mp_tui::session::Connector {
        open: || {
            Box::pin(session_requiring(
                ClientKind::Tui,
                TUI_REQUIRED_CAPABILITIES,
            ))
        },
        reopen: || Box::pin(reopen_requiring(ClientKind::Tui, TUI_REQUIRED_CAPABILITIES)),
    }
}

/// The capabilities the TUI requires at its handshake (#0138, #0142).
///
/// Only the methods an older daemon may lack and the TUI cannot do without:
/// `message.list_stream` is how it opens a received mailbox, and the fallback
/// `message.list` with `limit: null` answers `frame_too_large` past about
/// 34 000 rows; `message.list_conversations` is how it opens one as
/// conversations, which no other method answers, and requiring it here is
/// also what lets the TUI send `message.thread`'s `prefer_mailbox` and
/// `include_drafts`, which shipped with it and which an older daemon would
/// ignore without an error. The one-shot commands go through
/// [`client_session`], which requires nothing, so `mp mail list` keeps
/// working against that daemon.
pub const TUI_REQUIRED_CAPABILITIES: &[&str] =
    &["message.list_stream", "message.list_conversations"];

/// Connect, starting a daemon on demand, or say why it could not be done.
///
/// A daemon that refuses the handshake for a missing capability or a disjoint
/// protocol range is answered at once: it is listening, so starting one on demand would find it running and
/// the retries would meet the same refusal until the budget ran out.
///
/// A daemon that refuses it as shutting down is waited out, up to the start
/// budget, before the on-demand start: it still holds the socket, so a daemon
/// started beside it could not bind, and the next one comes up once it has
/// gone (PERSO-176). The start is told so, since under a login service it is
/// then the manager's restart ([`lifecycle::Before::Stopping`]).
async fn open_session(kind: ClientKind, required: &[&str]) -> Result<(Connection, String), String> {
    let socket = socket_path();

    let leaving = match connect(&socket, kind, required).await {
        Ok(open) => {
            ROUTED.store(true, Ordering::SeqCst);
            return Ok(open);
        }
        Err(e) => {
            if let Some(why) = too_old(&e, kind) {
                return Err(why);
            }
            shutting_down(&e)
        }
    };

    if !autostart_enabled() {
        return Err(if leaving {
            format!("the daemon is shutting down and {AUTOSTART_ENV} turned on-demand starting off")
        } else {
            format!("none is listening and {AUTOSTART_ENV} turned on-demand starting off")
        });
    }

    let budget = autostart_budget();
    if leaving {
        info!("[client] the daemon is shutting down; waiting for it to go before starting one");
        if !lifecycle::wait_until_gone(&socket, budget).await {
            return Err(format!(
                "the daemon is shutting down and was still listening after {} ms",
                budget.as_millis()
            ));
        }
    }
    let deadline = Instant::now() + budget;
    let before = if leaving {
        lifecycle::Before::Stopping
    } else {
        lifecycle::Before::Unknown
    };
    if let Err(e) = autostart(budget, before).await {
        return Err(format!("{e:#}"));
    }

    let mut gap = RETRY_MIN;
    loop {
        match connect(&socket, kind, required).await {
            Ok(open) => {
                ROUTED.store(true, Ordering::SeqCst);
                return Ok(open);
            }
            Err(e) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "one was started but did not answer within {} ms: {e}",
                        budget.as_millis()
                    ));
                }
                tokio::time::sleep(gap).await;
                gap = (gap * 2).min(RETRY_MAX);
            }
        }
    }
}

/// Why a handshake refused for a missing capability or a disjoint protocol
/// range cannot be answered by starting a daemon, naming both versions and
/// the way out: `mp daemon restart` for an older daemon, a newer `mp` when
/// this build is the older side (PERSO-277), or `None` for any other failure.
fn too_old(error: &ClientError, kind: ClientKind) -> Option<String> {
    let refusal = VersionRefusal::from_error(error)?;
    Some(refusal.sentence(env!("CARGO_PKG_VERSION"), kind))
}

/// Whether a handshake was refused by a daemon that is shutting down.
fn shutting_down(error: &ClientError) -> bool {
    matches!(error, ClientError::Rpc(rpc) if rpc.code == ErrorCode::ShuttingDown.code())
}

/// One connect plus `initialize`, under [`CONNECT_TIMEOUT`], with the
/// `instance_id` the handshake reported.
///
/// A TUI also offers [`mp_tui::patch::OPTIONAL_CAPABILITIES`]: the promises
/// that let it fold patch events into the list it holds instead of reading
/// the list again, which a daemon that makes none of them leaves unnamed.
async fn connect(
    socket: &Path,
    kind: ClientKind,
    required: &[&str],
) -> Result<(Connection, String), ClientError> {
    let optional = match kind {
        ClientKind::Tui => mp_tui::patch::OPTIONAL_CAPABILITIES,
        _ => &[],
    };
    let opened = Connection::open_with(
        socket,
        ClientInfo {
            kind,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
        },
        Identity {
            data_dir: crate::config::mailypoppins_data_dir(),
            config_dir: crate::config::config_dir(),
        },
        required,
        optional,
        CONNECT_TIMEOUT,
    )
    .await;
    match opened {
        Ok((connection, hello)) => Ok((connection, hello.instance_id)),
        Err(ClientError::Timeout { .. }) => Err(ClientError::Protocol(format!(
            "it did not complete the handshake within {}s",
            CONNECT_TIMEOUT.as_secs()
        ))),
        Err(e) => Err(e),
    }
}

/// Start a daemon on demand, through the same routine `mp daemon start` uses.
///
/// Sharing it is the point: that routine asks the service manager when this
/// `mp`'s login service is installed, so the daemon is the service's and the
/// service does not crash-loop against one this client spawned (PERSO-219),
/// and otherwise takes the start lock so two clients racing produce one
/// daemon, sweeps a socket a crash left behind, spawns
/// `std::env::current_exe()` in its own session with its stdio in the daemon
/// log, and fails early when the child dies instead of waiting out the bound.
/// A second implementation here would be a second set of those bugs.
async fn autostart(budget: Duration, before: lifecycle::Before) -> Result<()> {
    info!(
        "[client] no daemon at the socket; starting one on demand (bound {} ms)",
        budget.as_millis()
    );
    match lifecycle::start(budget, before).await? {
        0 => Ok(()),
        code => bail!("`mp daemon run` could not be started (exit {code})"),
    }
}

/// The exit-4 diagnostic: why, where the socket is, where the log is, and the
/// exact command to run by hand.
pub fn unavailable(why: &str, socket: &Path) -> ! {
    eprintln!(
        "{} no mailypoppins daemon could serve this command: {why}",
        "\u{2717}".red()
    );
    eprintln!("  socket:     {}", socket.display());
    eprintln!("  daemon log: {}", lifecycle::daemon_log_path().display());
    eprintln!("  start one:  mp daemon run");
    std::process::exit(EXIT_UNAVAILABLE);
}

/// The exit-4 diagnostic of a command whose daemon went away while it ran:
/// what was cut off, where the log is, and `next`, what to do about it.
///
/// Not [`unavailable`]: a daemon served the command until it went, and one
/// may be serving again already, as after a restart, so "no daemon could
/// serve this command" and "start one" would both be false. Running the
/// command again reaches whichever daemon is up, or starts one.
pub fn went_away(why: &str, next: &str) -> ! {
    eprintln!(
        "{} the mailypoppins daemon went away while this command ran: {why}",
        "\u{2717}".red()
    );
    eprintln!("  daemon log: {}", lifecycle::daemon_log_path().display());
    eprintln!("  next:       {next}");
    std::process::exit(EXIT_UNAVAILABLE);
}

/// The `next` of [`went_away`] for a command that is safe to run twice.
pub const RUN_AGAIN: &str = "run the command again";

#[cfg(test)]
mod tests {
    use super::*;
    use mp_protocol::ErrorCode;

    /// The no-daemon list, as plan section 3.6 (P4-U2) fixes it, plus
    /// `mp completions`, which prints a script generated from clap alone.
    #[test]
    fn the_no_daemon_list_is_the_entries_the_plan_names_plus_completions() {
        for (command, sub) in [
            ("daemon", Some("run")),
            ("daemon", Some("start")),
            ("daemon", Some("status")),
            ("daemon", Some("stop")),
            ("daemon", Some("restart")),
            ("util", Some("dump-keys")),
            ("completions", None),
            ("--help", None),
            ("--version", None),
            ("config", Some("path")),
        ] {
            assert!(
                !needs_daemon(Some(command), sub),
                "`mp {command} {sub:?}` is on the no-daemon list"
            );
        }
    }

    /// The one entry the plan calls out by name as *not* being on the list:
    /// the daemon owns configuration, so an init it did not see would leave it
    /// describing a file that changed underneath it.
    #[test]
    fn config_init_and_add_account_are_not_on_the_no_daemon_list() {
        assert!(needs_daemon(Some("config"), Some("init")));
        assert!(needs_daemon(Some("config"), Some("add-account")));
        assert!(needs_daemon(Some("config"), Some("show")));
    }

    #[test]
    fn every_other_command_needs_a_daemon() {
        for (command, sub) in [
            ("draft", Some("send")),
            ("draft", Some("list")),
            ("draft", Some("new")),
            ("draft", Some("delete")),
            ("sync", None),
            ("watch", None),
            ("attachment", Some("save")),
            ("mail", Some("show")),
            ("mail", Some("search")),
            ("mail", Some("archive")),
            ("mail", Some("delete")),
            ("outbox", Some("list")),
            ("contacts", Some("search")),
            ("calendar", Some("list")),
            ("account", Some("list")),
            ("util", Some("gc")),
            ("util", Some("cutover")),
            ("util", Some("dump-mailbox")),
        ] {
            assert!(
                needs_daemon(Some(command), sub),
                "`mp {command} {sub:?}` is not on the no-daemon list, so it needs a daemon"
            );
        }
        // A bare `mp` is the TUI or a dry-run preview; both need the engine.
        assert!(needs_daemon(None, None));
    }

    /// A handshake refused for a missing capability or a disjoint protocol
    /// range is answered at once, naming both versions, what is missing and
    /// the way out; any other failure still goes to the on-demand start.
    #[test]
    fn only_a_version_refusal_is_answered_without_an_autostart() {
        let missing = ClientError::Rpc(mp_protocol::RpcError {
            code: ErrorCode::CapabilityMissing.code(),
            message: "the daemon does not offer every required capability".to_string(),
            data: Some(serde_json::json!({
                "missing": ["message.list_stream"],
                "daemon": {"version": "0.11.0", "min": 1, "max": 1},
            })),
        });
        let why = too_old(&missing, ClientKind::Cli).expect("a missing capability is final");
        assert!(why.contains("message.list_stream"), "{why}");
        assert!(why.contains("mailypoppins 0.11.0"), "{why}");
        assert!(
            why.contains(concat!("mailypoppins ", env!("CARGO_PKG_VERSION"))),
            "{why}"
        );
        assert!(why.contains("mp daemon restart"), "{why}");

        let older = ClientError::Rpc(mp_protocol::RpcError {
            code: ErrorCode::CapabilityMissing.code(),
            message: "the daemon does not offer every required capability".to_string(),
            data: Some(serde_json::json!({"missing": ["message.list_stream"]})),
        });
        let why = too_old(&older, ClientKind::Cli)
            .expect("a daemon that predates the version is final too");
        assert!(why.contains("does not report its version"), "{why}");
        assert!(why.contains("message.list_stream"), "{why}");

        let disjoint = ClientError::Rpc(mp_protocol::RpcError {
            code: ErrorCode::ProtocolIncompatible.code(),
            message: "no protocol version is supported by both sides".to_string(),
            data: Some(serde_json::json!({
                "daemon": {"version": "9.0.0", "min": 2, "max": 2},
                "client": {"min": 1, "max": 1},
            })),
        });
        let why = too_old(&disjoint, ClientKind::Cli).expect("a disjoint protocol range is final");
        assert!(why.contains("mailypoppins 9.0.0"), "{why}");
        assert!(why.contains("protocol 2"), "{why}");
        // The daemon is the newer side: restarting it from this build would
        // put it back on the older one, so the way out is a newer mp.
        assert!(
            why.contains("install the matching mp (mailypoppins 9.0.0)"),
            "{why}"
        );
        assert!(!why.contains("mp daemon restart"), "{why}");

        let below = ClientError::Rpc(mp_protocol::RpcError {
            code: ErrorCode::ProtocolIncompatible.code(),
            message: "no protocol version is supported by both sides".to_string(),
            data: Some(serde_json::json!({"daemon": {"version": "0.0.1", "min": 0, "max": 0}})),
        });
        let why = too_old(&below, ClientKind::Cli).expect("a disjoint protocol range is final");
        assert!(why.contains("mp daemon restart"), "{why}");

        assert!(too_old(&ClientError::NotRunning, ClientKind::Cli).is_none());
        let shutting_down = ClientError::Rpc(mp_protocol::RpcError {
            code: ErrorCode::ShuttingDown.code(),
            message: "shutting down".to_string(),
            data: None,
        });
        assert!(
            too_old(&shutting_down, ClientKind::Cli).is_none(),
            "a daemon on its way out is replaced by the on-demand start"
        );
        assert!(super::shutting_down(&shutting_down));
        assert!(!super::shutting_down(&missing));
        assert!(!super::shutting_down(&ClientError::NotRunning));
    }

    #[test]
    fn absolutisation_keeps_an_absolute_path_and_anchors_a_relative_one() {
        assert_eq!(
            absolutise_in(Path::new("/tmp/out"), Path::new("/somewhere/else")),
            PathBuf::from("/tmp/out"),
            "an absolute path is already unambiguous"
        );
        assert_eq!(
            absolutise_in(Path::new("out"), Path::new("/home/user/work")),
            PathBuf::from("/home/user/work/out")
        );
        assert_eq!(
            absolutise_in(Path::new("."), Path::new("/home/user/work")),
            PathBuf::from("/home/user/work/."),
            "the default `mp attachment save` destination, anchored but not normalised: \
             canonicalising would resolve symlinks the user did not ask about"
        );
    }
}
