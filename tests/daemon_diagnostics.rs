//! Health, logs and the support bundle, over a socket (P6-U7, ticket #0125).
//!
//! The plan's sentence, verbatim: *"`diagnostic.health`, `diagnostic.logs`,
//! `diagnostic.support_bundle` (redacted). Feeds the TUI activity overlay and
//! the future GUI."* The parity matrix carries the same subject three times:
//! `LIF-07` (health and support diagnostics), and `INT-02` / `OBS-05`, which
//! both name `diagnostic.log_path` as the surface the log file is reached
//! through.
//!
//! Almost every row here is a real `mp daemon run` over a real socket: a
//! health report is a statement about a live process - its uptime, its
//! connections, its runtimes, the socket it owns and the log it is writing -
//! and none of that can be produced in process. The TUI half of the unit is
//! `src/tui/diagnostics_tests.rs`, which is where a `&mut App` is.
//!
//! # The contract this file pins
//!
//! One Rust name, `DIAGNOSTIC_METHOD_SPECS`, which exists and grows from one
//! entry to five. Everything else is on the wire and on stdout, so **this file
//! compiles against the tree as committed** and every contract row fails at
//! runtime naming what is missing. The implementer (P6-U8) does not edit it;
//! they make it pass.
//!
//! ```text
//! diagnostic.health {}    Query      -> {
//!     instance_id, version, protocol_version, uptime_secs, pid,
//!     socket, log_path, clients,
//!     accounts: [{name, runtime, last_sync: {finished_at, outcome}, watcher}],
//!     holds, operations: {active}, store: {path, size_bytes},
//!     checks: [{name, status, detail}]
//! }
//!     runtime  is `opening` | `ready` | `blocked`, `daemon.status`'s vocabulary.
//!     watcher  is `running` | `stopped`.
//!     last_sync is {null, null} until a tick lands, then {rfc3339, "ok"|"failed"}.
//!     checks are, in this order: config_loaded, store_open, socket_owner,
//!            log_writable, then `account:<name>` in configuration order.
//!     status   is `ok` | `warn` | `fail`; detail is never empty.
//!
//! diagnostic.log_path {}  Query      -> {path}
//!     The file the daemon is writing, `<data_dir>/logs/mailypoppins-<date>.log`,
//!     which is the file `Action::OpenLogFile` opens (INT-02, OBS-05).
//!
//! diagnostic.logs {lines?, level?, since?}  Query
//!                                -> {path, lines: [{ts, level, target, message}], truncated}
//!     lines defaults to 200 and above 5000 is -32602; level is one of
//!     trace|debug|info|warn|error and is a *minimum*; since is RFC3339.
//!     ts is RFC3339 with the daemon's local offset, level is lowercase,
//!     target is "" for a line that carries none, and a line that does not
//!     parse at all is kept as {null, null, "", <the whole line>}.
//!
//! diagnostic.support_bundle {out?, redact?}  Operation, Durable
//!                                -> {operation_id}
//!     settles {path, files: [...], redactions}
//!     A directory, not an archive: this tree links no tar and no gzip, and a
//!     new dependency is not this unit's to add. Five files and nothing else:
//!     config.toml, daemon-status.json, health.json, log.txt, version.txt.
//!     redact defaults to true and replaces every secret value with
//!     `<redacted>`, everywhere in the bundle.
//!
//! state.event {kind: "diagnostic.check_changed",
//!              payload: {name, status, detail}}   -> every bootstrapped client
//!     Published when a check's `status` changes, or its `detail` changes
//!     under `warn` or `fail`; never for a check that did not move, nor for a
//!     new detail under `ok`.
//!
//! state.bootstrap's snapshot.diagnostics: the checks that are not `ok`, in
//!     `checks` order, each item the `checks` item verbatim.
//!
//! mp daemon health [--json]
//! mp daemon logs [--lines N] [--level L] [--json]
//! mp daemon support-bundle [OUT] [--no-redact]
//! ```
//!
//! # Why the bundle is a directory
//!
//! `Cargo.lock` holds neither `tar` nor `flate2`, and section 2.4 of the plan
//! says no to a new download that a unit can do without. A directory of five
//! files is what `tar czf` would have been handed anyway, and a user who wants
//! one archive runs the `tar` his machine already has. The contract names the
//! five entries and their order, so adding the archive later is a wrapper
//! rather than a reshuffle.
//!
//! # Why redaction is by value and not only by key
//!
//! A key-matching pass over `config.toml` catches `password`, `client_secret`
//! and every `*_token`, and it catches nothing in `log.txt`, where the same
//! string may have been logged by a library that did not know it was a secret.
//! So the rule is both: the keys decide *what is a secret*, and every value so
//! identified is then struck from every text file in the bundle. The row that
//! proves it seeds the sandbox configuration with five marker strings and
//! greps the finished bundle for each of them; `--no-redact` is the control
//! that keeps the row from passing vacuously over an empty bundle.
//!
//! # What this file deliberately does not pin
//!
//! - **The TUI's reading of the event.** `src/tui/diagnostics_tests.rs` owns
//!   the activity-overlay half: which `StatusLevel` a flipped check lands at
//!   and that no golden frame moves.
//! - **`diagnostic.store_gc`.** `tests/daemon_admin_slice.rs` owns the sweep;
//!   the only thing said about it here is that it stays in the family and
//!   keeps its place in the spec array.
//! - **The daemon's log *content*.** What the daemon logs is
//!   `docs/daemon-operations.md`'s business. This file pins how a line is
//!   parsed, not which lines exist, and every row picks its lines by level or
//!   by a substring the daemon has always written.

mod support;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tempfile::TempDir;

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::RpcError;

use mailypoppins::daemon::dispatch::{CancelScope, MethodKind};
use mailypoppins::daemon::methods::diagnostic::DIAGNOSTIC_METHOD_SPECS;
use mailypoppins::engine_lock::EngineLock;
use mailypoppins::store::Store;

use support::parity::{mp_no_daemon, socket_path, DaemonFixture};

// ---------------------------------------------------------------------------
// The contract's constants
// ---------------------------------------------------------------------------

/// The five methods of the family, in the order their spec array declares
/// them, which is method-name order like every other family.
const DIAGNOSTIC_METHODS: [&str; 5] = [
    "diagnostic.health",
    "diagnostic.log_path",
    "diagnostic.logs",
    "diagnostic.store_gc",
    "diagnostic.support_bundle",
];

/// The four checks every health report carries, in report order, whatever the
/// configuration holds.
const FIXED_CHECKS: [&str; 4] = [
    "config_loaded",
    "store_open",
    "socket_owner",
    "log_writable",
];

/// The keys of a health report, sorted.
const HEALTH_KEYS: [&str; 13] = [
    "accounts",
    "checks",
    "clients",
    "holds",
    "instance_id",
    "log_path",
    "operations",
    "pid",
    "protocol_version",
    "socket",
    "store",
    "uptime_secs",
    "version",
];

/// The keys of one account's entry in a health report, sorted.
const HEALTH_ACCOUNT_KEYS: [&str; 5] = ["last_sync", "name", "runtime", "stuck_turn", "watcher"];

/// The keys of one check, sorted. The same three the event carries and the
/// same three `snapshot.diagnostics` carries.
const CHECK_KEYS: [&str; 3] = ["detail", "name", "status"];

/// The keys of one parsed log line, sorted.
const LOG_LINE_KEYS: [&str; 4] = ["level", "message", "target", "ts"];

/// The five files a bundle holds, sorted, which is also the order `files`
/// reports them in.
const BUNDLE_FILES: [&str; 5] = [
    "config.toml",
    "daemon-status.json",
    "health.json",
    "log.txt",
    "version.txt",
];

/// How many lines `diagnostic.logs` answers when the caller names none.
const DEFAULT_LOG_LINES: usize = 200;

/// The most it will answer at all; above this is `-32602`.
const MAX_LOG_LINES: usize = 5000;

/// The kind a flipped check travels as.
const KIND_CHECK_CHANGED: &str = "diagnostic.check_changed";

/// The word that replaces a secret in a redacted bundle.
const REDACTED: &str = "<redacted>";

/// JSON-RPC's own "invalid params".
const INVALID_PARAMS: i32 = -32602;

/// The daemon's "your `config.toml` does not load".
const CONFIG_INVALID: i32 = -32007;

/// The two accounts every row is about.
const ALPHA: &str = "alpha";
const BETA: &str = "beta";

/// The five secrets seeded into the sandbox configuration.
///
/// Literals with a marker prefix, so a grep of the finished bundle is
/// unambiguous and a failure names the exact field that survived.
const MARKERS: [&str; 5] = [
    "P6U7-MARKER-smtp-password",
    "P6U7-MARKER-imap-password",
    "P6U7-MARKER-client-secret",
    "P6U7-MARKER-access-token",
    "P6U7-MARKER-refresh-token",
];

/// The sandbox configuration: two accounts with no host anywhere, so no
/// runtime reaches for a network, and every key one the load reads, so a
/// seeded root passes every check.
const CONFIG: &str = r#"[[accounts]]
name = "alpha"
default_from = "alpha@example.com"

[accounts.smtp]
username = "alpha@example.com"

[accounts.imap]
username = "alpha@example.com"

[accounts.oauth2]
client_id = "00000000-0000-0000-0000-000000000000"
tenant_id = "common"

[[accounts]]
name = "beta"
default_from = "beta@example.com"
"#;

/// [`CONFIG`] with five secrets in the five key shapes the redaction rule
/// names, for the bundle rows. No secret lives in `config.toml` any more, so
/// the load ignores all five and `config_loaded` warns about them, which is
/// why the other rows do not seed this one; a file written before the secrets
/// backend still carries them, and the bundle must still strike them.
const CONFIG_WITH_SECRETS: &str = r#"[[accounts]]
name = "alpha"
default_from = "alpha@example.com"

[accounts.smtp]
username = "alpha@example.com"
password = "P6U7-MARKER-smtp-password"

[accounts.imap]
username = "alpha@example.com"
password = "P6U7-MARKER-imap-password"

[accounts.oauth2]
client_id = "00000000-0000-0000-0000-000000000000"
tenant_id = "common"
client_secret = "P6U7-MARKER-client-secret"
access_token = "P6U7-MARKER-access-token"
refresh_token = "P6U7-MARKER-refresh-token"

[[accounts]]
name = "beta"
default_from = "beta@example.com"
"#;

/// How long a row waits for an operation to settle or an event to arrive.
const DEADLINE: Duration = Duration::from_secs(20);

/// Poll interval for every bounded wait.
const TICK: Duration = Duration::from_millis(25);

// ---------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------

/// A seeded root and a daemon serving it.
///
/// The field order is the drop order: the daemon dies before the directory it
/// was reading is removed.
struct Diag {
    daemon: Option<DaemonFixture>,
    tmp: TempDir,
}

impl Diag {
    /// Seed the root, then start a daemon over it. In that order: the daemon
    /// loads `config.toml` once, at startup.
    fn start() -> Diag {
        Diag::start_with(&[])
    }

    /// The same, with hooks put back on top of the sandbox.
    fn start_with(env: &[(&str, &str)]) -> Diag {
        Diag::launch(CONFIG, env)
    }

    /// The same over [`CONFIG_WITH_SECRETS`], for the bundle rows.
    fn start_with_secrets() -> Diag {
        Diag::launch(CONFIG_WITH_SECRETS, &[])
    }

    fn launch(config: &str, env: &[(&str, &str)]) -> Diag {
        let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
        seed(tmp.path(), config);
        let daemon = DaemonFixture::start_with(tmp.path(), None, env);
        wait_settled(tmp.path());
        Diag {
            daemon: Some(daemon),
            tmp,
        }
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    /// Run the client against the same root.
    fn mp(&self, args: &[&str]) -> Output {
        self.daemon
            .as_ref()
            .expect("the daemon is live for as long as the fixture is")
            .mp(args)
    }

    /// End the daemon and wait until it is gone.
    fn stop(mut self) {
        if let Some(daemon) = self.daemon.take() {
            daemon.stop();
        }
    }
}

/// Write the configuration and one store per account under `root`.
fn seed(root: &Path, config: &str) {
    fs::create_dir_all(root).unwrap_or_else(|e| panic!("create {}: {e}", root.display()));
    fs::write(root.join("config.toml"), config).expect("write config.toml");
    for account in [ALPHA, BETA] {
        let dir = account_dir(root, account);
        fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("create {}: {e}", dir.display()));
        drop(Store::open(dir.join("store.sqlite3")).expect("open the seeded store"));
    }
}

/// `<root>/accounts/<account>`.
fn account_dir(root: &Path, account: &str) -> PathBuf {
    root.join("accounts").join(account)
}

/// The engine lock of `account` under `root`, which a test holds to make a
/// runtime come up blocked.
fn engine_lock_path(root: &Path, account: &str) -> PathBuf {
    account_dir(root, account).join("store.lock")
}

/// `<root>/logs/mailypoppins-<today>.log`, the file the daemon writes.
///
/// Derived from the directory rather than from a date this test computes: the
/// daemon opens whatever `crate::config::latest_log_file` would find, and a
/// row that guessed the date would break at midnight.
fn log_file(root: &Path) -> PathBuf {
    let mut candidates: Vec<PathBuf> = fs::read_dir(root.join("logs"))
        .unwrap_or_else(|e| panic!("read {}/logs: {e}", root.display()))
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("mailypoppins-") && name.ends_with(".log"))
        })
        .collect();
    candidates.sort();
    candidates
        .pop()
        .unwrap_or_else(|| panic!("the daemon writes a log file under {}/logs", root.display()))
}

/// Put one of the configuration's secrets into the daemon's own log file.
///
/// Every marker lives in `config.toml` and in no other file of a bundle, so a
/// redaction pass that ran over that one file and skipped the other four
/// would satisfy every assertion about the markers. This is what makes the
/// redaction row a statement about `log.txt` as well: the same string arrives
/// there the way a real one would, logged by something that did not know it
/// was a secret.
///
/// The line is written in the format the daemon's own writer produces, at a
/// level that carries no target, so the log reader parses it and renders it
/// back into `log.txt` with the marker intact.
fn log_a_secret(root: &Path, marker: &str) -> String {
    let path = log_file(root);
    let message = format!("a careless library logged {marker}");
    append_line(&path, &format!("2026-09-21 19:25:59.921 [WARN] {message}"));
    message
}

