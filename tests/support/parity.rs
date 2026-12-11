//! The parity harness: run one command twice and prove the bytes are the same.
//!
//! Phase 4 of `.agents/workflow/native-gui-daemon/plan.md` moves command after
//! command from "answered in this process" to "answered by the daemon". The
//! gate on every one of those slices is behaviour parity, and the only
//! definition of parity that does not drift is the pre-daemon binary's own
//! output. So this module gives a slice three things:
//!
//! - [`DaemonFixture`] - a live `mp daemon run` against a temporary root, and
//!   an `mp` client pointed at the same root.
//! - [`oracle`] - the binary built from the `pre-daemon` tag (`f8af44b`), run
//!   against **the same** root, so a path that appears in the output appears
//!   identically on both sides.
//! - [`assert_byte_identical`] - stdout, stderr and exit code, with a readable
//!   failure when they differ.
//!
//! # Why one root for both binaries
//!
//! Most of what `mp` prints is fixture-relative: a config path, a store that
//! does not exist yet, a warning naming the file it could not find. Running the
//! two binaries against two roots would make every one of those a false
//! difference, and papering over it with a path rewrite would mean the harness
//! decided what counts as the same. One root, and the comparison is literal.
//!
//! Nothing in the harness runs the two binaries concurrently, so the shared
//! root is not a race: [`DaemonFixture::mp`] and [`oracle`] each return after
//! their child has exited.
//!
//! # The oracle binary, and where it comes from
//!
//! Resolution order, once per process ([`oracle_bin`]):
//!
//! 1. `$MP_ORACLE_BIN`, if it names an existing file. A bisect sets this;
//!    CI does not, and builds the oracle by step 3.
//! 2. `~/.cache/mp-oracle/pre-daemon/mp`, if it is already there.
//! 3. A build of the `pre-daemon` tag, into that path.
//!
//! Step 3 costs about 75 s on a warm cargo registry and happens at most once
//! per machine, under an exclusive `flock` on `~/.cache/mp-oracle/build.lock`,
//! so a parallel test suite builds it once and the rest wait. Every external
//! step runs under `timeout(1)`: a git or cargo invocation that hangs must fail
//! the test rather than the session. The procedure is written up in
//! `docs/baselines/pre-daemon/README.md` and `docs/daemon-operations.md`.
//!
//! The cache is deliberately outside the repository. It holds a second checkout
//! and a release target directory, roughly 1.5 GB, and a `git clean` in the
//! work tree must not throw that away.
//!
//! # Helpers a later slice will reuse
//!
//! - [`sandbox_env`] - the environment builder. `HOME`, `MAILYPOPPINS_DATA_DIR`
//!   and `MAILYPOPPINS_CONFIG_DIR` all point at the root, and every daemon
//!   environment hook ([`DAEMON_ENV_HOOKS`]) is explicitly removed, so an
//!   exported variable in a developer's shell cannot change an outcome.
//! - [`mp_command`] / [`oracle_command`] - a sandboxed [`Command`] for either
//!   binary, for a slice that needs stdin, a working directory or a hook the
//!   two convenience wrappers do not take.
//! - [`socket_path`] - `<root>/runtime/daemon.sock`, the layout plan section
//!   3.0 fixes.
//! - [`MP`] - the just-built `mp` under test.
//!
//! # Running without a daemon (P4-U2)
//!
//! Three helpers cover the other half of the migration, the one where no
//! daemon is listening:
//!
//! - [`mp_no_daemon`] runs the client with `MAILYPOPPINS_DAEMON_AUTOSTART=0`,
//!   so a command that would have started one exits 4 instead. That is what a
//!   no-daemon-list assertion needs: "it ran, and nothing appeared".
//! - [`mp_autostart`] runs it with auto-start on and the bound set through
//!   `MAILYPOPPINS_DAEMON_AUTOSTART_TIMEOUT_MS`, so a test waits milliseconds
//!   rather than the five-second default.
//! - [`stop_daemon`] ends whatever the auto-start left behind. It has to be a
//!   command rather than a kill, because a daemon this process did not spawn
//!   is nobody's child: `mp daemon run` detaches into its own session.
//! - [`SandboxRoot`] is that same stop, tied to a temporary tree's lifetime,
//!   for a suite that never asked for a daemon and got one anyway.
//!
//! # Suites that auto-start a daemon without meaning to
//!
//! A suite written before Phase 4 runs `mp` against a temp tree and drops the
//! tree when the test ends. Since P4-U2 that same `mp` starts a daemon on
//! demand, and the daemon outlives the test, the tree and the test binary: a
//! full `cargo test --workspace` left eleven of them behind, each holding a
//! deleted directory open. [`SandboxRoot`] owns the [`TempDir`] instead and
//! stops that daemon on the way out, so the suites keep their assertions and
//! stop leaking processes.
//!
//! [`TempDir`]: tempfile::TempDir
//!
//! [`DaemonFixture::start_in`] and [`DaemonFixture::mp_in`] give the daemon
//! and the client different working directories, which is how a test proves
//! the daemon's own cwd carries no meaning: start it from `/`, run the client
//! from a temp directory, and a relative path still resolves under the temp
//! directory.
//!
//! [`DaemonFixture::mp_routed`] sets `MAILYPOPPINS_DAEMON_REQUIRE=1`, which
//! makes a command that answered in process fail loudly instead of passing a
//! parity comparison it never earned. Until a slice migrates a command, every
//! command fails under it; that is the point of having it before the slices.
//!
//! # Process hygiene
//!
//! [`DaemonFixture`] kills and reaps its daemon on [`DaemonFixture::stop`] and
//! again in `Drop`, so a panicking assertion leaks nothing. `stop` waits for
//! the process to be gone rather than for the kill to return.

#![allow(dead_code)]

use std::fs;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The binary under test: the `mp` cargo just built for this test run.
pub const MP: &str = env!("CARGO_BIN_EXE_mp");

/// Where [`oracle`] looks first.
pub const ORACLE_BIN_ENV: &str = "MP_ORACLE_BIN";

/// The tag the oracle is built from. `git rev-parse pre-daemon` is `f8af44b`.
pub const ORACLE_TAG: &str = "pre-daemon";

/// Upper bound on a readiness wait or a shutdown wait. A ceiling, never a
/// sleep: every wait below polls and returns as soon as it can.
pub const DEADLINE: Duration = Duration::from_secs(20);

/// Poll interval for every bounded wait.
pub const TICK: Duration = Duration::from_millis(25);

/// Seconds allowed for one `git` step of the oracle build.
const GIT_TIMEOUT_SECS: &str = "180";

/// Seconds allowed for the oracle's `cargo build --release`. A cold registry
/// build of this tree is about 75 s; the ceiling is generous because exceeding
/// it means something is wedged, not slow.
const CARGO_TIMEOUT_SECS: &str = "1800";