/// Append `line` to the daemon's log in one `O_APPEND` write, the way the
/// daemon writes each of its records: it lands between two of them, never
/// inside one. Reading the file and writing it back whole would race the
/// daemon, which logs on, and could catch one of its records half written.
fn append_line(path: &Path, line: &str) {
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .and_then(|mut log| log.write_all(format!("{line}\n").as_bytes()))
        .unwrap_or_else(|e| panic!("append to {}: {e}", path.display()));
}

/// Wait until every account's runtime has reported.
///
/// A runtime is started asynchronously, so a row that asserts `ready` or
/// `blocked` would otherwise race the start that decides it and read
/// `opening`. `daemon.status` is the settled-state oracle every other suite
/// polls, and it answers ahead of the handshake gate.
fn wait_settled(root: &Path) {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let status = block_on(async {
            let mut conn = Connection::connect(&socket_path(root))
                .await
                .expect("connecting to a live daemon socket succeeds");
            conn.call("daemon.status", json!({}))
                .await
                .expect("daemon.status answers ahead of the handshake")
        });
        let opening = status["accounts"]
            .as_array()
            .is_some_and(|accounts| accounts.iter().any(|a| a["state"] == json!("opening")));
        if !opening {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "an account was still opening after {DEADLINE:?}: {status}"
        );
        std::thread::sleep(TICK);
    }
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a current-thread runtime")
        .block_on(future)
}

/// A handshaken connection, which is what every domain method needs.
async fn client(root: &Path) -> Connection {
    let mut conn = Connection::connect(&socket_path(root))
        .await
        .expect("connecting to a live daemon socket succeeds");
    conn.initialize(
        ClientInfo {
            kind: ClientKind::Tui,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
        },
        Identity {
            data_dir: root.to_path_buf(),
            config_dir: root.to_path_buf(),
        },
        &[],
        &[],
    )
    .await
    .expect("a compatible handshake succeeds");
    conn
}

/// The same, bootstrapped, so it receives events.
async fn subscribed(root: &Path) -> Connection {
    let mut conn = client(root).await;
    conn.call("state.bootstrap", json!({}))
        .await
        .expect("a bootstrap registers this connection for events");
    conn
}

/// One call that must be answered.
async fn call(conn: &mut Connection, method: &str, params: Value) -> Value {
    match tokio::time::timeout(DEADLINE, conn.call(method, params)).await {
        Ok(Ok(value)) => value,
        Ok(Err(e)) => panic!("{method} was refused: {e:?}"),
        Err(_) => panic!("{method} did not answer within {DEADLINE:?}"),
    }
}

/// One call that must be refused, and the typed error it was refused with.
async fn call_err(conn: &mut Connection, method: &str, params: Value) -> RpcError {
    let error = tokio::time::timeout(DEADLINE, conn.call(method, params))
        .await
        .unwrap_or_else(|_| panic!("{method} did not answer within {DEADLINE:?}"))
        .expect_err("this call must be refused");
    match error {
        ClientError::Rpc(error) => error,
        other => panic!("{method}: expected a typed RPC error, got {other:?}"),
    }
}

/// Start an operation and answer its terminal `operation.status` object.
async fn run_operation(conn: &mut Connection, method: &str, params: Value) -> Value {
    let started = call(conn, method, params).await;
    let id = started["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{method} answers with an operation_id: {started}"))
        .to_string();
    assert_eq!(
        started.as_object().map(serde_json::Map::len),
        Some(1),
        "{method} answers with the id and nothing else: {started}"
    );
    let start = Instant::now();
    loop {
        let status = call(conn, "operation.status", json!({"operation_id": &id})).await;
        let state = status["state"]
            .as_str()
            .unwrap_or_else(|| panic!("operation.status always carries a state: {status}"))
            .to_string();
        if matches!(state.as_str(), "succeeded" | "failed" | "cancelled") {
            assert_eq!(state, "succeeded", "{method} settled as {state}: {status}");
            return status["result"].clone();
        }
        assert!(
            start.elapsed() < DEADLINE,
            "{method} was still {state} after {DEADLINE:?}"
        );
        tokio::time::sleep(TICK).await;
    }
}

/// Read notifications until one carries `kind`, and answer its payload.
async fn await_kind(conn: &mut Connection, kind: &str) -> Value {
    let deadline = Instant::now() + DEADLINE;
    loop {
        assert!(
            Instant::now() < deadline,
            "no {kind} event arrived within {DEADLINE:?}"
        );
        let notification = tokio::time::timeout(DEADLINE, conn.next_notification())
            .await
            .unwrap_or_else(|_| panic!("no {kind} arrived within {DEADLINE:?}"))
            .unwrap_or_else(|| panic!("the daemon closed the connection before any {kind}"));
        if notification.params["kind"] == kind {
            return notification.params["payload"].clone();
        }
    }
}

/// Read `diagnostic.check_changed` events until one is about `name`, and
/// answer its payload: an account check settling in the meantime is not the
/// one a row is waiting for.
async fn await_check(conn: &mut Connection, name: &str) -> Value {
    loop {
        let payload = await_kind(conn, KIND_CHECK_CHANGED).await;
        if payload["name"] == name {
            return payload;
        }
    }
}

/// An object's keys, sorted.
fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .unwrap_or_else(|| panic!("an object, and this is {value}"))
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

/// The `checks` array of a health report, as values.
fn checks(health: &Value) -> Vec<Value> {
    health["checks"]
        .as_array()
        .unwrap_or_else(|| panic!("a health report carries a checks array: {health}"))
        .clone()
}

/// One check by name, or a failure naming the ones that are there.
fn check(health: &Value, name: &str) -> Value {
    let all = checks(health);
    all.iter()
        .find(|check| check["name"] == json!(name))
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "no check named {name}; the report carries {:?}",
                all.iter()
                    .map(|check| check["name"].clone())
                    .collect::<Vec<_>>()
            )
        })
}

/// The names of a health report's checks, in report order.
fn check_names(health: &Value) -> Vec<String> {
    checks(health)
        .iter()
        .map(|check| {
            check["name"]
                .as_str()
                .unwrap_or_else(|| panic!("a check carries a name: {check}"))
                .to_string()
        })
        .collect()
}

/// A `u64` field, or a failure naming it.
fn number(value: &Value, field: &str) -> u64 {
    value[field]
        .as_u64()
        .unwrap_or_else(|| panic!("{field} is a number: {value}"))
}

/// A string field, or a failure naming it.
fn text(value: &Value, field: &str) -> String {
    value[field]
        .as_str()
        .unwrap_or_else(|| panic!("{field} is a string: {value}"))
        .to_string()
}

fn stdout_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr_text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

fn stdout_lines(out: &Output) -> Vec<String> {
    stdout_text(out).lines().map(str::to_string).collect()
}

fn code(out: &Output) -> i32 {
    out.status.code().unwrap_or(-1)
}

/// Every regular file under `dir`, as paths relative to it, sorted.
fn tree(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    walk(dir, dir, &mut found);
    found.sort();
    found
}

fn walk(root: &Path, dir: &Path, found: &mut Vec<String>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(root, &path, found);
        } else {
            found.push(
                path.strip_prefix(root)
                    .expect("a path under the root it was walked from")
                    .display()
                    .to_string(),
            );
        }
    }
}

/// Every text file of a bundle, concatenated, which is what a grep for a
/// secret has to be run against.
fn bundle_text(dir: &Path) -> String {
    tree(dir)
        .iter()
        .map(|name| fs::read_to_string(dir.join(name)).unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The bundle directory one settled `diagnostic.support_bundle` wrote.
fn bundle_dir(result: &Value) -> PathBuf {
    let path = PathBuf::from(text(result, "path"));
    assert!(
        path.is_dir(),
        "a support bundle is a directory, and {} is not one",
        path.display()
    );
    path
}

// ===========================================================================
// 1. The family
// ===========================================================================

/// Five declarations, and the four facts each one fixes: the wire name, the
/// kind, the first protocol version, and what a disconnect does to it.
#[test]
fn the_diagnostic_family_declares_five_methods() {
    let names: Vec<&str> = DIAGNOSTIC_METHOD_SPECS
        .iter()
        .map(|spec| spec.name)
        .collect();
    assert_eq!(
        names, DIAGNOSTIC_METHODS,
        "the family serves exactly these five"
    );

    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "the array is in method-name order");

    for spec in DIAGNOSTIC_METHOD_SPECS {
        assert_eq!(spec.since, 1, "{} is served from protocol 1", spec.name);
    }
}

/// The three reads are queries, the bundle is a durable operation.
///
/// Durable and not `PerConnection`: a bundle is asked for by a client that is
/// about to send it somewhere and may well close its window while the daemon
/// is still copying, and a half-written bundle directory is worse than none.
#[test]
fn the_reads_are_queries_and_the_bundle_is_a_durable_operation() {
    let kind_of = |name: &str| {
        DIAGNOSTIC_METHOD_SPECS
            .iter()
            .find(|spec| spec.name == name)
            .unwrap_or_else(|| panic!("{name} is declared by the family"))
    };

    for name in [
        "diagnostic.health",
        "diagnostic.log_path",
        "diagnostic.logs",
    ] {
        assert_eq!(
            kind_of(name).kind,
            MethodKind::Query,
            "{name} reads and changes nothing"
        );
    }
    let bundle = kind_of("diagnostic.support_bundle");
    assert_eq!(bundle.kind, MethodKind::Operation);
    assert_eq!(
        bundle.cancel_scope,
        CancelScope::Durable,
        "a bundle half written to disk is worse than one nobody asked for"
    );
}

/// A connection is offered the four new names, so nothing is served
/// unadvertised.
#[test]
fn the_handshake_advertises_the_four_new_names() {
    let diag = Diag::start();
    let offered = block_on(async {
        let mut conn = Connection::connect(&socket_path(diag.root()))
            .await
            .expect("connect");
        let result = conn
            .initialize(
                ClientInfo {
                    kind: ClientKind::Tui,
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                },
                Identity {
                    data_dir: diag.root().to_path_buf(),
                    config_dir: diag.root().to_path_buf(),
                },
                &[],
                &[],
            )
            .await
            .expect("a compatible handshake succeeds");
        result.capabilities
    });

    for name in DIAGNOSTIC_METHODS {
        assert!(
            offered.iter().any(|capability| capability == name),
            "{name} is served, so it is advertised; the offer was {offered:?}"
        );
    }
    diag.stop();
}

// ===========================================================================
// 2. diagnostic.health
// ===========================================================================

/// The report's shape: thirteen keys, and every one of them a fact about this
/// process.
#[test]
fn health_reports_the_daemon_this_client_is_talking_to() {
    let diag = Diag::start();
    let (health, status) = block_on(async {
        let mut conn = client(diag.root()).await;
        let health = call(&mut conn, "diagnostic.health", json!({})).await;
        let status = call(&mut conn, "daemon.status", json!({})).await;
        (health, status)
    });

    assert_eq!(keys(&health), HEALTH_KEYS, "the report's keys are fixed");
    assert_eq!(
        health["instance_id"], status["instance_id"],
        "health describes the daemon `daemon.status` describes"
    );
    assert_eq!(health["pid"], status["pid"], "and the same process");
    assert_eq!(
        text(&health, "version"),
        env!("CARGO_PKG_VERSION"),
        "the version is this build's"
    );
    assert_eq!(
        number(&health, "protocol_version"),
        1,
        "the protocol version is the integer this connection negotiated, not a range"
    );
    assert_eq!(
        text(&health, "socket"),
        socket_path(diag.root()).display().to_string(),
        "the socket is the one this client connected to"
    );
    assert_eq!(
        text(&health, "log_path"),
        log_file(diag.root()).display().to_string(),
        "and the log is the file the daemon is writing"
    );
    assert!(
        number(&health, "uptime_secs") < 120,
        "a daemon started by this row is seconds old: {health}"
    );
    diag.stop();
}

/// The counters: one client per live connection, zero holds, zero operations,
/// and a store size the seeded tree actually carries.
#[test]
fn health_counts_the_connections_the_holds_and_the_operations() {
    let diag = Diag::start();
    let (alone, together) = block_on(async {
        let mut first = client(diag.root()).await;
        // The probes `wait_settled` closed are dropped by the daemon when it
        // reads their end of the socket, which on a loaded machine can be
        // after this connection's first call: ask until they are gone.
        let deadline = Instant::now() + DEADLINE;
        let alone = loop {
            let health = call(&mut first, "diagnostic.health", json!({})).await;
            if number(&health, "clients") == 1 || Instant::now() >= deadline {
                break health;
            }
            tokio::time::sleep(TICK).await;
        };
        let mut second = client(diag.root()).await;
        let together = call(&mut second, "diagnostic.health", json!({})).await;
        (alone, together)
    });

    assert_eq!(
        number(&alone, "clients"),
        1,
        "the asking connection counts itself: {alone}"
    );
    assert_eq!(
        number(&together, "clients"),
        2,
        "and a second connection is the second client: {together}"
    );
    assert_eq!(number(&alone, "holds"), 0, "nothing is holding");
    assert_eq!(
        number(&alone["operations"], "active"),
        0,
        "and nothing is running"
    );
    assert_eq!(
        keys(&alone["operations"]),
        vec!["active".to_string()],
        "an object, so a count of failures joins it without a version bump"
    );

    assert_eq!(
        keys(&alone["store"]),
        vec!["path".to_string(), "size_bytes".to_string()]
    );
    assert_eq!(
        text(&alone["store"], "path"),
        diag.root().join("accounts").display().to_string(),
        "the store path is the tree that holds every account's store"
    );
    assert!(
        number(&alone["store"], "size_bytes") > 0,
        "two seeded stores are more than zero bytes: {alone}"
    );
    diag.stop();
}

/// One entry per configured account, in configuration order, each carrying
/// its runtime, its watcher and how its last sync went.
#[test]
fn health_reports_one_entry_per_account() {
    let diag = Diag::start();
    let health = block_on(async {
        let mut conn = client(diag.root()).await;
        call(&mut conn, "diagnostic.health", json!({})).await
    });

    let accounts = health["accounts"]
        .as_array()
        .unwrap_or_else(|| panic!("accounts is an array: {health}"))
        .clone();
    assert_eq!(
        accounts
            .iter()
            .map(|account| text(account, "name"))
            .collect::<Vec<_>>(),
        vec![ALPHA.to_string(), BETA.to_string()],
        "in configuration order, which is the order every other list uses"
    );

    for account in &accounts {
        assert_eq!(keys(account), HEALTH_ACCOUNT_KEYS);
        assert_eq!(
            text(account, "runtime"),
            "ready",
            "a seeded account whose lock nobody holds is serving: {account}"
        );
        assert_eq!(
            text(account, "watcher"),
            "running",
            "and a serving runtime is being watched: {account}"
        );
        assert_eq!(
            keys(&account["last_sync"]),
            vec!["finished_at".to_string(), "outcome".to_string()]
        );
        assert_eq!(
            account["last_sync"],
            json!({"finished_at": null, "outcome": null}),
            "nothing has synced, and the keys are there anyway: {account}"
        );
        assert_eq!(
            account["stuck_turn"],
            Value::Null,
            "no operation has held the turn past the watchdog's threshold (PERSO-394): {account}"
        );
    }
    diag.stop();
}

/// The four fixed checks come first, in their fixed order, then one per
/// account, and every one of them carries a sentence.
#[test]
fn health_carries_the_four_fixed_checks_and_one_per_account() {
    let diag = Diag::start();
    let health = block_on(async {
        let mut conn = client(diag.root()).await;
        call(&mut conn, "diagnostic.health", json!({})).await
    });

    let expected: Vec<String> = FIXED_CHECKS
        .iter()
        .map(|name| name.to_string())
        .chain([format!("account:{ALPHA}"), format!("account:{BETA}")])
        .collect();
    assert_eq!(
        check_names(&health),
        expected,
        "the fixed checks in their order, then the accounts in theirs"
    );

    for check in checks(&health) {
        assert_eq!(keys(&check), CHECK_KEYS, "one shape for every check");
        assert_eq!(
            text(&check, "status"),
            "ok",
            "a seeded root passes every check: {check}"
        );
        assert!(
            !text(&check, "detail").is_empty(),
            "a check always says why, including when it passes: {check}"
        );
    }
    diag.stop();
}

/// A `status` is one of three words, and the socket check is about *this*
/// socket.
#[test]
fn every_check_status_is_one_of_three_words() {
    let diag = Diag::start();
    let health = block_on(async {
        let mut conn = client(diag.root()).await;
        call(&mut conn, "diagnostic.health", json!({})).await
    });

    for check in checks(&health) {
        let status = text(&check, "status");
        assert!(
            matches!(status.as_str(), "ok" | "warn" | "fail"),
            "a check status is ok, warn or fail, and this one is {status:?}: {check}"
        );
    }
    assert!(
        text(&check(&health, "socket_owner"), "detail")
            .contains(&socket_path(diag.root()).display().to_string()),
        "the socket check names the socket it looked at"
    );
    assert!(
        text(&check(&health, "log_writable"), "detail")
            .contains(&log_file(diag.root()).display().to_string()),
        "and the log check names the file it wrote to"
    );
    diag.stop();
}

/// An account whose engine lock is held elsewhere is a warning, not a failure:
/// the daemon still serves its reads, and a second `mp` holding the lock is a
/// normal state of this machine.
#[test]
fn an_account_blocked_by_another_engine_is_a_warning() {
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    seed(tmp.path(), CONFIG);
    let held = EngineLock::try_acquire_at(&engine_lock_path(tmp.path(), BETA), BETA)
        .expect("the engine lock is readable")
        .expect("and free before the daemon starts");
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());

    let health = block_on(async {
        let mut conn = client(tmp.path()).await;
        call(&mut conn, "diagnostic.health", json!({})).await
    });

    let beta = check(&health, &format!("account:{BETA}"));
    assert_eq!(
        text(&beta, "status"),
        "warn",
        "a lock held elsewhere is a warning: {beta}"
    );
    assert!(
        !text(&beta, "detail").is_empty(),
        "and it says whose lock it is: {beta}"
    );
    assert!(
        text(&beta, "detail").starts_with("blocked: "),
        "without repeating the account the check's name carries: {beta}"
    );
    assert_eq!(
        text(&check(&health, &format!("account:{ALPHA}")), "status"),
        "ok",
        "while the account nobody locked is unaffected"
    );

    let accounts = health["accounts"].as_array().expect("accounts").clone();
    let beta_entry = accounts
        .iter()
        .find(|account| account["name"] == json!(BETA))
        .expect("beta is listed");
    assert_eq!(
        text(beta_entry, "runtime"),
        "blocked",
        "and the entry agrees with the check: {beta_entry}"
    );
    assert_eq!(
        text(beta_entry, "watcher"),
        "stopped",
        "a blocked runtime watches nothing: {beta_entry}"
    );

    daemon.stop();
    drop(held);
}

/// An account with no store at all never came up, and that is a failure.
#[test]
fn an_account_whose_runtime_never_came_up_is_a_failure() {
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    seed(tmp.path(), CONFIG);
    fs::write(
        tmp.path().join("config.toml"),
        format!("{CONFIG}\n[[accounts]]\nname = \"gamma\"\ndefault_from = \"gamma@example.com\"\n"),
    )
    .expect("write config.toml");
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());

    let health = block_on(async {
        let mut conn = client(tmp.path()).await;
        call(&mut conn, "diagnostic.health", json!({})).await
    });

    let gamma = check(&health, "account:gamma");
    assert_eq!(
        text(&gamma, "status"),
        "fail",
        "an account with no local store has no runtime at all: {gamma}"
    );
    assert!(
        text(&gamma, "detail").starts_with("no runtime at all: "),
        "{gamma}"
    );
    assert_eq!(
        text(&check(&health, "store_open"), "status"),
        "warn",
        "one store of three that would not open is a warning about the set"
    );
    daemon.stop();
}

/// An account whose password the server refuses is not `serving`: its store
/// is open, but no mail moves until the user sets a password the server takes,
/// so its check says the login is rejected and names the command that fixes
/// it, the way the calendar's re-login prompt does (PERSO-296).
#[test]
fn an_account_whose_login_the_server_rejects_says_so() {
    use mailypoppins::secrets::{EncryptedFileBackend, SecretsBackend};
    use support::fake_imap::RejectingImapServer;

    let server = RejectingImapServer::start();
    let config = format!(
        "[[accounts]]\nname = \"{ALPHA}\"\ndefault_from = \"alpha@example.com\"\n\n\
         [accounts.imap]\nhost = \"127.0.0.1\"\nport = {}\n\
         username = \"alpha@example.com\"\naccept_invalid_certs = true\n",
        server.port()
    );
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    seed(tmp.path(), &config);
    // A host with no readable machine ID cannot hold a secret, which is a
    // reason to skip the row rather than fail it (`sync_fixture::seed_secrets`).
    let Ok(secrets) = EncryptedFileBackend::open(tmp.path().join("secrets.enc")) else {
        return;
    };
    secrets
        .set(
            &format!("imap-password-{ALPHA}"),
            "a-password-the-server-refuses",
        )
        .expect("the sandbox's secrets file takes the password");
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());

    // The scheduler's startup sync, ten seconds in, is the one every daemon
    // start runs; the watcher has been refused by then already.
    let deadline = Instant::now() + DEADLINE;
    let (health, entry) = loop {
        let health = block_on(async {
            let mut conn = client(tmp.path()).await;
            call(&mut conn, "diagnostic.health", json!({})).await
        });
        let entry = health["accounts"]
            .as_array()
            .and_then(|accounts| accounts.iter().find(|a| a["name"] == json!(ALPHA)))
            .cloned()
            .unwrap_or_else(|| panic!("alpha is listed: {health}"));
        if !entry["last_sync"]["finished_at"].is_null() {
            break (health, entry);
        }
        assert!(
            Instant::now() < deadline,
            "the startup sync did not finish within {DEADLINE:?}: {health}"
        );
        std::thread::sleep(Duration::from_millis(250));
    };
    assert!(
        server.logins() > 0,
        "the daemon reached the server's login, so the refusal is the server's"
    );

    let alpha = check(&health, &format!("account:{ALPHA}"));
    assert_ne!(
        text(&alpha, "status"),
        "ok",
        "an account the server will not let in is not serving: {alpha}"
    );
    let detail = text(&alpha, "detail");
    assert!(
        detail.contains("rejected") && detail.contains("mp config set-password"),
        "the check says the login is rejected and how to set the password: {alpha}"
    );
    assert_eq!(
        entry["last_sync"]["outcome"],
        json!("failed"),
        "and a sync the server would not let in did not succeed: {entry}"
    );

    // And it stops asking. The watcher and the startup tick may each have
    // dialled before either recorded the refusal, and nothing dials after.
    let settled = server.logins();
    assert!(
        settled <= 2,
        "one login per path that raced the first refusal, no retries: {settled}"
    );
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        server.logins(),
        settled,
        "no path asks the server again with the password it refused"
    );
    daemon.stop();
}

// ---------------------------------------------------------------------------
// Refused logins (PERSO-296)
// ---------------------------------------------------------------------------

/// A daemon serving one account, alpha, whose IMAP server is the fake,
/// started with the password `password` in the sandbox's secrets file.
///
/// `None` when the host cannot hold a secret (no readable machine ID), which
/// is a reason to skip the row rather than fail it.
fn refused_login_daemon(
    server: &support::fake_imap::RejectingImapServer,
    password: &str,
) -> Option<(TempDir, DaemonFixture)> {
    use mailypoppins::secrets::{EncryptedFileBackend, SecretsBackend};

    let config = format!(
        "[[accounts]]\nname = \"{ALPHA}\"\ndefault_from = \"alpha@example.com\"\n\n\
         [accounts.imap]\nhost = \"127.0.0.1\"\nport = {}\n\
         username = \"alpha@example.com\"\naccept_invalid_certs = true\n",
        server.port()
    );
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    seed(tmp.path(), &config);
    let secrets = EncryptedFileBackend::open(tmp.path().join("secrets.enc")).ok()?;
    secrets
        .set(&format!("imap-password-{ALPHA}"), password)
        .expect("the sandbox's secrets file takes the password");
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());
    Some((tmp, daemon))
}

/// Wait for alpha's first tick to land, and answer its outcome.
fn first_sync_outcome(root: &Path) -> Value {
    let deadline = Instant::now() + DEADLINE;
    loop {
        let health = block_on(async {
            let mut conn = client(root).await;
            call(&mut conn, "diagnostic.health", json!({})).await
        });
        let entry = health["accounts"]
            .as_array()
            .and_then(|accounts| accounts.iter().find(|a| a["name"] == json!(ALPHA)))
            .cloned()
            .unwrap_or_else(|| panic!("alpha is listed: {health}"));
        if !entry["last_sync"]["finished_at"].is_null() {
            return entry["last_sync"]["outcome"].clone();
        }
        assert!(
            Instant::now() < deadline,
            "the startup sync did not finish within {DEADLINE:?}: {health}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Start `method` and answer its terminal `operation.status` object, settled
/// either way.
async fn settle(conn: &mut Connection, method: &str, params: Value) -> Value {
    let started = call(conn, method, params).await;
    let id = started["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{method} answers with an operation_id: {started}"))
        .to_string();
    let start = Instant::now();
    loop {
        let status = call(conn, "operation.status", json!({"operation_id": &id})).await;
        if matches!(
            status["state"].as_str(),
            Some("succeeded" | "failed" | "cancelled")
        ) {
            return status;
        }
        assert!(
            start.elapsed() < DEADLINE,
            "{method} did not settle within {DEADLINE:?}: {status}"
        );
        tokio::time::sleep(TICK).await;
    }
}

/// The account check of alpha, as a health report has it now.
fn alpha_check(root: &Path) -> Value {
    let health = block_on(async {
        let mut conn = client(root).await;
        call(&mut conn, "diagnostic.health", json!({})).await
    });
    check(&health, &format!("account:{ALPHA}"))
}

/// The case PERSO-296 was reported for: the password changed while the
/// daemon ran. The runtime has listed the server, so its quick ticks skip
/// the listing, and the only logins left are the per-mailbox fetches, which
/// were logged and skipped one by one: the tick recorded `ok` and the health
/// check said `serving`. The quick tick now ends on the refusal, as its
/// error, and the check says the login is rejected.
#[test]
fn a_quick_tick_after_a_good_listing_fails_on_a_refused_login() {
    use support::fake_imap::{LoginPolicy, RejectingImapServer};

    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    let Some((tmp, daemon)) = refused_login_daemon(&server, "the-password-of-yesterday") else {
        return;
    };
    assert_eq!(
        first_sync_outcome(tmp.path()),
        json!("ok"),
        "the startup tick lists the server and syncs while the password is good"
    );
    assert_eq!(text(&alpha_check(tmp.path()), "status"), "ok");

    // The password changes on the server's side, which drops the sessions
    // logged in with the old one.
    server.set_policy(LoginPolicy::Reject);
    server.drop_sessions();
    let before = server.logins();

    // A pooled session the server dropped fails its mailbox rather than its
    // login, so the first quick ticks may still find one; within a few, a
    // tick has to log in again.
    let failed = block_on(async {
        let mut conn = client(tmp.path()).await;
        for _ in 0..10 {
            let status = settle(&mut conn, "sync.quick", json!({"account": ALPHA})).await;
            if status["state"] == json!("failed") {
                return status;
            }
        }
        panic!("no quick tick failed on the refused login");
    });
    let error = failed.to_string();
    assert!(
        error.contains("LOGIN failed."),
        "the tick's error is the server's refusal: {failed}"
    );
    let alpha = alpha_check(tmp.path());
    assert_eq!(text(&alpha, "status"), "warn", "{alpha}");
    assert_eq!(
        text(&alpha, "detail"),
        mp_core::mp_command::login_rejected_detail(
            ALPHA,
            mp_protocol::account::RejectedLogin::Imap,
            true,
            None
        ),
        "in the sentence the TUI and the desktop app show, without a kind: the \
         account has no SMTP password of its own, so one password serves both (PERSO-297)"
    );
    let credentials = block_on(async {
        let mut conn = client(tmp.path()).await;
        call(&mut conn, "account.credentials", json!({"account": ALPHA})).await
    });
    assert_eq!(
        credentials["accounts"][0]["rejected_logins"],
        json!(["imap"]),
        "{credentials}"
    );
    assert_eq!(
        credentials["accounts"][0]["shared_password"],
        json!(true),
        "{credentials}"
    );

    let settled = server.logins();
    assert!(
        settled > before,
        "the refusal is the server's answer to a login after the change"
    );
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(server.logins(), settled, "and nothing asks again");
    daemon.stop();
}

/// The two ways the user asks the server again before the hour is out: a
/// password stored through `config.set_password`, even the very password the
/// server refused (the account may have been fixed on the server's side),
/// and a sync the user starts. Each leads to one login; the paths the daemon
/// runs on its own, here `mailbox.list_server`, stay held in between.
#[test]
fn a_stored_password_and_a_started_sync_each_ask_the_server_once() {
    use support::fake_imap::RejectingImapServer;

    const PASSWORD: &str = "a-password-the-server-refuses";
    let server = RejectingImapServer::start();
    let Some((tmp, daemon)) = refused_login_daemon(&server, PASSWORD) else {
        return;
    };
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));

    block_on(async {
        let mut conn = client(tmp.path()).await;
        let list = json!({"account": ALPHA});
        let refused = server.logins();
        assert!(refused > 0, "the daemon reached the server's login");
        call_err(&mut conn, "mailbox.list_server", list.clone()).await;
        assert_eq!(server.logins(), refused, "a held login does not dial");

        call(
            &mut conn,
            "config.set_password",
            json!({"account": ALPHA, "kind": "imap", "value": PASSWORD}),
        )
        .await;
        call_err(&mut conn, "mailbox.list_server", list.clone()).await;
        assert_eq!(
            server.logins(),
            refused + 1,
            "the stored password is asked once"
        );
        call_err(&mut conn, "mailbox.list_server", list.clone()).await;
        assert_eq!(server.logins(), refused + 1, "and held again once refused");

        let status = settle(&mut conn, "sync.quick", json!({"account": ALPHA})).await;
        assert_eq!(status["state"], json!("failed"), "{status}");
        assert_eq!(
            server.logins(),
            refused + 2,
            "the started sync asked once, and its tick stopped at the refusal"
        );
        call_err(&mut conn, "mailbox.list_server", list).await;
        assert_eq!(server.logins(), refused + 2, "and held again once refused");
    });
    daemon.stop();
}