/// Seconds a test waits for another process to finish building the oracle.
const LOCK_TIMEOUT_SECS: u64 = 2100;

/// Eighteen of the twenty-one daemon environment hooks `docs/daemon-operations.md`
/// documents, removed from any child this module spawns; the two service
/// hooks and the fake calendar are left to the suites that set them on every
/// child they run.
pub const DAEMON_ENV_HOOKS: [&str; 19] = [
    "MAILYPOPPINS_DAEMON_AUTOSTART",
    "MAILYPOPPINS_DAEMON_AUTOSTART_TIMEOUT_MS",
    "MAILYPOPPINS_DAEMON_REQUIRE",
    "MAILYPOPPINS_DAEMON_FAIL_START",
    "MAILYPOPPINS_DAEMON_FAKE_READY_AFTER_MS",
    "MAILYPOPPINS_DAEMON_FAKE_EVENT_BURST",
    "MAILYPOPPINS_DAEMON_FAKE_OPERATIONS",
    "MAILYPOPPINS_DAEMON_FAKE_SYNC_OUTCOME",
    "MAILYPOPPINS_DAEMON_WATCH_POLL_MS",
    "MAILYPOPPINS_DAEMON_WATCH_DEBOUNCE_MS",
    "MAILYPOPPINS_DAEMON_HANDLE_TTL_MS",
    "MAILYPOPPINS_DAEMON_START_LOCK_HELD",
    "MAILYPOPPINS_DAEMON_ROWS_CHUNK_BYTES",
    "MAILYPOPPINS_DAEMON_FAKE_COMMIT_HOLD",
    "MAILYPOPPINS_DAEMON_FAKE_CLOCK_SPEED",
    "MAILYPOPPINS_DAEMON_FAKE_OPEN_HOLD",
    "MAILYPOPPINS_DAEMON_IDLE_EXIT_MS",
    "MAILYPOPPINS_DAEMON_FAKE_GATE_DELAY_MS",
    "MAILYPOPPINS_IMAP_SILENCE_MS",
];

// ---------------------------------------------------------------------------
// The sandbox
// ---------------------------------------------------------------------------

/// The daemon's socket under a root used as the data directory.
pub fn socket_path(root: &Path) -> PathBuf {
    root.join("runtime").join("daemon.sock")
}

/// Point `cmd` at `root` as `HOME`, data root and config root, and clear every
/// daemon hook and the shell's forced colour.
pub fn sandbox_env<'a>(cmd: &'a mut Command, root: &Path) -> &'a mut Command {
    // A profile exported in the developer's shell would be refused beside the
    // two directory variables (PERSO-176), so it is cleared with them.
    // `CLICOLOR_FORCE` would colour the check marks a test reads back from
    // captured output. `VISUAL` names the editor before the `EDITOR` a test
    // sets (PERSO-320), so the developer's own would run instead of the stub.
    cmd.env("HOME", root)
        .env("MAILYPOPPINS_DATA_DIR", root)
        .env("MAILYPOPPINS_CONFIG_DIR", root)
        .env_remove("MAILYPOPPINS_PROFILE")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("VISUAL");
    for hook in DAEMON_ENV_HOOKS {
        cmd.env_remove(hook);
    }
    cmd
}

/// A sandboxed invocation of the binary under test, with its stdio piped.
pub fn mp_command(root: &Path) -> Command {
    let mut cmd = Command::new(MP);
    sandbox_env(&mut cmd, root);
    cmd.stdin(Stdio::null());
    cmd
}

/// The commands 0.14 nested under nouns (PERSO-436), today's path first and
/// the pre-daemon binary's after it.
const RENAMED: &[(&[&str], &[&str])] = &[
    (&["draft", "new"], &["new"]),
    (&["draft", "reply"], &["reply"]),
    (&["draft", "forward"], &["forward"]),
    (&["draft", "edit"], &["edit"]),
    (&["draft", "list"], &["list"]),
    (&["draft", "path"], &["path"]),
    (&["draft", "validate"], &["validate"]),
    (&["draft", "approve"], &["mark-approved"]),
    (&["draft", "unapprove"], &["mark-draft"]),
    (&["draft", "send-approved"], &["send-approved"]),
    (&["draft", "send"], &["send"]),
    (&["draft", "delete"], &["delete"]),
    (&["mailbox", "list"], &["list-mailboxes"]),
    (&["mail", "list"], &["list-messages"]),
    (&["mail", "show"], &["show"]),
    (&["mail", "search"], &["search"]),
    (&["mail", "export"], &["export"]),
    (&["mail", "archive"], &["archive"]),
    (&["mail", "move"], &["move"]),
    (&["mail", "delete"], &["delete"]),
    (&["attachment", "open"], &["open"]),
    (&["attachment", "save"], &["save"]),
    (&["block", "add"], &["block"]),
    (&["block", "remove"], &["unblock"]),
    (&["block", "list"], &["blocked"]),
    (&["event", "respond"], &["invite"]),
    (&["event", "create"], &["send", "--invite"]),
    (&["util", "gc"], &["store", "gc"]),
    (&["util", "cutover"], &["cutover"]),
    (&["util", "dump-mailbox"], &["dump-mailbox"]),
    (&["util", "dump-keys"], &["dump-keys"]),
];

/// Where the command starts in `args`: past the global options before it.
fn command_at(args: &[String]) -> usize {
    let mut at = 0;
    while at < args.len() {
        match args[at].as_str() {
            "-A" | "--account" | "--profile" => at += 2,
            word if word.starts_with('-') => at += 1,
            _ => break,
        }
    }
    at.min(args.len())
}

/// The [`RENAMED`] row today's `args` start with, and where its command is.
fn renamed_row(
    args: &[String],
) -> Option<(usize, &'static [&'static str], &'static [&'static str])> {
    let at = command_at(args);
    let rest = &args[at..];
    RENAMED
        .iter()
        .find(|(today, _)| {
            rest.len() >= today.len() && rest.iter().zip(*today).all(|(a, b)| a == b)
        })
        // `event respond` on an event id is today's and the oracle's alike:
        // only an invitation mail was `mp invite`.
        .filter(|(today, _)| *today != ["event", "respond"] || respond_names_mail(&rest[2..]))
        .map(|(today, old)| (at, *today, *old))
}