/// A restart keeps the refusal (PERSO-309): the daemon that starts next over
/// the data directory reads it from `login-holds.json`, which holds nothing
/// of the password, reports the login as rejected before any dial, and runs
/// its watcher and its startup sync without a login, where each start used
/// to send the refused password again. A sync the user starts asks once, as
/// it does in the daemon that met the refusal.
#[test]
fn a_restarted_daemon_does_not_send_the_refused_password_again() {
    use support::fake_imap::RejectingImapServer;

    const PASSWORD: &str = "a-password-the-server-refuses";
    let server = RejectingImapServer::start();
    let Some((tmp, daemon)) = refused_login_daemon(&server, PASSWORD) else {
        return;
    };
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    let refused = server.logins();
    assert!(refused > 0, "the daemon reached the server's login");
    daemon.stop();

    let kept = fs::read_to_string(tmp.path().join("login-holds.json"))
        .expect("the refusal is kept in the data directory");
    assert!(kept.contains("alpha@example.com"), "{kept}");
    assert!(!kept.contains(PASSWORD), "{kept}");

    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());
    let alpha = alpha_check(tmp.path());
    assert!(
        text(&alpha, "detail").contains("rejected"),
        "the next daemon reports the refusal from its list: {alpha}"
    );
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    assert_eq!(
        server.logins(),
        refused,
        "the next daemon holds the password the server refused the one before"
    );

    block_on(async {
        let mut conn = client(tmp.path()).await;
        let status = settle(&mut conn, "sync.quick", json!({"account": ALPHA})).await;
        assert_eq!(status["state"], json!("failed"), "{status}");
        assert_eq!(server.logins(), refused + 1, "the started sync asks once");
    });
    daemon.stop();
}

/// The daemon that starts next reads the kept refusals before any of its
/// runtimes dials. Reading the file takes far less than a connect and a
/// login, so a start that read it only after its runtimes were up would
/// send no refused password here either; the hook makes the read slow, and
/// such a start would then log in while it waits (PERSO-309).
#[test]
fn a_restarted_daemon_reads_its_kept_refusals_before_its_first_login() {
    use mailypoppins::daemon::lifecycle::FAKE_GATE_DELAY_ENV;
    use support::fake_imap::RejectingImapServer;

    let server = RejectingImapServer::start();
    let Some((tmp, daemon)) = refused_login_daemon(&server, "a-password-the-server-refuses") else {
        return;
    };
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    daemon.stop();
    let refused = settled_logins(&server);
    assert!(refused > 0, "the daemon reached the server's login");

    let daemon = DaemonFixture::start_with(tmp.path(), None, &[(FAKE_GATE_DELAY_ENV, "2000")]);
    wait_settled(tmp.path());
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    assert_eq!(
        settled_logins(&server),
        refused,
        "the next daemon read what was refused before it dialled"
    );
    daemon.stop();
}

/// What `login-holds.json` keeps of a refused password is keyed by a random
/// key the secrets backend holds (PERSO-309): two installations on one
/// machine, under one user, keep two values for one user name and password,
/// so the machine's ID, the user and the file together test no guess, and
/// the value is the HMAC of the password under the key the installation's
/// secrets file holds, which is what reading the password itself takes.
#[test]
fn a_kept_refusal_is_keyed_by_a_key_the_secrets_backend_holds() {
    use base64::Engine;
    use hmac::Mac;
    use mailypoppins::secrets::{EncryptedFileBackend, SecretsBackend};
    use support::fake_imap::RejectingImapServer;

    const PASSWORD: &str = "a-password-the-server-refuses";
    let base64 = base64::engine::general_purpose::STANDARD;
    let server = RejectingImapServer::start();
    let Some((one, daemon_one)) = refused_login_daemon(&server, PASSWORD) else {
        return;
    };
    let (two, daemon_two) =
        refused_login_daemon(&server, PASSWORD).expect("the host held the first secret");
    let mut kept = Vec::new();
    for (tmp, daemon) in [(&one, daemon_one), (&two, daemon_two)] {
        assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
        daemon.stop();
        let file = fs::read_to_string(tmp.path().join("login-holds.json"))
            .expect("the refusal is kept in the data directory");
        let file: Value = serde_json::from_str(&file).expect("the file is JSON");
        let secret = file["rows"][0]["secret"]
            .as_str()
            .unwrap_or_else(|| panic!("the row keeps a hash: {file}"))
            .to_string();
        kept.push((secret, file["key_check"].clone()));
    }
    assert_ne!(
        kept[0], kept[1],
        "one password in two installations on one machine is two values"
    );

    for (tmp, (secret, _)) in [(&one, &kept[0]), (&two, &kept[1])] {
        let secrets = EncryptedFileBackend::open(tmp.path().join("secrets.enc"))
            .expect("the sandbox's secrets file opens");
        let key = secrets
            .get("login-gate-key")
            .expect("the key is in the secrets backend");
        let key = base64.decode(key).expect("the key is base64");
        assert_eq!(key.len(), 32);
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(&key).expect("any key length");
        mac.update(PASSWORD.as_bytes());
        assert_eq!(
            &base64.encode(mac.finalize().into_bytes()),
            secret,
            "the kept value is the password's HMAC under that key"
        );
    }
}

/// A daemon that started with no configuration opened no secrets backend,
/// which holds the key of `login-holds.json`: the reload that brings its
/// first configuration opens one, and the refusals met from then on are
/// kept as they are by a daemon that started with it (PERSO-309).
#[test]
fn a_daemon_configured_after_its_start_keeps_its_refusals() {
    use mailypoppins::secrets::{EncryptedFileBackend, SecretsBackend};
    use support::fake_imap::RejectingImapServer;

    let server = RejectingImapServer::start();
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    let config = format!(
        "[[accounts]]\nname = \"{ALPHA}\"\ndefault_from = \"alpha@example.com\"\n\n\
         [accounts.imap]\nhost = \"127.0.0.1\"\nport = {}\n\
         username = \"alpha@example.com\"\naccept_invalid_certs = true\n",
        server.port()
    );
    seed(tmp.path(), &config);
    let Ok(secrets) = EncryptedFileBackend::open(tmp.path().join("secrets.enc")) else {
        daemon.stop();
        return;
    };
    secrets
        .set(
            &format!("imap-password-{ALPHA}"),
            "a-password-the-server-refuses",
        )
        .expect("the sandbox's secrets file takes the password");
    block_on(async {
        let mut conn = client(tmp.path()).await;
        call(&mut conn, "config.reload", json!({})).await;
    });
    wait_settled(tmp.path());
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    assert!(server.logins() > 0, "the daemon reached the server's login");
    daemon.stop();

    let kept = fs::read_to_string(tmp.path().join("login-holds.json"))
        .expect("the refusal is kept in the data directory");
    assert!(kept.contains("alpha@example.com"), "{kept}");
}

/// The same daemon after a `config.reset_secrets` that went through while
/// it had no configuration: that reset opened no secrets backend and kept
/// no list, a password sent next has no account to be stored for, and the
/// reload that brings the first configuration opens the backend and keeps
/// the refusals with their key, as if there had been no reset (PERSO-309).
#[test]
fn a_daemon_configured_after_a_reset_keeps_its_refusals() {
    use mailypoppins::secrets::{EncryptedFileBackend, SecretsBackend};
    use support::fake_imap::RejectingImapServer;

    let server = RejectingImapServer::start();
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    let error = block_on(async {
        let mut conn = client(tmp.path()).await;
        call(&mut conn, "config.reset_secrets", json!({})).await;
        call_err(
            &mut conn,
            "config.set_password",
            json!({"account": ALPHA, "kind": "imap", "value": "a-password"}),
        )
        .await
    });
    assert!(
        error.message.contains("no account named"),
        "a daemon with no configuration stores no password: {error:?}"
    );
    assert!(
        !tmp.path().join("secrets.enc").exists(),
        "and has written no secrets file"
    );

    let config = format!(
        "[[accounts]]\nname = \"{ALPHA}\"\ndefault_from = \"alpha@example.com\"\n\n\
         [accounts.imap]\nhost = \"127.0.0.1\"\nport = {}\n\
         username = \"alpha@example.com\"\naccept_invalid_certs = true\n",
        server.port()
    );
    seed(tmp.path(), &config);
    let Ok(secrets) = EncryptedFileBackend::open(tmp.path().join("secrets.enc")) else {
        daemon.stop();
        return;
    };
    secrets
        .set(
            &format!("imap-password-{ALPHA}"),
            "a-password-the-server-refuses",
        )
        .expect("the sandbox's secrets file takes the password");
    block_on(async {
        let mut conn = client(tmp.path()).await;
        call(&mut conn, "config.reload", json!({})).await;
    });
    wait_settled(tmp.path());
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    assert!(server.logins() > 0, "the daemon reached the server's login");
    daemon.stop();

    let kept = fs::read_to_string(tmp.path().join("login-holds.json"))
        .expect("the refusal is kept in the data directory");
    assert!(kept.contains("alpha@example.com"), "{kept}");
    let secrets = EncryptedFileBackend::open(tmp.path().join("secrets.enc"))
        .expect("the sandbox's secrets file opens");
    assert!(
        secrets.get("login-gate-key").is_ok(),
        "the key of the kept refusals is in the backend the reload opened"
    );
}

/// The server's count of logins once it has stopped moving: the last login
/// of a daemon that stopped may reach the fake's count a moment after it.
fn settled_logins(server: &support::fake_imap::RejectingImapServer) -> usize {
    loop {
        let before = server.logins();
        std::thread::sleep(Duration::from_millis(500));
        if server.logins() == before {
            return before;
        }
    }
}

/// `config.reset_secrets` in a running daemon removes the secrets file, and
/// with it the key `login-holds.json` is hashed under (PERSO-309). A
/// password stored after it and refused is kept all the same in a way the
/// daemon that starts next reads: that one runs its watcher and its startup
/// sync without a login, where it found a list written under a key nobody
/// held any more and sent the refused password again. With `foreign` the
/// daemon started over a secrets file it cannot decrypt, the case the reset
/// exists for, and keeps its list from the reset on.
fn a_refusal_after_a_reset_is_held_by_the_next_daemon(foreign: bool) {
    use mailypoppins::secrets::EncryptedFileBackend;
    use support::fake_imap::RejectingImapServer;

    const BEFORE: &str = "a-password-the-server-refuses";
    const AFTER: &str = "the-password-stored-after-the-reset";
    let server = RejectingImapServer::start();
    let (tmp, daemon) = if foreign {
        let config = format!(
            "[[accounts]]\nname = \"{ALPHA}\"\ndefault_from = \"alpha@example.com\"\n\n\
             [accounts.imap]\nhost = \"127.0.0.1\"\nport = {}\n\
             username = \"alpha@example.com\"\naccept_invalid_certs = true\n",
            server.port()
        );
        let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
        seed(tmp.path(), &config);
        // A host with no readable machine ID holds no secret at all.
        if EncryptedFileBackend::open(tmp.path().join("probe.enc")).is_err() {
            return;
        }
        // The header of a version-1 file, a zero nonce and a ciphertext no
        // key of this machine authenticates.
        let mut file = b"MPSEC\x01".to_vec();
        file.extend([0u8; 12]);
        file.extend([0x5au8; 48]);
        fs::write(tmp.path().join("secrets.enc"), file).expect("a foreign secrets file");
        let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
        wait_settled(tmp.path());
        (tmp, daemon)
    } else {
        let Some(started) = refused_login_daemon(&server, BEFORE) else {
            return;
        };
        started
    };
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));

    block_on(async {
        let mut conn = client(tmp.path()).await;
        call(&mut conn, "config.reset_secrets", json!({})).await;
        call(
            &mut conn,
            "config.set_password",
            json!({"account": ALPHA, "kind": "imap", "value": AFTER}),
        )
        .await;
        let list = json!({"account": ALPHA});
        call_err(&mut conn, "mailbox.list_server", list.clone()).await;
        assert!(
            server.passwords().iter().any(|password| password == AFTER),
            "the server was asked with the password stored after the reset"
        );
        let refused = server.logins();
        call_err(&mut conn, "mailbox.list_server", list).await;
        assert_eq!(server.logins(), refused, "which the daemon holds from then");
    });
    daemon.stop();
    let refused = settled_logins(&server);

    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    assert_eq!(
        settled_logins(&server),
        refused,
        "the next daemon holds the password refused after the reset"
    );
    daemon.stop();
}

#[test]
fn a_refusal_after_a_reset_of_the_secrets_is_held_by_the_next_daemon() {
    a_refusal_after_a_reset_is_held_by_the_next_daemon(false);
}

#[test]
fn a_refusal_after_a_reset_of_an_undecryptable_secrets_file_is_held_by_the_next_daemon() {
    a_refusal_after_a_reset_is_held_by_the_next_daemon(true);
}

/// A refusal kept before `config.reset_secrets` stays kept: the reset
/// changes nothing about what the server refused, so the daemon puts the
/// key back for the rows it holds, and the same password stored again is
/// held by the daemon that starts next for what is left of its hold, where
/// the reset left the file under a key nobody held any more.
#[test]
fn a_refusal_kept_before_a_reset_of_the_secrets_is_held_by_the_next_daemon() {
    use mailypoppins::secrets::{EncryptedFileBackend, SecretsBackend};
    use support::fake_imap::RejectingImapServer;

    const PASSWORD: &str = "a-password-the-server-refuses";
    let server = RejectingImapServer::start();
    let Some((tmp, daemon)) = refused_login_daemon(&server, PASSWORD) else {
        return;
    };
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    block_on(async {
        let mut conn = client(tmp.path()).await;
        call(&mut conn, "config.reset_secrets", json!({})).await;
    });
    daemon.stop();
    let refused = settled_logins(&server);
    assert!(refused > 0, "the daemon reached the server's login");

    // The password the reset removed is stored again while no daemon runs.
    let secrets = EncryptedFileBackend::open(tmp.path().join("secrets.enc"))
        .expect("the sandbox's secrets file opens");
    assert!(
        secrets.get(&format!("imap-password-{ALPHA}")).is_err(),
        "the reset removed the password"
    );
    secrets
        .set(&format!("imap-password-{ALPHA}"), PASSWORD)
        .expect("the sandbox's secrets file takes the password");

    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    assert_eq!(
        settled_logins(&server),
        refused,
        "the next daemon holds the password refused before the reset"
    );
    daemon.stop();
}

/// The reset of an undecryptable secrets file keeps the list whatever
/// dialled before it. A Graph account asks the gate at its first tick, token
/// cache or none, so the daemon hashed under a key of its own before any
/// secrets backend was open; the reset takes that key for the list's, where
/// it left the list in memory and the daemon that starts next sent the
/// refused password again (PERSO-309).
#[test]
fn a_refusal_after_a_reset_is_held_by_the_next_daemon_of_a_graph_account_too() {
    use mailypoppins::secrets::EncryptedFileBackend;
    use support::fake_imap::RejectingImapServer;

    const AFTER: &str = "the-password-stored-after-the-reset";
    let server = RejectingImapServer::start();
    let config = format!(
        "[[accounts]]\nname = \"{ALPHA}\"\ndefault_from = \"alpha@example.com\"\n\n\
         [accounts.imap]\nhost = \"127.0.0.1\"\nport = {}\n\
         username = \"alpha@example.com\"\naccept_invalid_certs = true\n\n\
         [[accounts]]\nname = \"{BETA}\"\ndefault_from = \"beta@example.com\"\n\
         auth_method = \"graph\"\n\n\
         [accounts.oauth2]\nclient_id = \"cid\"\ntenant_id = \"common\"\n",
        server.port()
    );
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    seed(tmp.path(), &config);
    // A host with no readable machine ID holds no secret at all.
    if EncryptedFileBackend::open(tmp.path().join("probe.enc")).is_err() {
        return;
    }
    // The header of a version-1 file, a zero nonce and a ciphertext no key
    // of this machine authenticates.
    let mut file = b"MPSEC\x01".to_vec();
    file.extend([0u8; 12]);
    file.extend([0x5au8; 48]);
    fs::write(tmp.path().join("secrets.enc"), file).expect("a foreign secrets file");
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    // The Graph account's first tick has asked the gate by the time it ends.
    let deadline = Instant::now() + DEADLINE;
    loop {
        let health = block_on(async {
            let mut conn = client(tmp.path()).await;
            call(&mut conn, "diagnostic.health", json!({})).await
        });
        let ticked = health["accounts"].as_array().is_some_and(|accounts| {
            accounts.iter().any(|account| {
                account["name"] == json!(BETA) && !account["last_sync"]["finished_at"].is_null()
            })
        });
        if ticked {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the Graph account's first sync did not finish within {DEADLINE:?}: {health}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }

    block_on(async {
        let mut conn = client(tmp.path()).await;
        call(&mut conn, "config.reset_secrets", json!({})).await;
        call(
            &mut conn,
            "config.set_password",
            json!({"account": ALPHA, "kind": "imap", "value": AFTER}),
        )
        .await;
        let list = json!({"account": ALPHA});
        call_err(&mut conn, "mailbox.list_server", list.clone()).await;
        assert!(
            server.passwords().iter().any(|password| password == AFTER),
            "the server was asked with the password stored after the reset"
        );
        let refused = server.logins();
        call_err(&mut conn, "mailbox.list_server", list).await;
        assert_eq!(server.logins(), refused, "which the daemon holds from then");
    });
    daemon.stop();
    let refused = settled_logins(&server);

    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    assert_eq!(
        settled_logins(&server),
        refused,
        "the next daemon holds the password refused after the reset"
    );
    daemon.stop();
}

/// A reset that fails half way has removed the secrets file all the same,
/// and with it the key `login-holds.json` is hashed under: the daemon puts
/// the key back whatever the reset answered, so the refusal it holds is
/// still read by the daemon that starts next, where a reset that could not
/// remove a token cache left the list under a key nobody held (PERSO-309).
#[test]
fn a_reset_that_fails_after_removing_the_secrets_file_keeps_the_refusals() {
    use mailypoppins::secrets::{EncryptedFileBackend, SecretsBackend};
    use std::os::unix::fs::PermissionsExt;
    use support::fake_imap::RejectingImapServer;

    const PASSWORD: &str = "a-password-the-server-refuses";
    let server = RejectingImapServer::start();
    let Some((tmp, daemon)) = refused_login_daemon(&server, PASSWORD) else {
        return;
    };
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));

    // A token cache in a directory that lets nothing be removed.
    let tokens = tmp.path().join("tokens");
    fs::create_dir_all(&tokens).expect("the token directory");
    fs::write(tokens.join("someone.enc"), b"a token cache").expect("a token cache");
    let mode = |mode| fs::set_permissions(&tokens, fs::Permissions::from_mode(mode));
    mode(0o555).expect("a token directory nothing is removed from");
    if fs::write(tokens.join("probe"), b"").is_ok() {
        // A user the mode does not stop (root) cannot make the reset fail.
        mode(0o755).expect("the token directory as it was");
        daemon.stop();
        return;
    }
    let error = block_on(async {
        let mut conn = client(tmp.path()).await;
        call_err(&mut conn, "config.reset_secrets", json!({})).await
    });
    mode(0o755).expect("the token directory as it was");
    assert!(
        error.message.contains("someone.enc"),
        "the reset answers the file it could not remove: {error:?}"
    );
    daemon.stop();
    let refused = settled_logins(&server);
    assert!(refused > 0, "the daemon reached the server's login");

    // The password the reset removed is stored again while no daemon runs.
    let secrets = EncryptedFileBackend::open(tmp.path().join("secrets.enc"))
        .expect("the sandbox's secrets file opens");
    assert!(
        secrets.get(&format!("imap-password-{ALPHA}")).is_err(),
        "the reset removed the password"
    );
    secrets
        .set(&format!("imap-password-{ALPHA}"), PASSWORD)
        .expect("the sandbox's secrets file takes the password");

    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    assert_eq!(
        settled_logins(&server),
        refused,
        "the next daemon holds the password refused before the reset that failed"
    );
    daemon.stop();
}

/// The reset of an undecryptable secrets file that fails half way has
/// removed that file, so a secrets backend can open from then on, and the
/// daemon opens it and keeps its list as after a reset that went through: a
/// password stored next and refused is held by the daemon that starts next,
/// where the failed reset left the backend closed to the gate and the list
/// in memory (PERSO-309).
#[test]
fn a_failed_reset_of_an_undecryptable_secrets_file_keeps_the_refusals_after_it() {
    use mailypoppins::secrets::EncryptedFileBackend;
    use std::os::unix::fs::PermissionsExt;
    use support::fake_imap::RejectingImapServer;

    const AFTER: &str = "the-password-stored-after-the-reset";
    let server = RejectingImapServer::start();
    let config = format!(
        "[[accounts]]\nname = \"{ALPHA}\"\ndefault_from = \"alpha@example.com\"\n\n\
         [accounts.imap]\nhost = \"127.0.0.1\"\nport = {}\n\
         username = \"alpha@example.com\"\naccept_invalid_certs = true\n",
        server.port()
    );
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    seed(tmp.path(), &config);
    // A host with no readable machine ID holds no secret at all.
    if EncryptedFileBackend::open(tmp.path().join("probe.enc")).is_err() {
        return;
    }
    // The header of a version-1 file, a zero nonce and a ciphertext no key
    // of this machine authenticates.
    let mut file = b"MPSEC\x01".to_vec();
    file.extend([0u8; 12]);
    file.extend([0x5au8; 48]);
    fs::write(tmp.path().join("secrets.enc"), file).expect("a foreign secrets file");
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));

    // A token cache in a directory that lets nothing be removed.
    let tokens = tmp.path().join("tokens");
    fs::create_dir_all(&tokens).expect("the token directory");
    fs::write(tokens.join("someone.enc"), b"a token cache").expect("a token cache");
    let mode = |mode| fs::set_permissions(&tokens, fs::Permissions::from_mode(mode));
    mode(0o555).expect("a token directory nothing is removed from");
    if fs::write(tokens.join("probe"), b"").is_ok() {
        // A user the mode does not stop (root) cannot make the reset fail.
        mode(0o755).expect("the token directory as it was");
        daemon.stop();
        return;
    }
    block_on(async {
        let mut conn = client(tmp.path()).await;
        let error = call_err(&mut conn, "config.reset_secrets", json!({})).await;
        mode(0o755).expect("the token directory as it was");
        assert!(
            error.message.contains("someone.enc"),
            "the reset answers the file it could not remove: {error:?}"
        );
        assert!(
            !tmp.path().join("secrets.enc").exists(),
            "and has removed the secrets file"
        );
        call(
            &mut conn,
            "config.set_password",
            json!({"account": ALPHA, "kind": "imap", "value": AFTER}),
        )
        .await;
        let list = json!({"account": ALPHA});
        call_err(&mut conn, "mailbox.list_server", list.clone()).await;
        assert!(
            server.passwords().iter().any(|password| password == AFTER),
            "the server was asked with the password stored after the reset"
        );
        let refused = server.logins();
        call_err(&mut conn, "mailbox.list_server", list).await;
        assert_eq!(server.logins(), refused, "which the daemon holds from then");
    });
    daemon.stop();
    let refused = settled_logins(&server);

    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    assert_eq!(
        settled_logins(&server),
        refused,
        "the next daemon holds the password refused after the reset that failed"
    );
    daemon.stop();
}

/// Whether the daemon over `root` still takes a configuration that names the
/// keyring backend: it does until it has opened another one, the backend
/// being the first one opened for the life of the process. `config.validate`
/// opens none.
fn takes_the_keyring_backend(root: &Path) -> Value {
    block_on(async {
        let mut conn = client(root).await;
        call(
            &mut conn,
            "config.validate",
            json!({"toml": "secrets_backend = \"keyring\"\n"}),
        )
        .await
    })
}

/// A daemon with no configuration, or one that does not load, has chosen no
/// secrets backend, so that the first configuration it loads chooses
/// (`open_secrets_backend`). A reset there chooses none either when it is
/// refused for its parameters or fails on a file it cannot remove, where
/// the reset's error path opened the encrypted file and the daemon then
/// refused a configuration naming the keyring until a restart (PERSO-309).
/// `config` is the `config.toml` the daemon starts over, `None` for no file.
fn a_reset_that_does_not_go_through_chooses_no_secrets_backend(config: Option<&str>) {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    if let Some(config) = config {
        fs::write(tmp.path().join("config.toml"), config).expect("write config.toml");
    }
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    assert_eq!(takes_the_keyring_backend(tmp.path()), json!({"ok": true}));

    let error = block_on(async {
        let mut conn = client(tmp.path()).await;
        call_err(&mut conn, "config.reset_secrets", json!({"bogus": 1})).await
    });
    assert_eq!(error.code, INVALID_PARAMS, "{error:?}");
    assert_eq!(
        takes_the_keyring_backend(tmp.path()),
        json!({"ok": true}),
        "a reset refused for its parameters opened no backend"
    );

    // A token cache in a directory that lets nothing be removed.
    let tokens = tmp.path().join("tokens");
    fs::create_dir_all(&tokens).expect("the token directory");
    fs::write(tokens.join("someone.enc"), b"a token cache").expect("a token cache");
    let mode = |mode| fs::set_permissions(&tokens, fs::Permissions::from_mode(mode));
    mode(0o555).expect("a token directory nothing is removed from");
    if fs::write(tokens.join("probe"), b"").is_ok() {
        // A user the mode does not stop (root) cannot make the reset fail.
        mode(0o755).expect("the token directory as it was");
        daemon.stop();
        return;
    }
    let error = block_on(async {
        let mut conn = client(tmp.path()).await;
        call_err(&mut conn, "config.reset_secrets", json!({})).await
    });
    mode(0o755).expect("the token directory as it was");
    assert!(
        error.message.contains("someone.enc"),
        "the reset answers the file it could not remove: {error:?}"
    );
    assert_eq!(
        takes_the_keyring_backend(tmp.path()),
        json!({"ok": true}),
        "a reset that failed opened no backend"
    );
    assert!(
        !tmp.path().join("secrets.enc").exists(),
        "and wrote no secrets file"
    );
    daemon.stop();
}