/// Today's argv as the pre-daemon oracle spells it.
///
/// 0.14 nested the flat commands under nouns (PERSO-436); the oracle knows
/// the flat names only, so a parity row hands it the same request under its
/// old name ([`RENAMED`]): `mail archive` becomes `archive`, `draft approve`
/// becomes `mark-approved`, `util gc` becomes `store gc`, `event respond`
/// on an invitation mail becomes `invite <answer> <selector>`, and `event
/// create` on an account without a server calendar becomes `send --invite`
/// with `--subject` and `--description` (PERSO-437). The global
/// options before the command keep their place; a command the rename left
/// alone, or an argv with none, passes through unchanged.
pub fn oracle_argv<S: AsRef<str>>(args: &[S]) -> Vec<String> {
    let args: Vec<String> = args.iter().map(|arg| arg.as_ref().to_string()).collect();
    let Some((at, today, old)) = renamed_row(&args) else {
        return args;
    };
    let tail = &args[at + today.len()..];
    let mut renamed: Vec<String> = args[..at].to_vec();
    renamed.extend(old.iter().map(|word| word.to_string()));
    match today {
        // The old `delete` told a draft by its `drafts` mailbox, which
        // `mp draft delete` lets a bare id leave out.
        ["draft", "delete"] => renamed.extend(tail.iter().map(|arg| {
            if arg.starts_with('-') || arg.contains('/') {
                arg.clone()
            } else {
                format!("drafts/{arg}")
            }
        })),
        // `invite <answer> <selector>` was `event respond <selector> <answer>`.
        ["event", "respond"] => {
            renamed.extend([tail[1].clone(), tail[0].clone()]);
            renamed.extend(tail[2..].iter().cloned());
        }
        // An invitation by mail was `send --invite`, whose summary was
        // `--subject` and whose description `--description` (PERSO-437).
        ["event", "create"] => renamed.extend(tail.iter().map(|arg| {
            match arg.as_str() {
                "--summary" => "--subject",
                "--body" => "--description",
                other => other,
            }
            .to_string()
        })),
        _ => renamed.extend(tail.iter().cloned()),
    }
    renamed
}

/// The pre-daemon command path `old` (`["store", "gc"]`, `["invite",
/// "accept"]`) as today's binary names it, for a help screen recorded under
/// the old name.
pub fn todays_command(old: &[&str]) -> Vec<String> {
    let row = RENAMED.iter().find(|(_, before)| {
        old.len() >= before.len() && old.iter().zip(*before).all(|(a, b)| a == b)
    });
    match row {
        // The `store` noun went with its one verb.
        None if old == ["store"] => vec!["util".to_string()],
        // `invite accept` and its siblings are all `event respond`.
        Some((today, ["invite"])) => today.iter().map(|word| word.to_string()).collect(),
        Some((today, before)) => today
            .iter()
            .chain(&old[before.len()..])
            .map(|word| word.to_string())
            .collect(),
        None => old.iter().map(|word| word.to_string()).collect(),
    }
}

/// The oracle's output naming commands as today's binary names them.
///
/// A usage error prints the command's path (`Usage: mp dump-mailbox --json`)
/// and a hint names the command to run next (`mp mark-draft`, `mp path
/// <selector>`), both renamed in 0.14 (PERSO-436), so this takes that
/// deliberate change out of a parity row the way
/// [`graph_without_smtp_warning`] does. The command the row ran names its
/// own path; any other old name is rewritten by [`RENAMED`] except the three
/// it cannot decide alone: `delete`, today's `draft delete` or `mail delete`,
/// `invite`, whose arguments moved, and `send --invite`, whose flags did.
/// A sentence that named an old command and was reworded with the move is
/// taken to today's words first ([`REWORDED`]).
pub fn todays_command_names(args: &[&str], mut out: Output) -> Output {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let ran = renamed_row(&args).map(|(_, today, old)| (today, old));
    let today = |bytes: &[u8]| {
        let mut text = String::from_utf8_lossy(bytes).into_owned();
        for (old, new) in REWORDED {
            text = text.replace(old, new);
        }
        todays_names_in(&text, ran).into_bytes()
    };
    out.stdout = today(&out.stdout);
    out.stderr = today(&out.stderr);
    out
}

/// The oracle's sentences that named an old command and were reworded when
/// it moved, beside today's wording.
const REWORDED: &[(&str, &str)] = &[
    // `ANO-4`: `send --invite` became `event create`, whose refusal names
    // what it does rather than a flag (PERSO-437).
    (
        "`mp send --invite` is not supported for Graph accounts yet",
        "Sending an invitation by mail is not supported for Graph accounts yet",
    ),
];

/// `text` with each `mp <old name>` spelled as today's binary names it; see
/// [`todays_command_names`].
fn todays_names_in(
    text: &str,
    ran: Option<(&'static [&'static str], &'static [&'static str])>,
) -> String {
    let rows = ran.into_iter().chain(
        RENAMED
            .iter()
            .filter(|(_, old)| !matches!(old, ["delete"] | ["invite"] | ["send", "--invite"]))
            .copied(),
    );
    let mut text = text.to_string();
    for (today, old) in rows {
        let (before, after) = (
            format!("mp {}", old.join(" ")),
            format!("mp {}", today.join(" ")),
        );
        let mut renamed = String::with_capacity(text.len());
        let mut rest = text.as_str();
        while let Some(found) = rest.find(&before) {
            let end = found + before.len();
            let opens = rest[..found]
                .chars()
                .next_back()
                .is_none_or(|prev| matches!(prev, ' ' | '\n' | '`' | '(' | '\''));
            let closes = rest[end..]
                .chars()
                .next()
                .is_none_or(|next| matches!(next, ' ' | '\n' | '\'' | '`' | ')' | ',' | '.' | ':'));
            renamed.push_str(&rest[..found]);
            renamed.push_str(if opens && closes { &after } else { &before });
            rest = &rest[end..];
        }
        renamed.push_str(rest);
        text = renamed;
    }
    text
}

/// Whether `mp event respond`'s arguments name an invitation mail (a
/// selector, a Message-ID with its `@` that is no CalDAV href starting with
/// `/`, or a key beside `--mailbox`) rather than an event, as
/// `respond_names_mail` in `src/main.rs` decides.
fn respond_names_mail(tail: &[String]) -> bool {
    tail.len() >= 2
        && (tail[0].starts_with("mp://")
            || (!tail[0].starts_with('/') && tail[0].contains('@'))
            || tail
                .iter()
                .any(|arg| arg == "--mailbox" || arg.starts_with("--mailbox=")))
}

/// A sandboxed invocation of the pre-daemon oracle, with its stdio piped.
///
/// A caller with today's command names passes them through [`oracle_argv`]
/// first, as [`oracle`] does.
pub fn oracle_command(root: &Path) -> Command {
    let mut cmd = Command::new(oracle_bin());
    sandbox_env(&mut cmd, root);
    cmd.stdin(Stdio::null());
    cmd
}

// ---------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------

/// A running `mp daemon run` and the client that talks to the same root.
///
/// `start` returns only once the daemon has answered a `daemon.status`, so a
/// test never races the daemon's startup. The daemon dies with the fixture,
/// whether the test called [`DaemonFixture::stop`] or panicked before it could.
pub struct DaemonFixture {
    root: PathBuf,
    child: Option<Child>,
    pid: u32,
}