#[test]
fn a_reset_that_does_not_go_through_chooses_no_secrets_backend_with_no_configuration() {
    a_reset_that_does_not_go_through_chooses_no_secrets_backend(None);
}

#[test]
fn a_reset_that_does_not_go_through_chooses_no_secrets_backend_with_an_invalid_configuration() {
    a_reset_that_does_not_go_through_chooses_no_secrets_backend(Some("accounts = [[[\n"));
}

/// A reset that goes through chooses no secrets backend either on a daemon
/// with no configuration, or one that does not load: it removes what is
/// there and leaves the choice to the first configuration the daemon loads,
/// where it opened the encrypted file at its end and the daemon then
/// refused a configuration naming the keyring until a restart (PERSO-309).
/// `config` is the `config.toml` the daemon starts over, `None` for no file.
fn a_reset_that_goes_through_chooses_no_secrets_backend(config: Option<&str>) {
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    if let Some(config) = config {
        fs::write(tmp.path().join("config.toml"), config).expect("write config.toml");
    }
    // What a restore from another machine leaves: a secrets file this one
    // cannot decrypt, and a token cache.
    let secrets = tmp.path().join("secrets.enc");
    fs::write(&secrets, b"of another machine").expect("a foreign secrets file");
    let tokens = tmp.path().join("tokens");
    fs::create_dir_all(&tokens).expect("the token directory");
    let cache = tokens.join("someone.enc");
    fs::write(&cache, b"a token cache").expect("a token cache");
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    assert_eq!(takes_the_keyring_backend(tmp.path()), json!({"ok": true}));

    let answer = block_on(async {
        let mut conn = client(tmp.path()).await;
        call(&mut conn, "config.reset_secrets", json!({})).await
    });
    let removed: Vec<&str> = answer["removed"]
        .as_array()
        .expect("the reset lists what it removed")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(removed.len(), 2, "the secrets file and the cache: {answer}");
    assert!(removed[0].ends_with("secrets.enc"), "{answer}");
    assert!(removed[1].ends_with("someone.enc"), "{answer}");
    assert!(!cache.exists(), "the token cache is gone");
    assert_eq!(
        takes_the_keyring_backend(tmp.path()),
        json!({"ok": true}),
        "a reset that went through opened no backend"
    );
    assert!(!secrets.exists(), "and wrote no secrets file");
    daemon.stop();
}

#[test]
fn a_reset_that_goes_through_chooses_no_secrets_backend_with_no_configuration() {
    a_reset_that_goes_through_chooses_no_secrets_backend(None);
}

#[test]
fn a_reset_that_goes_through_chooses_no_secrets_backend_with_an_invalid_configuration() {
    a_reset_that_goes_through_chooses_no_secrets_backend(Some("accounts = [[[\n"));
}

/// `account.credentials` with no account, which `mp config show` sends,
/// chooses no secrets backend on a daemon with no configuration, or one that
/// does not load: it has no account to read secrets for, where it opened the
/// encrypted file of the default configuration and the daemon then refused a
/// first configuration naming the keyring until a restart (PERSO-365).
/// `config` is the `config.toml` the daemon starts over, `None` for no file.
fn a_credentials_read_chooses_no_secrets_backend(config: Option<&str>) {
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    if let Some(config) = config {
        fs::write(tmp.path().join("config.toml"), config).expect("write config.toml");
    }
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    assert_eq!(takes_the_keyring_backend(tmp.path()), json!({"ok": true}));

    let answer = block_on(async {
        let mut conn = client(tmp.path()).await;
        call(&mut conn, "account.credentials", json!({})).await
    });
    assert_eq!(answer, json!({"accounts": []}), "no account, no credential");
    assert_eq!(
        takes_the_keyring_backend(tmp.path()),
        json!({"ok": true}),
        "a credentials read with no account opened no backend"
    );
    assert!(
        !tmp.path().join("secrets.enc").exists(),
        "and wrote no secrets file"
    );
    daemon.stop();
}

#[test]
fn a_credentials_read_chooses_no_secrets_backend_with_no_configuration() {
    a_credentials_read_chooses_no_secrets_backend(None);
}

#[test]
fn a_credentials_read_chooses_no_secrets_backend_with_an_invalid_configuration() {
    a_credentials_read_chooses_no_secrets_backend(Some("accounts = [[[\n"));
}

/// A reset refused for its parameters does nothing at all: it removes
/// nothing, so the login gate is told nothing, and a daemon that holds a
/// refusal neither writes `login-holds.json` again nor puts its key into a
/// new secrets file, where the refused call did both (PERSO-309).
#[test]
fn a_reset_refused_for_its_parameters_changes_nothing() {
    use std::os::unix::fs::MetadataExt;
    use support::fake_imap::RejectingImapServer;

    let server = RejectingImapServer::start();
    let Some((tmp, daemon)) = refused_login_daemon(&server, "a-password-the-server-refuses") else {
        return;
    };
    assert_eq!(first_sync_outcome(tmp.path()), json!("failed"));
    let holds = tmp.path().join("login-holds.json");
    let inode = || fs::metadata(&holds).expect("the refusal is kept").ino();
    let kept = (inode(), fs::read(&holds).expect("the kept refusal"));
    // With the secrets file gone, a gate that was told of a reset would put
    // its key into a new one.
    let secrets = tmp.path().join("secrets.enc");
    fs::remove_file(&secrets).expect("remove the secrets file by hand");

    let error = block_on(async {
        let mut conn = client(tmp.path()).await;
        call_err(&mut conn, "config.reset_secrets", json!({"bogus": 1})).await
    });
    assert_eq!(error.code, INVALID_PARAMS, "{error:?}");
    assert!(!secrets.exists(), "no secrets file is written");
    assert_eq!(
        (inode(), fs::read(&holds).expect("the kept refusal")),
        kept,
        "and the kept refusals are not written again"
    );
    daemon.stop();
}

/// `diagnostic.health` takes no parameters, and says so rather than ignoring
/// one.
#[test]
fn health_and_log_path_take_no_parameters() {
    let diag = Diag::start();
    block_on(async {
        let mut conn = client(diag.root()).await;
        for method in ["diagnostic.health", "diagnostic.log_path"] {
            let error = call_err(&mut conn, method, json!({"account": ALPHA})).await;
            assert_eq!(
                error.code, INVALID_PARAMS,
                "{method} takes nothing, and a caller that sent something is told so: {error:?}"
            );
        }
    });
    diag.stop();
}

// ===========================================================================
// 3. diagnostic.log_path
// ===========================================================================

/// The surface `INT-02` and `OBS-05` name: one key, the file the daemon
/// writes, which is the file the TUI's `sf` opens.
#[test]
fn log_path_answers_the_file_the_daemon_is_writing() {
    let diag = Diag::start();
    let (answer, health) = block_on(async {
        let mut conn = client(diag.root()).await;
        let answer = call(&mut conn, "diagnostic.log_path", json!({})).await;
        let health = call(&mut conn, "diagnostic.health", json!({})).await;
        (answer, health)
    });

    assert_eq!(keys(&answer), vec!["path".to_string()], "one key");
    let path = PathBuf::from(text(&answer, "path"));
    assert_eq!(
        path,
        log_file(diag.root()),
        "which is `<data_dir>/logs/mailypoppins-<date>.log`"
    );
    assert!(path.is_absolute(), "absolute, because a GUI opens it");
    assert!(path.exists(), "and it is there before anybody asks");
    assert_eq!(
        answer["path"], health["log_path"],
        "the two surfaces name one file"
    );
    diag.stop();
}

// ===========================================================================
// 4. diagnostic.logs
// ===========================================================================

/// The answer's shape, and the parse of one line.
#[test]
fn logs_answers_parsed_lines_of_the_daemons_own_log() {
    let diag = Diag::start();
    let answer = block_on(async {
        let mut conn = client(diag.root()).await;
        call(&mut conn, "diagnostic.logs", json!({})).await
    });

    assert_eq!(
        keys(&answer),
        vec![
            "lines".to_string(),
            "path".to_string(),
            "truncated".to_string()
        ]
    );
    assert_eq!(
        text(&answer, "path"),
        log_file(diag.root()).display().to_string(),
        "the answer names the file it read"
    );
    assert!(
        answer["truncated"].is_boolean(),
        "truncated is a boolean, always: {answer}"
    );

    let lines = answer["lines"]
        .as_array()
        .expect("lines is an array")
        .clone();
    assert!(
        !lines.is_empty(),
        "a daemon that answered this call has already logged its own startup"
    );
    assert!(
        lines.len() <= DEFAULT_LOG_LINES,
        "the default cap is {DEFAULT_LOG_LINES} and this answer carried {}",
        lines.len()
    );

    for line in &lines {
        assert_eq!(keys(line), LOG_LINE_KEYS, "one shape per line");
    }
    let listening = lines
        .iter()
        .find(|line| text(line, "message").contains("listening on"))
        .unwrap_or_else(|| panic!("the daemon logs its bind: {lines:?}"))
        .clone();
    assert_eq!(
        text(&listening, "level"),
        "info",
        "the level is lowercase, the vocabulary the `level` parameter takes"
    );
    assert!(
        chrono::DateTime::parse_from_rfc3339(&text(&listening, "ts")).is_ok(),
        "a timestamp is RFC3339 with an offset, so a bundle read elsewhere does \
         not lie about when something happened: {listening}"
    );
    diag.stop();
}

/// The lines are the *last* ones, in file order, and `lines` bounds them.
///
/// The daemon may still be logging its startup between two calls (an account
/// check's flip, a handshake), so the bounded tail is taken between two whole
/// reads rather than compared with one: it is a run of the later read that
/// starts no earlier than the last three lines of the earlier one.
#[test]
fn logs_answers_the_tail_in_file_order() {
    let diag = Diag::start();
    let (before, few, after) = block_on(async {
        let mut conn = client(diag.root()).await;
        let before = call(&mut conn, "diagnostic.logs", json!({"lines": 500})).await;
        let few = call(&mut conn, "diagnostic.logs", json!({"lines": 3})).await;
        let after = call(&mut conn, "diagnostic.logs", json!({"lines": 500})).await;
        (before, few, after)
    });

    let few_lines = few["lines"].as_array().expect("lines").clone();
    let before_lines = before["lines"].as_array().expect("lines").clone();
    let after_lines = after["lines"].as_array().expect("lines").clone();
    assert_eq!(few_lines.len(), 3, "`lines` is a bound and it is honoured");
    assert!(
        before_lines.len() > few_lines.len(),
        "a larger bound answers more, or the rows below prove nothing"
    );
    assert_eq!(
        before["truncated"],
        json!(false),
        "the whole log fits the larger bound, so it is the whole file"
    );
    let at = after_lines
        .windows(3)
        .rposition(|window| window == &few_lines[..])
        .unwrap_or_else(|| {
            panic!("the three are consecutive lines of the file, in its order: {few_lines:?}")
        });
    assert!(
        at >= before_lines.len() - 3,
        "the three are the last three, not the first three: line {at} of {}, and the \
         log already had {} lines",
        after_lines.len(),
        before_lines.len()
    );
    assert_eq!(
        few["truncated"],
        json!(true),
        "older matching lines were dropped, and the caller is told"
    );
    diag.stop();
}

/// `level` is a minimum, and an unknown one is refused rather than ignored.
#[test]
fn logs_filters_by_a_minimum_level() {
    let diag = Diag::start();
    block_on(async {
        let mut conn = client(diag.root()).await;
        let debug = call(&mut conn, "diagnostic.logs", json!({"lines": 500})).await;
        let warnings = call(
            &mut conn,
            "diagnostic.logs",
            json!({"lines": 500, "level": "warn"}),
        )
        .await;

        let all = debug["lines"].as_array().expect("lines").len();
        let warned = warnings["lines"].as_array().expect("lines").clone();
        assert!(
            warned.len() < all,
            "a startup logs more than warnings: {warned:?}"
        );
        for line in &warned {
            let level = text(line, "level");
            assert!(
                matches!(level.as_str(), "warn" | "error") || line["level"].is_null(),
                "a minimum of warn admits warn, error and the lines that carry no \
                 level at all, and this one is {level:?}: {line}"
            );
        }

        let error = call_err(&mut conn, "diagnostic.logs", json!({"level": "chatty"})).await;
        assert_eq!(
            error.code, INVALID_PARAMS,
            "an unknown level names the five it takes: {error:?}"
        );
    });
    diag.stop();
}

/// `since` drops what happened before it, on the instant rather than on the
/// string.
#[test]
fn logs_filters_by_since() {
    let diag = Diag::start();
    block_on(async {
        let mut conn = client(diag.root()).await;
        let future = chrono::Utc::now() + chrono::Duration::hours(1);
        let empty = call(
            &mut conn,
            "diagnostic.logs",
            json!({"since": future.to_rfc3339()}),
        )
        .await;
        assert_eq!(
            empty["lines"],
            json!([]),
            "nothing was logged an hour from now: {empty}"
        );

        let past = chrono::Utc::now() - chrono::Duration::hours(24);
        let yesterday = call(
            &mut conn,
            "diagnostic.logs",
            json!({"since": past.to_rfc3339()}),
        )
        .await;
        assert!(
            !yesterday["lines"].as_array().expect("lines").is_empty(),
            "and this daemon started inside the last day: {yesterday}"
        );

        let error = call_err(&mut conn, "diagnostic.logs", json!({"since": "yesterday"})).await;
        assert_eq!(
            error.code, INVALID_PARAMS,
            "`since` is RFC3339 and a word is refused: {error:?}"
        );
    });
    diag.stop();
}