impl DaemonFixture {
    /// Boot a daemon against `tmp`, used as both the data and the config root.
    pub fn start(tmp: &Path) -> Self {
        Self::start_in(tmp, None)
    }

    /// Boot a daemon against `tmp` from a chosen working directory.
    ///
    /// `cwd` exists for one assertion: a daemon started from `/` must answer
    /// exactly as one started from the test's temp directory, because the
    /// client resolves every path before it crosses the socket. A daemon whose
    /// cwd mattered would produce a different answer here, which is the
    /// failure P4-U2's absolutisation rule prevents.
    pub fn start_in(tmp: &Path, cwd: Option<&Path>) -> Self {
        Self::start_with(tmp, cwd, &[])
    }

    /// Boot a daemon against `tmp` with `env` set on top of the sandbox.
    ///
    /// [`sandbox_env`] removes every hook in [`DAEMON_ENV_HOOKS`], which is
    /// what keeps a developer's exported variable out of a parity comparison.
    /// A test that wants one of those hooks - an account runtime, a forced
    /// sync outcome - therefore has to put it back deliberately, which is
    /// this argument. It is applied after the sandbox, so it wins.
    pub fn start_with(tmp: &Path, cwd: Option<&Path>, env: &[(&str, &str)]) -> Self {
        Self::start_within(tmp, cwd, env, DEADLINE)
    }

    /// [`DaemonFixture::start_with`], waiting up to `within` for readiness
    /// instead of [`DEADLINE`].
    ///
    /// Readiness includes every account's first store open, whose integrity
    /// check walks the whole file: a millisecond on a test store, most of a
    /// second on the soak's 50 MB benchmark store at rest, and past
    /// [`DEADLINE`] on a loaded machine (PERSO-421). A suite seeding a store
    /// that large waits for it with the bound it puts on its other waits.
    pub fn start_within(
        tmp: &Path,
        cwd: Option<&Path>,
        env: &[(&str, &str)],
        within: Duration,
    ) -> Self {
        fs::create_dir_all(tmp).unwrap_or_else(|e| panic!("create {}: {e}", tmp.display()));
        let mut cmd = mp_command(tmp);
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        for (key, value) in env {
            cmd.env(key, value);
        }
        let child = cmd
            .args(["daemon", "run"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn `{MP} daemon run`: {e}"));
        let pid = child.id();
        let fixture = DaemonFixture {
            root: tmp.to_path_buf(),
            child: Some(child),
            pid,
        };
        fixture.wait_ready(within);
        fixture
    }

    /// The root this fixture owns, which is also what [`oracle`] must be given.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The daemon's pid, so a test can assert it is gone.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Run the client against the same root and collect its output.
    pub fn mp(&self, args: &[&str]) -> Output {
        mp_command(&self.root)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("run `mp {}`: {e}", args.join(" ")))
    }

    /// Run the client from `cwd`, against the same root.
    ///
    /// The client is the process with a meaningful working directory, so this
    /// is where a relative `-o` or a relative `attachments:` entry is anchored.
    pub fn mp_in(&self, cwd: &Path, args: &[&str]) -> Output {
        mp_command(&self.root)
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("run `mp {}` in {}: {e}", args.join(" "), cwd.display()))
    }

    /// Run the client with [`REQUIRE_ENV`] set, so a command that answered
    /// from its own process fails instead of passing for the daemon's work.
    ///
    /// A slice migrating a command switches its parity assertion from [`mp`]
    /// to this the moment the command routes, and the assertion stops being a
    /// tautology.
    ///
    /// [`mp`]: DaemonFixture::mp
    pub fn mp_routed(&self, args: &[&str]) -> Output {
        mp_command(&self.root)
            .env(REQUIRE_ENV, "1")
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("run routed `mp {}`: {e}", args.join(" ")))
    }

    /// Terminate the daemon and wait until it is really gone.
    pub fn stop(mut self) {
        self.terminate();
        let start = Instant::now();
        while process_is_alive(self.pid) {
            assert!(
                start.elapsed() < DEADLINE,
                "the daemon (pid {}) was still alive {DEADLINE:?} after being killed",
                self.pid
            );
            std::thread::sleep(TICK);
        }
    }

    /// Wait for a `daemon.status` round trip, which is what `mp daemon start`
    /// calls ready; [`super::readiness`] says why a connect is not.
    fn wait_ready(&self, within: Duration) {
        super::readiness::wait_until_answering(&socket_path(&self.root), within, TICK);
    }

    fn terminate(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for DaemonFixture {
    fn drop(&mut self) {
        self.terminate();
    }
}

// ---------------------------------------------------------------------------
// Running without a daemon
// ---------------------------------------------------------------------------

/// `MAILYPOPPINS_DAEMON_AUTOSTART`: `0` turns on-demand starting off.
pub const AUTOSTART_ENV: &str = "MAILYPOPPINS_DAEMON_AUTOSTART";

/// `MAILYPOPPINS_DAEMON_AUTOSTART_TIMEOUT_MS`: the whole auto-start budget.
pub const AUTOSTART_TIMEOUT_ENV: &str = "MAILYPOPPINS_DAEMON_AUTOSTART_TIMEOUT_MS";

/// `MAILYPOPPINS_DAEMON_REQUIRE`: fail a command that did not route.
pub const REQUIRE_ENV: &str = "MAILYPOPPINS_DAEMON_REQUIRE";

/// The exit code of a client that could not reach a daemon (plan section 3.0).
pub const EXIT_UNAVAILABLE: i32 = 4;

/// Run `mp` against `root` with no daemon listening and auto-start off.
///
/// The assertion this enables is "the command ran, and no daemon appeared":
/// with auto-start on, a command that needs one would start it and the test
/// could no longer tell a no-daemon-list command from a migrated one.
pub fn mp_no_daemon(args: &[&str], root: &Path) -> Output {
    fs::create_dir_all(root).unwrap_or_else(|e| panic!("create {}: {e}", root.display()));
    mp_command(root)
        .env(AUTOSTART_ENV, "0")
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("run `mp {}` without a daemon: {e}", args.join(" ")))
}

/// Run `mp` against `root` with auto-start on and the whole budget set to
/// `budget_ms`, from `cwd` when one is given.
///
/// The budget is explicit because the default is five seconds and a test that
/// expects a failure would otherwise pay all of it; a test that expects a
/// success needs it long enough for a real daemon to bind, which is well under
/// a second on this tree.
pub fn mp_autostart(args: &[&str], root: &Path, budget_ms: u64, cwd: Option<&Path>) -> Output {
    fs::create_dir_all(root).unwrap_or_else(|e| panic!("create {}: {e}", root.display()));
    let mut cmd = mp_command(root);
    cmd.env(AUTOSTART_TIMEOUT_ENV, budget_ms.to_string());
    if let Some(cwd) = cwd {
        cmd.current_dir(cwd);
    }
    cmd.args(args)
        .output()
        .unwrap_or_else(|e| panic!("run `mp {}` with auto-start: {e}", args.join(" ")))
}