/// The cap is a refusal, not a silent clamp: a caller asking for a million
/// lines has misunderstood something, and answering five thousand of them
/// without a word hides it.
#[test]
fn logs_refuses_a_bound_above_the_cap() {
    let diag = Diag::start();
    block_on(async {
        let mut conn = client(diag.root()).await;
        let at_cap = call(
            &mut conn,
            "diagnostic.logs",
            json!({"lines": MAX_LOG_LINES}),
        )
        .await;
        assert!(
            at_cap["lines"].is_array(),
            "the cap itself is allowed: {at_cap}"
        );

        let error = call_err(
            &mut conn,
            "diagnostic.logs",
            json!({"lines": MAX_LOG_LINES + 1}),
        )
        .await;
        assert_eq!(error.code, INVALID_PARAMS);
        assert!(
            error.message.contains(&MAX_LOG_LINES.to_string()),
            "the refusal names the cap: {error:?}"
        );

        let unknown = call_err(&mut conn, "diagnostic.logs", json!({"tail": 10})).await;
        assert_eq!(
            unknown.code, INVALID_PARAMS,
            "and a parameter the method does not take is refused: {unknown:?}"
        );
    });
    diag.stop();
}

/// A line the format does not explain is kept, because that is what a panic
/// looks like.
#[test]
fn a_line_that_does_not_parse_is_kept_whole() {
    let diag = Diag::start();
    let path = log_file(diag.root());
    let stray = "thread 'main' panicked at src/nowhere.rs:1:1:";
    append_line(&path, stray);

    let answer = block_on(async {
        let mut conn = client(diag.root()).await;
        call(&mut conn, "diagnostic.logs", json!({"lines": 500})).await
    });

    let line = answer["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .find(|line| text(line, "message") == stray)
        .unwrap_or_else(|| panic!("the stray line survived: {answer}"))
        .clone();
    assert_eq!(
        line,
        json!({"ts": null, "level": null, "target": "", "message": stray}),
        "an unparsable line is the whole line, with nulls where the format was not found"
    );
    diag.stop();
}

// ===========================================================================
// 5. diagnostic.support_bundle
// ===========================================================================

/// Five files, named and ordered, and nothing else in the directory.
#[test]
fn a_bundle_holds_five_files_and_nothing_else() {
    let diag = Diag::start();
    let result = block_on(async {
        let mut conn = client(diag.root()).await;
        run_operation(&mut conn, "diagnostic.support_bundle", json!({})).await
    });

    assert_eq!(
        keys(&result),
        vec![
            "files".to_string(),
            "path".to_string(),
            "redactions".to_string()
        ]
    );
    let dir = bundle_dir(&result);
    assert!(
        dir.starts_with(diag.root()),
        "a bundle nobody placed lands under the data directory: {}",
        dir.display()
    );
    assert_eq!(
        result["files"],
        json!(BUNDLE_FILES),
        "the five names, in this order"
    );
    assert_eq!(
        tree(&dir),
        BUNDLE_FILES.map(str::to_string).to_vec(),
        "and the directory holds exactly them"
    );

    let health: Value = serde_json::from_str(
        &fs::read_to_string(dir.join("health.json")).expect("read health.json"),
    )
    .expect("health.json is JSON");
    assert_eq!(
        keys(&health),
        HEALTH_KEYS,
        "health.json is the `diagnostic.health` answer"
    );
    let status: Value = serde_json::from_str(
        &fs::read_to_string(dir.join("daemon-status.json")).expect("read daemon-status.json"),
    )
    .expect("daemon-status.json is JSON");
    assert_eq!(
        status["instance_id"], health["instance_id"],
        "both describe this daemon"
    );
    assert!(
        fs::read_to_string(dir.join("version.txt"))
            .expect("read version.txt")
            .contains(env!("CARGO_PKG_VERSION")),
        "version.txt carries what `mp --version` prints"
    );
    assert!(
        !fs::read_to_string(dir.join("log.txt"))
            .expect("read log.txt")
            .is_empty(),
        "and log.txt carries the tail of the daemon's log"
    );
    diag.stop();
}

/// No secret this daemon knows about appears anywhere in a redacted bundle.
///
/// The row the whole feature stands on: a support bundle is a file a user
/// mails to a stranger.
#[test]
fn a_redacted_bundle_carries_no_secret() {
    let diag = Diag::start_with_secrets();
    // One marker into the log as well, so the row is about all five files and
    // not only about the one every marker is seeded into.
    let logged = log_a_secret(diag.root(), MARKERS[0]);
    let result = block_on(async {
        let mut conn = client(diag.root()).await;
        run_operation(&mut conn, "diagnostic.support_bundle", json!({})).await
    });

    let dir = bundle_dir(&result);
    let text_of_bundle = bundle_text(&dir);
    for marker in MARKERS {
        assert!(
            !text_of_bundle.contains(marker),
            "{marker} survived into the bundle at {}",
            dir.display()
        );
    }
    assert!(
        text_of_bundle.contains(REDACTED),
        "and it says where the values went: {REDACTED}"
    );

    let log = fs::read_to_string(dir.join("log.txt")).expect("read log.txt");
    assert!(
        log.contains(&logged.replace(MARKERS[0], REDACTED)),
        "the logged line reached log.txt with its secret struck and the rest of \
         the sentence intact; log.txt:\n{log}"
    );
    assert_eq!(
        number(&result, "redactions"),
        MARKERS.len() as u64 + 1,
        "one replacement per secret the configuration carried, plus the one in the log: {result}"
    );

    let config = fs::read_to_string(dir.join("config.toml")).expect("read config.toml");
    assert!(
        config.contains("alpha@example.com"),
        "an address is not a secret and a bundle without them is useless"
    );
    assert!(
        config.contains("00000000-0000-0000-0000-000000000000"),
        "and neither is an OAuth2 client id"
    );
    assert!(
        config.contains(&format!("password = \"{REDACTED}\"")),
        "the key stays so a reader sees that a password was set: {config}"
    );
    diag.stop();
}

/// The control: without redaction the markers are there, so the row above is
/// not passing over an empty bundle.
#[test]
fn an_unredacted_bundle_is_the_control() {
    let diag = Diag::start_with_secrets();
    let logged = log_a_secret(diag.root(), MARKERS[0]);
    let result = block_on(async {
        let mut conn = client(diag.root()).await;
        run_operation(
            &mut conn,
            "diagnostic.support_bundle",
            json!({"redact": false}),
        )
        .await
    });

    let dir = bundle_dir(&result);
    let text_of_bundle = bundle_text(&dir);
    for marker in MARKERS {
        assert!(
            text_of_bundle.contains(marker),
            "{marker} is in the configuration this bundle copied verbatim"
        );
    }
    let log = fs::read_to_string(dir.join("log.txt")).expect("read log.txt");
    assert!(
        log.contains(&logged),
        "and the logged line reached log.txt whole, which is what the row above \
         strikes: log.txt:\n{log}"
    );
    assert_eq!(
        number(&result, "redactions"),
        0,
        "and nothing was struck: {result}"
    );
    diag.stop();
}

/// A bundle never copies the secrets file or the token cache, redacted or
/// not: ciphertext is still a credential, and no support case needs it.
#[test]
fn a_bundle_never_copies_the_secrets_file_or_the_token_cache() {
    let diag = Diag::start();
    fs::write(diag.root().join("secrets.enc"), b"MPSEC\x01ciphertext")
        .expect("write a secrets file");
    fs::create_dir_all(diag.root().join("tokens")).expect("create the token cache");
    fs::write(diag.root().join("tokens").join("alpha.json"), "{}").expect("write a token cache");

    let result = block_on(async {
        let mut conn = client(diag.root()).await;
        run_operation(
            &mut conn,
            "diagnostic.support_bundle",
            json!({"redact": false}),
        )
        .await
    });

    assert_eq!(
        tree(&bundle_dir(&result)),
        BUNDLE_FILES.map(str::to_string).to_vec(),
        "five files, and neither the secrets file nor a token among them"
    );
    diag.stop();
}

/// `out` is where the bundle goes, and it is absolute or it is refused.
#[test]
fn a_bundle_goes_where_out_names_and_out_is_absolute() {
    let diag = Diag::start();
    let chosen = diag.root().join("elsewhere").join("bundle");
    block_on(async {
        let mut conn = client(diag.root()).await;
        let result = run_operation(
            &mut conn,
            "diagnostic.support_bundle",
            json!({"out": chosen.display().to_string()}),
        )
        .await;
        assert_eq!(
            text(&result, "path"),
            chosen.display().to_string(),
            "the bundle is where the caller asked, parents created"
        );
        assert_eq!(tree(&chosen), BUNDLE_FILES.map(str::to_string).to_vec());

        let error = call_err(
            &mut conn,
            "diagnostic.support_bundle",
            json!({"out": "bundle"}),
        )
        .await;
        assert_eq!(
            error.code, INVALID_PARAMS,
            "a relative path means nothing to a daemon whose cwd is not the caller's: {error:?}"
        );

        let unknown = call_err(
            &mut conn,
            "diagnostic.support_bundle",
            json!({"format": "tar.gz"}),
        )
        .await;
        assert_eq!(unknown.code, INVALID_PARAMS);
    });
    diag.stop();
}

// ===========================================================================
// 6. The bootstrap snapshot and the event
// ===========================================================================

/// `snapshot.diagnostics`, which nothing filled until this unit, carries the
/// checks that are not `ok` - and nothing when they all are.
#[test]
fn the_bootstrap_carries_the_checks_that_are_not_ok() {
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    seed(tmp.path(), CONFIG);
    let held = EngineLock::try_acquire_at(&engine_lock_path(tmp.path(), BETA), BETA)
        .expect("the engine lock is readable")
        .expect("and free before the daemon starts");
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());

    let (bootstrap, health) = block_on(async {
        let mut conn = client(tmp.path()).await;
        let bootstrap = call(&mut conn, "state.bootstrap", json!({})).await;
        let health = call(&mut conn, "diagnostic.health", json!({})).await;
        (bootstrap, health)
    });

    let diagnostics = bootstrap["snapshot"]["diagnostics"]
        .as_array()
        .expect("the snapshot always carries the array")
        .clone();
    let not_ok: Vec<Value> = checks(&health)
        .into_iter()
        .filter(|check| check["status"] != json!("ok"))
        .collect();
    assert!(
        !not_ok.is_empty(),
        "the held lock makes one check a warning, or this row proves nothing"
    );
    assert_eq!(
        diagnostics, not_ok,
        "the snapshot carries the checks that are not ok, verbatim and in report order"
    );
    for entry in &diagnostics {
        assert_eq!(keys(entry), CHECK_KEYS, "the same shape the report uses");
    }

    daemon.stop();
    drop(held);
}

/// A daemon over a healthy root reports an empty array, which is what every
/// suite that pins the bootstrap shape already asserts.
#[test]
fn a_healthy_daemon_bootstraps_with_no_diagnostics() {
    let diag = Diag::start();
    let bootstrap = block_on(async {
        let mut conn = client(diag.root()).await;
        call(&mut conn, "state.bootstrap", json!({})).await
    });
    assert_eq!(
        bootstrap["snapshot"]["diagnostics"],
        json!([]),
        "nothing to report is an empty array, not a missing key"
    );
    diag.stop();
}

/// A check that flips publishes, and what it publishes is the check.
///
/// The trigger is a `config.reload` of a file that no longer loads: the daemon
/// keeps serving the configuration it has (that is `config.reload`'s own
/// contract) and `config_loaded` stops being `ok`.
#[test]
fn a_check_that_flips_publishes_an_event() {
    let diag = Diag::start();
    let payload = block_on(async {
        let mut conn = subscribed(diag.root()).await;
        fs::write(
            diag.root().join("config.toml"),
            "[[accounts]\nname = \"broken\"\n",
        )
        .expect("break config.toml");
        let error = call_err(&mut conn, "config.reload", json!({})).await;
        assert_eq!(
            error.code, CONFIG_INVALID,
            "the reload is refused, which is what flips the check: {error:?}"
        );
        await_check(&mut conn, "config_loaded").await
    });

    assert_eq!(keys(&payload), CHECK_KEYS, "the event carries one check");
    assert_eq!(text(&payload, "name"), "config_loaded");
    assert_eq!(text(&payload, "status"), "fail");
    assert!(
        !text(&payload, "detail").is_empty(),
        "and the parser's sentence with it: {payload}"
    );

    let (health, bootstrap) = block_on(async {
        let mut conn = client(diag.root()).await;
        let health = call(&mut conn, "diagnostic.health", json!({})).await;
        let bootstrap = call(&mut conn, "state.bootstrap", json!({})).await;
        (health, bootstrap)
    });
    assert_eq!(
        check(&health, "config_loaded"),
        payload,
        "the event and the report are one value"
    );

    // The bootstrap a client takes now carries the failing check in the shape
    // `crates/mp-protocol/fixtures/state.bootstrap.diagnostics.response.json`
    // pins: the same keys, typed, and the same value the event carried.
    let fixture: Value = serde_json::from_str(include_str!(
        "../crates/mp-protocol/fixtures/state.bootstrap.diagnostics.response.json"
    ))
    .expect("the fixture is JSON");
    let pinned = &fixture["result"]["snapshot"]["diagnostics"][0];
    let entries = bootstrap["snapshot"]["diagnostics"]
        .as_array()
        .expect("the snapshot always carries the array");
    let live = entries
        .iter()
        .find(|entry| entry["name"] == json!("config_loaded"))
        .unwrap_or_else(|| panic!("the failing check is in the snapshot: {bootstrap}"));
    assert_eq!(live, &payload, "the snapshot and the event are one value");
    assert_eq!(
        keys(live),
        keys(pinned),
        "the live entry has the pinned shape"
    );
    let typed: mp_protocol::state::Bootstrap =
        serde_json::from_value(bootstrap.clone()).expect("the live bootstrap decodes");
    assert!(
        typed
            .snapshot
            .diagnostics
            .iter()
            .any(|check| check.name == "config_loaded"
                && check.status == mp_protocol::diagnostic::CheckStatus::Fail),
        "and decodes to a failing check: {bootstrap}"
    );
    diag.stop();
}