/// Stop whatever daemon is running against `root`, and wait until the socket
/// is gone.
///
/// A daemon an auto-start produced is not this process's child: `mp daemon
/// run` detaches into its own session, which is what keeps it alive after the
/// client that wanted it exits. So it is ended the way a user would end it,
/// through `mp daemon stop`, rather than with a signal to a pid nobody owns.
pub fn stop_daemon(root: &Path) -> Output {
    let out = mp_command(root)
        .env(AUTOSTART_ENV, "0")
        .args(["daemon", "stop"])
        .output()
        .unwrap_or_else(|e| panic!("run `mp daemon stop` against {}: {e}", root.display()));
    let socket = socket_path(root);
    let start = Instant::now();
    while socket.exists() {
        assert!(
            start.elapsed() < DEADLINE,
            "`mp daemon stop` returned but {} is still there after {DEADLINE:?}",
            socket.display()
        );
        std::thread::sleep(TICK);
    }
    out
}

/// A temporary tree that stops whatever daemon ran against it.
///
/// The data directory is kept separately from the tree root because the legacy
/// suites use a split layout (`<root>/data`, `<root>/config`) while the parity
/// suites point everything at one root, and the socket lives under the *data*
/// directory either way.
///
/// [`Drop`] is best-effort by construction: it spawns `mp daemon stop` only
/// when a socket is there to stop, and it never asserts, because a panic while
/// another panic unwinds aborts the process and would hide the assertion the
/// test was actually about.
pub struct SandboxRoot {
    data: PathBuf,
    tmp: tempfile::TempDir,
}

impl SandboxRoot {
    /// A tree whose data directory is somewhere under it.
    pub fn new(tmp: tempfile::TempDir, data: impl Into<PathBuf>) -> SandboxRoot {
        SandboxRoot {
            data: data.into(),
            tmp,
        }
    }

    /// A tree that is its own data directory, the one-root layout
    /// [`sandbox_env`] sets up.
    pub fn single(tmp: tempfile::TempDir) -> SandboxRoot {
        let data = tmp.path().to_path_buf();
        SandboxRoot::new(tmp, data)
    }

    /// A fresh one-root tree.
    pub fn fresh() -> SandboxRoot {
        SandboxRoot::single(tempfile::TempDir::new().expect("a temporary sandbox root"))
    }

    /// The tree root, which is what `TempDir::path` returned before the guard
    /// was introduced.
    pub fn path(&self) -> &Path {
        self.tmp.path()
    }

    /// The directory the daemon's runtime lives under.
    pub fn data_dir(&self) -> &Path {
        &self.data
    }
}