/// A mailbox table the load ignores (PERSO-118) leaves the file loading and
/// turns `config_loaded` amber, naming the key and the list it belongs in.
#[test]
fn an_unknown_mailbox_table_turns_config_loaded_into_a_warning() {
    let diag = Diag::start();
    fs::write(
        diag.root().join("config.toml"),
        format!("{CONFIG}\n[accounts.mailboxes.spesen]\nserver = \"Spesen\"\n"),
    )
    .expect("add a stray mailbox table");
    let health = block_on(async {
        let mut conn = client(diag.root()).await;
        call(&mut conn, "diagnostic.health", json!({})).await
    });
    let entry = check(&health, "config_loaded");
    assert_eq!(text(&entry, "status"), "warn", "{entry}");
    let detail = text(&entry, "detail");
    assert!(
        !detail.contains("loaded"),
        "the amber detail is the warnings alone, not the ok sentence: {detail}"
    );
    assert!(detail.contains("accounts.mailboxes.spesen"), "{detail}");
    assert!(detail.contains("[[accounts.mailboxes.extra]]"), "{detail}");
    diag.stop();
}

/// A second ignored key while `config_loaded` already warns keeps the status
/// and changes the sentence, and the new sentence is published: a client told
/// only about the first key would go on showing it alone.
#[test]
fn a_new_detail_under_a_warning_publishes_an_event() {
    let diag = Diag::start();
    let config = diag.root().join("config.toml");
    let (first, second) = block_on(async {
        let mut conn = subscribed(diag.root()).await;
        fs::write(
            &config,
            format!("{CONFIG}\n[accounts.mailboxes.spesen]\nserver = \"Spesen\"\n"),
        )
        .expect("add one stray mailbox table");
        call(&mut conn, "config.reload", json!({})).await;
        let first = await_check(&mut conn, "config_loaded").await;
        fs::write(
            &config,
            format!(
                "{CONFIG}\n[accounts.mailboxes.spesen]\nserver = \"Spesen\"\n\n\
                 [accounts.mailboxes.reisen]\nserver = \"Reisen\"\n"
            ),
        )
        .expect("add a second stray mailbox table");
        call(&mut conn, "config.reload", json!({})).await;
        let second = await_check(&mut conn, "config_loaded").await;
        (first, second)
    });

    assert_eq!(text(&first, "status"), "warn", "{first}");
    assert!(
        !text(&first, "detail").contains("accounts.mailboxes.reisen"),
        "{first}"
    );
    assert_eq!(
        text(&second, "status"),
        "warn",
        "the status did not move: {second}"
    );
    let detail = text(&second, "detail");
    assert!(detail.contains("accounts.mailboxes.spesen"), "{detail}");
    assert!(
        detail.contains("accounts.mailboxes.reisen"),
        "and the new key is in the sentence the event carried: {detail}"
    );
    diag.stop();
}

/// A check that did not move publishes nothing: a daemon that republished its
/// whole check set on every evaluation would fill the activity overlay with
/// news that nothing happened.
///
/// The account checks are in the silence too. With two accounts the first
/// start's refresh finds the second still opening, which is not a problem and
/// is `ok` (`OPENING_GRACE`), so a normal start announces neither a warning
/// nor its recovery. The daemon's log holds every flip it published since it
/// started, before this connection subscribed as well, and it holds none.
#[test]
fn a_check_that_did_not_flip_publishes_nothing() {
    let diag = Diag::start();
    block_on(async {
        let mut conn = subscribed(diag.root()).await;
        for _ in 0..3 {
            call(&mut conn, "diagnostic.health", json!({})).await;
        }
        let quiet = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match conn.next_notification().await {
                    Some(notification) if notification.params["kind"] == KIND_CHECK_CHANGED => {
                        return notification
                    }
                    Some(_) => continue,
                    None => panic!("the daemon closed the connection"),
                }
            }
        })
        .await;
        assert!(
            quiet.is_err(),
            "three evaluations of an unchanged check set published {quiet:?}"
        );
    });
    let log = fs::read_to_string(log_file(diag.root())).expect("the daemon's log");
    let flips: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("[daemon] account:") && line.contains(" is "))
        .collect();
    assert!(
        flips.is_empty(),
        "a normal two-account start publishes no account check: {flips:?}"
    );
    diag.stop();
}

// ===========================================================================
// 7. The CLI, under the `daemon` tree
// ===========================================================================

/// The three commands are under `mp daemon`, not at the top level.
#[test]
fn the_three_commands_live_under_the_daemon_tree() {
    let diag = Diag::start();
    let daemon_help = stdout_text(&diag.mp(&["daemon", "--help"]));
    for command in ["health", "logs", "support-bundle"] {
        assert!(
            daemon_help.contains(command),
            "`mp daemon --help` lists {command}: {daemon_help}"
        );
    }
    let top = stdout_text(&diag.mp(&["--help"]));
    assert!(
        !top.contains("support-bundle"),
        "and `mp --help` lists only the `daemon` tree, not its leaves: {top}"
    );
    diag.stop();
}

/// `mp daemon health`, line for line, in the `✓`/`✗` style `mp daemon status`
/// and `mp daemon stop` already use.
#[test]
fn mp_daemon_health_prints_the_block_it_promises() {
    let diag = Diag::start();
    let out = diag.mp(&["daemon", "health"]);
    assert_eq!(
        code(&out),
        0,
        "a healthy daemon exits 0: {}",
        stderr_text(&out)
    );

    let lines = stdout_lines(&out);
    assert_eq!(
        lines.first().map(String::as_str),
        Some("\u{2713} daemon healthy"),
        "the first line is the verdict: {lines:?}"
    );
    let labels: Vec<&str> = vec![
        "  instance:   ",
        "  version:    ",
        "  protocol:   ",
        "  pid:        ",
        "  uptime:     ",
        "  socket:     ",
        "  log:        ",
        "  clients:    ",
        "  holds:      ",
        "  operations: ",
        "  store:      ",
    ];
    for (line, label) in lines[1..=labels.len()].iter().zip(&labels) {
        assert!(
            line.starts_with(label),
            "expected a line starting {label:?}, got {line:?}; whole block: {lines:?}"
        );
    }
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("  account:    alpha (ready,")),
        "one line per account, with its runtime: {lines:?}"
    );
    for name in FIXED_CHECKS {
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with(&format!("  \u{2713} {name}: "))),
            "a passing check is a ✓ line naming it: {lines:?}"
        );
    }
    diag.stop();
}

/// A warning is not a failure: exit 0, and a `⚠` line naming the check.
#[test]
fn mp_daemon_health_treats_a_warning_as_healthy() {
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    seed(tmp.path(), CONFIG);
    let held = EngineLock::try_acquire_at(&engine_lock_path(tmp.path(), BETA), BETA)
        .expect("the engine lock is readable")
        .expect("and free before the daemon starts");
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());

    let warned = daemon.mp(&["daemon", "health"]);
    let lines = stdout_lines(&warned);
    assert_eq!(
        code(&warned),
        0,
        "a lock held elsewhere is a normal state of this machine: {lines:?}"
    );
    assert_eq!(
        lines.first().map(String::as_str),
        Some("\u{2713} daemon healthy, 1 check needs attention"),
        "and the first line says so: {lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with(&format!("  \u{26a0} account:{BETA}: "))),
        "a warning is a ⚠ line: {lines:?}"
    );

    daemon.stop();
    drop(held);
}

/// A failing check is a `✗` first line and exit 1, so a script that runs this
/// in a health probe learns something.
#[test]
fn mp_daemon_health_exits_one_on_a_failing_check() {
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    seed(tmp.path(), CONFIG);
    fs::write(
        tmp.path().join("config.toml"),
        format!("{CONFIG}\n[[accounts]]\nname = \"gamma\"\ndefault_from = \"gamma@example.com\"\n"),
    )
    .expect("write config.toml");
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[]);
    wait_settled(tmp.path());

    let out = daemon.mp(&["daemon", "health"]);
    let lines = stdout_lines(&out);
    assert_eq!(
        lines.first().map(String::as_str),
        Some("\u{2717} daemon unhealthy, 1 check failing"),
        "an account with no store never came up: {lines:?}"
    );
    assert_eq!(code(&out), 1, "and the exit code carries the verdict");
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("  \u{2717} account:gamma: ")),
        "a failing check is a ✗ line: {lines:?}"
    );

    daemon.stop();
}

/// `--json` prints the wire object and nothing else, so a script parses one
/// line.
#[test]
fn mp_daemon_health_json_is_the_wire_object() {
    let diag = Diag::start();
    let out = diag.mp(&["daemon", "health", "--json"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr_text(&out));
    let lines = stdout_lines(&out);
    assert_eq!(lines.len(), 1, "one line: {lines:?}");
    let object: Value = serde_json::from_str(&lines[0])
        .unwrap_or_else(|e| panic!("`--json` prints one JSON object: {e}: {lines:?}"));
    assert_eq!(keys(&object), HEALTH_KEYS, "the report, unchanged");
    diag.stop();
}

/// `mp daemon logs` prints the lines and nothing around them, so a pipe into
/// `grep` sees log lines only.
#[test]
fn mp_daemon_logs_prints_the_lines_and_no_header() {
    let diag = Diag::start();
    let out = diag.mp(&["daemon", "logs", "--lines", "5"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr_text(&out));
    let lines = stdout_lines(&out);
    assert_eq!(lines.len(), 5, "five lines, and no banner: {lines:?}");
    assert!(
        !lines[0].starts_with('\u{2713}'),
        "a header would end up in every `mp daemon logs | grep`: {lines:?}"
    );

    let everything = diag.mp(&["daemon", "logs", "--lines", "500"]);
    let levelled = diag.mp(&["daemon", "logs", "--lines", "500", "--level", "warn"]);
    assert_eq!(code(&levelled), 0);
    assert!(
        stdout_lines(&levelled).len() < stdout_lines(&everything).len(),
        "a minimum level prints less than everything"
    );

    let json = diag.mp(&["daemon", "logs", "--lines", "5", "--json"]);
    let object: Value = serde_json::from_str(stdout_text(&json).trim_end())
        .unwrap_or_else(|e| panic!("`--json` prints one object: {e}: {}", stdout_text(&json)));
    assert_eq!(
        keys(&object),
        vec![
            "lines".to_string(),
            "path".to_string(),
            "truncated".to_string()
        ],
        "the wire answer, unchanged"
    );
    diag.stop();
}

/// `mp daemon support-bundle` writes where it is told and reports what it did.
#[test]
fn mp_daemon_support_bundle_reports_what_it_wrote() {
    let diag = Diag::start_with_secrets();
    let out = diag.mp(&["daemon", "support-bundle"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr_text(&out));
    let lines = stdout_lines(&out);
    let first = lines.first().cloned().unwrap_or_default();
    assert!(
        first.starts_with("\u{2713} wrote "),
        "the first line names the bundle: {lines:?}"
    );
    let written = PathBuf::from(first.trim_start_matches("\u{2713} wrote ").to_string());
    assert_eq!(tree(&written), BUNDLE_FILES.map(str::to_string).to_vec());
    assert_eq!(lines.get(1).map(String::as_str), Some("  files:      5"));
    assert_eq!(
        lines.get(2).map(String::as_str),
        Some("  redactions: 5"),
        "one per marker in the seeded configuration: {lines:?}"
    );

    let chosen = diag.root().join("chosen-bundle");
    let placed = diag.mp(&["daemon", "support-bundle", &chosen.display().to_string()]);
    assert_eq!(code(&placed), 0, "stderr: {}", stderr_text(&placed));
    assert_eq!(
        stdout_lines(&placed).first().map(String::as_str),
        Some(format!("\u{2713} wrote {}", chosen.display()).as_str())
    );
    assert_eq!(tree(&chosen), BUNDLE_FILES.map(str::to_string).to_vec());
    diag.stop();
}

/// `--no-redact` says so on the line where the count would have been, because
/// a bundle full of credentials must not look like any other bundle.
#[test]
fn mp_daemon_support_bundle_says_when_it_did_not_redact() {
    let diag = Diag::start();
    let out = diag.mp(&["daemon", "support-bundle", "--no-redact"]);
    assert_eq!(code(&out), 0, "stderr: {}", stderr_text(&out));
    let lines = stdout_lines(&out);
    assert_eq!(
        lines.get(2).map(String::as_str),
        Some("  redactions: none, --no-redact was given"),
        "{lines:?}"
    );
    diag.stop();
}

/// None of the three invents a daemon, and all three say the same thing when
/// there is none.
#[test]
fn the_three_commands_refuse_when_no_daemon_is_running() {
    let tmp = tempfile::tempdir().expect("a temporary diagnostics root");
    seed(tmp.path(), CONFIG);

    for args in [
        vec!["daemon", "health"],
        vec!["daemon", "logs"],
        vec!["daemon", "support-bundle"],
    ] {
        let out = mp_no_daemon(&args, tmp.path());
        let lines = stdout_lines(&out);
        assert_eq!(
            code(&out),
            1,
            "`mp {}` with no daemon exits 1: {lines:?} {}",
            args.join(" "),
            stderr_text(&out)
        );
        assert_eq!(
            lines.first().map(String::as_str),
            Some("\u{2717} no daemon running"),
            "`mp {}`: {lines:?}",
            args.join(" ")
        );
        assert_eq!(
            lines.get(1).map(String::as_str),
            Some("  start one:  mp daemon start"),
            "`mp {}`: {lines:?}",
            args.join(" ")
        );
        assert!(
            !socket_path(tmp.path()).exists(),
            "and none of them started one behind the user's back"
        );
    }
}