impl Drop for SandboxRoot {
    fn drop(&mut self) {
        if !socket_path(&self.data).exists() {
            return;
        }
        let mut cmd = Command::new(MP);
        cmd.env("HOME", self.tmp.path())
            .env("MAILYPOPPINS_DATA_DIR", &self.data)
            .env(AUTOSTART_ENV, "0")
            .args(["daemon", "stop"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let _ = cmd.status();
    }
}

/// Whether anything currently accepts a connection on `root`'s socket.
pub fn daemon_is_listening(root: &Path) -> bool {
    UnixStream::connect(socket_path(root)).is_ok()
}

/// Every `mp daemon run` this host can see, as `pgrep -af` reports it: one
/// line per process, pid first.
///
/// The bracket in the pattern is the usual trick that keeps `pgrep` from
/// matching its own command line.
pub fn daemon_pgrep_lines() -> Vec<String> {
    let out = Command::new("pgrep")
        .args(["-af", "[m]p daemon"])
        .output()
        .expect("run pgrep");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_string)
        .collect()
}

/// The `pgrep` line for `pid`, if the process list still holds one.
///
/// The assertion is scoped to one pid rather than to "the list is empty"
/// because it is neither: a test binary runs on several threads, so a sibling
/// test's fixture is legitimately in the list while this one checks, and so is
/// a daemon the developer started by hand. Neither is a leak the caller
/// caused, and a set difference taken across two `pgrep` calls races the
/// siblings instead.
pub fn pgrep_line_for(pid: u32) -> Option<String> {
    daemon_pgrep_lines().into_iter().find(|line| {
        line.split_whitespace()
            .next()
            .and_then(|first| first.parse::<u32>().ok())
            == Some(pid)
    })
}

/// The pid in `<root>/runtime/daemon.pid`, if a daemon wrote one.
///
/// Diagnostic only, exactly as the runtime layout says: it answers "which
/// process did the auto-start produce", which is what a leak assertion needs,
/// and never "is a daemon running", which is the socket's question.
pub fn daemon_pid_file(root: &Path) -> Option<u32> {
    fs::read_to_string(root.join("runtime").join("daemon.pid"))
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
}

/// Whether `pid` still names a live or unreaped process.
///
/// The daemon is a direct child and `stop` reaps it, so this is `false` rather
/// than "true forever as a zombie" once the wait has run.
pub fn process_is_alive(pid: u32) -> bool {
    // Safety: signal 0 performs the permission and existence check and delivers
    // nothing.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

// ---------------------------------------------------------------------------
// The oracle
// ---------------------------------------------------------------------------

/// Name `[email] font_size` in `root`'s `config.toml`, as today's default.
///
/// The default moved from `12pt` to `16px` after the `pre-daemon` tag
/// (#0127), and the oracle prints its own default in `mp config show` and in a
/// draft preview's settings block, so a configuration that omits the key
/// cannot be byte-identical across the two binaries. Naming it takes that
/// deliberate change out of a parity row without changing what the build
/// under test reads. The table is prepended because TOML forbids a second
/// `[email]`: call this only on a `config.toml` that does not carry one yet.
pub fn pin_font_size(root: &Path) {
    let path = root.join("config.toml");
    let existing =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    fs::write(
        &path,
        format!("[email]\nfont_size = \"16px\"\n\n{existing}"),
    )
    .unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

/// Name the top-level `theme` in `root`'s `config.toml`, as today's default.
///
/// The default moved from `catppuccin-mocha` to `mailypoppins` after the
/// `pre-daemon` tag, and `mp config show` prints the default's name when the
/// key is omitted, so the two binaries cannot agree on a configuration without
/// it; this takes that deliberate change out of a parity row the way
/// [`pin_font_size`] does for #0127. The key is prepended because a top-level
/// key must come before the first table.
pub fn pin_theme(root: &Path) {
    let path = root.join("config.toml");
    let existing =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    fs::write(&path, format!("theme = \"mailypoppins\"\n\n{existing}"))
        .unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

/// Run the pre-daemon binary against `tmp` and collect its output.
pub fn oracle(args: &[&str], tmp: &Path) -> Output {
    fs::create_dir_all(tmp).unwrap_or_else(|e| panic!("create {}: {e}", tmp.display()));
    let today = without_sort_relevance(args);
    let args = oracle_argv(&today);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let args = args.as_slice();
    todays_command_names(
        &today,
        todays_frontmatter_refusals(without_retired_body_sentence(todays_password_refusals(
            graph_without_smtp_warning(piped_since_0144(
                args,
                oracle_command(tmp)
                    .args(args)
                    .output()
                    .unwrap_or_else(|e| panic!("run oracle `mp {}`: {e}", args.join(" "))),
            )),
        ))),
    )
}

/// The oracle's output with a draft whose frontmatter is not YAML refused as
/// today's binary refuses it.
///
/// The pre-daemon binary refused every such draft with `Failed to parse
/// frontmatter: invalid type: null, expected struct EmailFrontmatter`, because
/// `gray_matter`'s YAML engine turns a block that does not load into a null
/// document; today's names the YAML parser's reason and the line, or the key
/// written twice. Each line carrying the old sentence names the file, so the
/// sentence becomes today's refusal of that file, and only when today's
/// refusal is a syntax one: a block that is YAML `null` keeps the old
/// sentence in both binaries. This takes that deliberate change out of a
/// parity row the way [`graph_without_smtp_warning`] does.
pub fn todays_frontmatter_refusals(mut out: Output) -> Output {
    const ORACLE: &str =
        "Failed to parse frontmatter: invalid type: null, expected struct EmailFrontmatter";
    fn today(line: &str) -> Option<String> {
        let before = &line[..line.find(ORACLE)?];
        let before = before
            .strip_suffix(" - ")
            .or_else(|| before.strip_suffix(": "))?;
        let path = before.rsplit(char::is_whitespace).next()?;
        let error = mailypoppins::draft::parse_email_draft(Path::new(path)).err()?;
        error
            .chain()
            .any(|cause| cause.is::<mailypoppins::draft::FrontmatterSyntaxError>())
            .then(|| line.replacen(ORACLE, &format!("{error:#}"), 1))
    }
    for stream in [&mut out.stdout, &mut out.stderr] {
        let text = String::from_utf8_lossy(stream);
        if text.contains(ORACLE) {
            *stream = text
                .split_inclusive('\n')
                .map(|line| today(line).unwrap_or_else(|| line.to_string()))
                .collect::<String>()
                .into_bytes();
        }
    }
    out
}

/// The oracle's output with a missing password named as today's binary names
/// it.
///
/// The pre-daemon binary said `Secret 'smtp-password-<account>' not found.
/// Run `mp config set-password`.` for a missing SMTP password and, since the
/// IMAP login falls back to the SMTP password, for a missing IMAP password
/// too. Since PERSO-199 the sentence names the password and the account and
/// the whole command that stores it: the SMTP one where the client loads the
/// SMTP configuration (the `Could not load SMTP config:` warning), the IMAP
/// one, with both passwords missing, everywhere else this fixture reaches it.
/// With no account at all (no configuration, or an `-A` naming none) today's
/// binary skips the SMTP load, so the oracle's warning about the nameless
/// account goes, with the line that follows it.
/// This takes that deliberate change out of a parity row the way
/// [`graph_without_smtp_warning`] does.
pub fn todays_password_refusals(mut out: Output) -> Output {
    fn rewrite(text: &str) -> String {
        const OPEN: &str = "Secret 'smtp-password-";
        const CLOSE: &str = "' not found. Run `mp config set-password`.";
        const SMTP_WARNING: &str = "Could not load SMTP config: ";
        const FOLLOW_UP: &str = "  Some commands may not work without proper configuration.";
        let mut kept = String::new();
        let mut lines = text.split_inclusive('\n').peekable();
        while let Some(line) = lines.next() {
            let Some((start, rest, end)) = line.find(OPEN).and_then(|start| {
                let rest = &line[start + OPEN.len()..];
                rest.find(CLOSE).map(|end| (start, rest, end))
            }) else {
                kept.push_str(line);
                continue;
            };
            let account = &rest[..end];
            let smtp = line[..start].ends_with(SMTP_WARNING);
            if smtp && account.is_empty() {
                if lines
                    .peek()
                    .is_some_and(|next| next.trim_end() == FOLLOW_UP)
                {
                    lines.next();
                }
                continue;
            }
            let today = if smtp {
                format!(
                    "No SMTP password is stored for account '{account}'. \
                     Run `mp config set-password smtp --account {account}`."
                )
            } else {
                format!(
                    "No IMAP password is stored for account '{account}', nor an SMTP \
                     password to fall back to. \
                     Run `mp config set-password --account {account}`."
                )
            };
            kept.push_str(&line[..start]);
            kept.push_str(&today);
            kept.push_str(&rest[end + CLOSE.len()..]);
        }
        kept
    }
    for stream in [&mut out.stdout, &mut out.stderr] {
        let text = String::from_utf8_lossy(stream);
        if text.contains("' not found. Run `mp config set-password`.") {
            *stream = rewrite(&text).into_bytes();
        }
    }
    out
}

/// The oracle's stdout with `mp show`'s line for a message with no text body
/// as today's binary prints it.
///
/// The pre-daemon binary printed one sentence for a body it could not read,
/// which told the user to re-ingest an evicted body; since PERSO-205 the
/// daemon brings an evicted body back when the message is opened and names
/// why when it cannot, so a `null` body with no reason is a message with no
/// text, printed `(no text body)`. This takes that deliberate change out of a
/// parity row the way [`graph_without_smtp_warning`] does.
pub fn without_retired_body_sentence(mut out: Output) -> Output {
    const ORACLE: &str = "(no stored body: retention evicted it, or it was never ingested; \
                          re-ingesting this message restores it -- on-demand re-fetch is #0085)";
    const TODAY: &str = "(no text body)";
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if stdout.contains(ORACLE) {
        out.stdout = stdout.replace(ORACLE, TODAY).into_bytes();
    }
    out
}

/// `args` without a `--sort relevance`, as the oracle takes them.
///
/// The pre-daemon `mp search --local` listed its hits best match first and
/// had no `--sort`; since PERSO-273 the default is newest first and
/// `--sort relevance` is the old order, rank then newest. A parity row of
/// the local search therefore asks today's binary for `--sort relevance` and
/// the oracle for its one order, which takes that deliberate change out of
/// the row the way [`pin_font_size`] does for #0127.
pub fn without_sort_relevance<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let mut kept = Vec::with_capacity(args.len());
    let mut rest = args.iter().peekable();
    while let Some(arg) = rest.next() {
        if *arg == "--sort" && rest.peek() == Some(&&"relevance") {
            rest.next();
            continue;
        }
        if *arg == "--sort=relevance" {
            continue;
        }
        kept.push(*arg);
    }
    kept
}

/// The oracle's stderr without the SMTP warning it printed for a Graph account.
///
/// The pre-daemon binary loaded an SMTP transport for every account and warned
/// `Could not load SMTP config: Graph accounts use Microsoft Graph API, not
/// SMTP` (plus `Some commands may not work ...` in the preamble) on every
/// command against a Graph account. Today's binary skips the load for Graph,
/// which has no SMTP transport by design, so this takes that deliberate change
/// out of a parity row the way [`pin_font_size`] does for #0127.
pub fn graph_without_smtp_warning(mut out: Output) -> Output {
    const WARNING: &str =
        "Could not load SMTP config: Graph accounts use Microsoft Graph API, not SMTP";
    const FOLLOW_UP: &str = "  Some commands may not work without proper configuration.";
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if !stderr.contains(WARNING) {
        return out;
    }
    let mut kept = Vec::new();
    let mut lines = stderr.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        if line.contains(WARNING) {
            if lines
                .peek()
                .is_some_and(|next| next.trim_end() == FOLLOW_UP)
            {
                lines.next();
            }
            continue;
        }
        kept.push(line);
    }
    out.stderr = kept.concat().into_bytes();
    out
}

/// The oracle's stdout with `mp config reset-secrets`' preamble line as
/// today's binary prints it.
///
/// The pre-daemon binary told "OAuth2/Graph accounts" to sign in again; the
/// `oauth2` mode it meant is retired (decision log, 2026-10-23), so today's
/// line names Graph accounts alone, and this takes that deliberate change out
/// of a parity row the way [`graph_without_smtp_warning`] does.
pub fn without_retired_oauth2_mode(mut out: Output) -> Output {
    const ORACLE: &str = "  - For OAuth2/Graph accounts, you will need to re-run";
    const TODAY: &str = "  - For Graph accounts, you will need to re-run";
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if stdout.contains(ORACLE) {
        out.stdout = stdout.replace(ORACLE, TODAY).into_bytes();
    }
    out
}

/// The oracle's stdout as today's binary prints it into a pipe.
///
/// Since #0144 a command that hands back a selector or a path prints the
/// bare value when stdout is not a terminal, and a test's stdout is always a
/// pipe: `✓ <selector>` became `<selector>`, `mp reply` and `mp forward` lost
/// the `✓ reply to <source>` line, `mp archive` prints only the selector it
/// moved the message to, and `mp save` only the paths it wrote. This rewrites
/// the pre-daemon output into that form, which takes the deliberate change out
/// of every parity row the way [`pin_font_size`] does for #0127. A failed run
/// is left alone: the change touches only what a success prints.
pub fn piped_since_0144(args: &[&str], mut out: Output) -> Output {
    const CHANGED: &[&str] = &[
        "new",
        "edit",
        "reply",
        "forward",
        "mark-approved",
        "mark-draft",
        "archive",
        "save",
    ];
    let Some(command) = args.iter().find(|arg| CHANGED.contains(arg)) else {
        return out;
    };
    if !out.status.success() {
        return out;
    }
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let bare = |line: &str| -> Option<String> {
        match *command {
            // `✓ <selector>`, `✓ approved <selector>`, `ℹ <selector> is
            // already approved`: the selector is the one `mp://` word.
            "new" | "edit" | "mark-approved" | "mark-draft" => line
                .split_whitespace()
                .find(|word| word.starts_with("mp://"))
                .map(str::to_string),
            // The `✓ reply to <source>` line goes; the draft's line stays.
            "reply" | "forward" => (!line.starts_with('\u{2713}')).then(|| line.to_string()),
            // `✓ archived <source>` goes; `  now <selector>` keeps its value.
            "archive" => line.trim_start().strip_prefix("now ").map(str::to_string),
            // `✓ <path>`.
            _ => Some(line.strip_prefix("\u{2713} ").unwrap_or(line).to_string()),
        }
    };
    out.stdout = stdout
        .lines()
        .filter_map(bare)
        .map(|line| line + "\n")
        .collect::<String>()
        .into_bytes();
    out
}

/// The oracle binary, resolved once per process and built if it is missing.
pub fn oracle_bin() -> &'static Path {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(resolve_oracle_bin).as_path()
}

/// `~/.cache/mp-oracle`, the build cache root. It lives in the real home on
/// purpose, not under `config::home_dir()`: the oracle build is shared by
/// every test run and worktree, and a sandbox home would rebuild it each run.
pub fn oracle_cache_dir() -> PathBuf {
    dirs::home_dir()
        .expect("a home directory, which is where the oracle cache lives")
        .join(".cache")
        .join("mp-oracle")
}

fn resolve_oracle_bin() -> PathBuf {
    if let Some(from_env) = std::env::var_os(ORACLE_BIN_ENV) {
        let path = PathBuf::from(from_env);
        assert!(
            path.is_file(),
            "{ORACLE_BIN_ENV} is set to {}, which is not a file. Unset it to build the \
             `{ORACLE_TAG}` tag instead.",
            path.display()
        );
        return path;
    }

    let cache = oracle_cache_dir();
    let cached = cache.join(ORACLE_TAG).join("mp");
    if cached.is_file() {
        return cached;
    }
    build_oracle(&cache, &cached)
}

fn build_oracle(cache: &Path, dest: &Path) -> PathBuf {
    fs::create_dir_all(cache).unwrap_or_else(|e| panic!("create {}: {e}", cache.display()));
    let _lock = BuildLock::acquire(&cache.join("build.lock"));

    // Another process may have built it while we waited for the lock.
    if dest.is_file() {
        return dest.to_path_buf();
    }

    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    let src = cache.join("src");
    let target = cache.join("target");
    materialise_oracle_source(repo, &src);

    // Not `--offline`: the tag's lock pins crates today's lock no longer
    // does (lettre 0.11.19 and its `chumsky`), which a fresh registry such as
    // a CI runner's lacks. `--locked` downloads only those, and a warm
    // registry builds without touching the network.
    let mut cargo = Command::new("timeout");
    cargo
        .arg(CARGO_TIMEOUT_SECS)
        .args(["cargo", "build", "--release", "--locked"])
        .current_dir(&src)
        .env("CARGO_TARGET_DIR", &target);
    run_step("cargo build --release (oracle)", &mut cargo);

    let built = target.join("release").join("mp");
    assert!(
        built.is_file(),
        "the oracle build finished but produced no binary at {}.\n\
         Build it by hand with the procedure in docs/baselines/pre-daemon/README.md, or point \
         {ORACLE_BIN_ENV} at a `{ORACLE_TAG}` build.",
        built.display()
    );

    let parent = dest.parent().expect("the oracle path has a parent");
    fs::create_dir_all(parent).unwrap_or_else(|e| panic!("create {}: {e}", parent.display()));
    fs::copy(&built, dest)
        .unwrap_or_else(|e| panic!("copy {} to {}: {e}", built.display(), dest.display()));
    assert!(
        dest.is_file(),
        "neither {ORACLE_BIN_ENV} nor a build of `{ORACLE_TAG}` produced an oracle at {}",
        dest.display()
    );
    dest.to_path_buf()
}

/// Put the `pre-daemon` tree at `src`, by worktree if it is not there yet and
/// by `git archive` if something already is.
fn materialise_oracle_source(repo: &Path, src: &Path) {
    if src.join("Cargo.toml").is_file() {
        return;
    }
    if !src.exists() {
        let mut worktree = Command::new("timeout");
        worktree
            .arg(GIT_TIMEOUT_SECS)
            .args(["git", "worktree", "add", "--detach"])
            .arg(src)
            .arg(ORACLE_TAG)
            .current_dir(repo);
        if worktree
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
        {
            return;
        }
        // A worktree for this tag may already be registered elsewhere, which is
        // not a reason to fail: an export of the tag is just as good an oracle
        // source, since nothing here ever commits from it.
    }
    fs::create_dir_all(src).unwrap_or_else(|e| panic!("create {}: {e}", src.display()));
    let mut archive = Command::new("sh");
    archive
        .arg("-c")
        .arg(format!(
            "timeout {GIT_TIMEOUT_SECS} git archive {ORACLE_TAG} | tar -x -C {}",
            shell_quote(src)
        ))
        .current_dir(repo);
    run_step("git archive pre-daemon | tar -x", &mut archive);
    assert!(
        src.join("Cargo.toml").is_file(),
        "exporting `{ORACLE_TAG}` into {} produced no Cargo.toml",
        src.display()
    );
}

fn run_step(what: &str, cmd: &mut Command) {
    let out = cmd
        .output()
        .unwrap_or_else(|e| panic!("the oracle build could not run `{what}`: {e}"));
    assert!(
        out.status.success(),
        "the oracle build step `{what}` failed with {}.\n\
         Reproduce it with the procedure in docs/baselines/pre-daemon/README.md, or point \
         {ORACLE_BIN_ENV} at a `{ORACLE_TAG}` build.\n\
         --- stdout ---\n{}\n--- stderr ---\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

/// An exclusive advisory lock on the oracle cache, so parallel tests build once.
struct BuildLock(fs::File);

impl BuildLock {
    fn acquire(path: &Path) -> Self {
        let file = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .unwrap_or_else(|e| panic!("open the oracle build lock {}: {e}", path.display()));
        let start = Instant::now();
        loop {
            // Safety: `flock` on a descriptor this process owns; released by
            // the kernel when the file is closed, however this process dies.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return BuildLock(file);
            }
            assert!(
                start.elapsed() < Duration::from_secs(LOCK_TIMEOUT_SECS),
                "another process has held the oracle build lock {} for over {LOCK_TIMEOUT_SECS}s",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

// ---------------------------------------------------------------------------
// The comparison
// ---------------------------------------------------------------------------

/// Assert that two runs produced the same stdout, the same stderr and the same
/// exit code.
///
/// The convention in this suite is `assert_byte_identical(&daemon, &oracle)`,
/// so "left" in a failure is the build under test and "right" is the
/// pre-daemon behaviour it must reproduce.
///
/// A mismatch names the stream, prints both values in full and, when both are
/// valid UTF-8, a unified-diff-style excerpt around the first differing line.
/// Binary output falls back to a length and a first-differing-byte report,
/// because a lossy rendering of bytes that differ is exactly the case where a
/// lossy rendering lies.
pub fn assert_byte_identical(left: &Output, right: &Output) {
    let mut failures = Vec::new();
    if left.status.code() != right.status.code() {
        failures.push(format!(
            "exit code differs:\n  left  = {}\n  right = {}",
            describe_status(left),
            describe_status(right)
        ));
    }
    if left.stdout != right.stdout {
        failures.push(format!(
            "stdout differs:\n{}",
            stream_report(&left.stdout, &right.stdout)
        ));
    }
    if left.stderr != right.stderr {
        failures.push(format!(
            "stderr differs:\n{}",
            stream_report(&left.stderr, &right.stderr)
        ));
    }
    if failures.is_empty() {
        return;
    }
    panic!(
        "outputs are not byte-identical ({} of 3 differ)\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

fn describe_status(out: &Output) -> String {
    match out.status.code() {
        Some(code) => code.to_string(),
        None => format!("{} (killed by a signal)", out.status),
    }
}

fn stream_report(left: &[u8], right: &[u8]) -> String {
    match (std::str::from_utf8(left), std::str::from_utf8(right)) {
        (Ok(left), Ok(right)) => format!(
            "  left  ({} bytes):\n{}\n  right ({} bytes):\n{}\n  diff (-left +right):\n{}",
            left.len(),
            indent(left),
            right.len(),
            indent(right),
            unified_excerpt(left, right)
        ),
        _ => {
            let at = left
                .iter()
                .zip(right.iter())
                .position(|(a, b)| a != b)
                .unwrap_or_else(|| left.len().min(right.len()));
            format!(
                "  not UTF-8 on at least one side; left is {} bytes, right is {} bytes, \
                 first difference at byte {at}",
                left.len(),
                right.len()
            )
        }
    }
}

fn indent(text: &str) -> String {
    if text.is_empty() {
        return "    <empty>".to_string();
    }
    text.lines()
        .map(|line| format!("    {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A unified-diff-style excerpt: three lines of context before the first
/// difference, then up to twenty lines of it.
fn unified_excerpt(left: &str, right: &str) -> String {
    const CONTEXT: usize = 3;
    const WINDOW: usize = 20;

    let left: Vec<&str> = left.lines().collect();
    let right: Vec<&str> = right.lines().collect();
    let first = (0..left.len().max(right.len()))
        .find(|&i| left.get(i) != right.get(i))
        .unwrap_or(0);
    let from = first.saturating_sub(CONTEXT);
    let to = (first + WINDOW).min(left.len().max(right.len()));

    let mut out = vec![format!("    @@ line {} @@", first + 1)];
    for i in from..to {
        match (left.get(i), right.get(i)) {
            (Some(l), Some(r)) if l == r => out.push(format!("     {l}")),
            (l, r) => {
                if let Some(l) = l {
                    out.push(format!("    -{l}"));
                }
                if let Some(r) = r {
                    out.push(format!("    +{r}"));
                }
            }
        }
    }
    if to < left.len().max(right.len()) {
        out.push("    @@ … @@".to_string());
    }
    out.join("\n")
}
