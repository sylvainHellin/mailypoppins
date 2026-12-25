//! The send slice, moved onto the daemon (#0123, plan unit P4-U11).
//!
//! Four commands put a message on the wire today and must put it there through
//! the *daemon* tomorrow without a byte moving: `mp draft send [-y]`,
//! `mp event create …` on an account without a server calendar (the oracle's
//! `send --invite`), `mp draft send-approved [-y] [--all-accounts]` and
//! `mp outbox list|retry|discard`. Six methods carry them, all in the `send.*`
//! family, plus the `operation.*` methods that already exist, plus a rendering
//! that stays in the client - because a preview, a `[y/N]` prompt, a per-row
//! listing and an exit code are the client's business and not the daemon's.
//!
//! This file is a **contract test**. It is written before those methods exist,
//! against the shapes fixed here and in `docs/daemon-protocol.md`, and it
//! fails to compile against today's tree; that failure is the proof the
//! contract has no stub behind it. The implementer (P4-U12) does not edit this
//! file.
//!
//! # The surface under test
//!
//! ```text
//! send.approved        {account}
//!                          -> {operation_id}
//! send.draft           {account, selector}
//!                          -> {operation_id}
//! send.invite          {account, to?, cc?, subject, start,
//!                       end?, duration?, location?, description?,
//!                       uid?, sequence?}
//!                          -> {operation_id}
//! send.outbox_discard  {account, row_id}
//!                          -> {discarded, row_id, message_id, revision}
//! send.outbox_list     {account}
//!                          -> {account, ever_used, rows: [..], counts: {..}}
//! send.outbox_retry    {account, row_id}
//!                          -> {operation_id}
//! ```
//!
//! Every one of the six is `since: 1` and [`CancelScope::Durable`]. A send is
//! the one thing in this program that cannot be undone by closing a window: a
//! client that disconnected while its message was in the SMTP conversation
//! must not have that conversation abandoned, because an abandoned submission
//! is precisely the ambiguous state `outbox::sweep_pending_sends` has to park
//! for a human. So nothing here is client-scoped, and a client that wants a
//! send stopped calls `operation.cancel`, which is a decision rather than a
//! dropped socket.
//!
//! ## Why `send.outbox_*` and not an `outbox.*` family
//!
//! Plan section 3.0 fixes the method families - `state.*`, `account.*`,
//! `mailbox.*`, `message.*`, `draft.*`, `send.*`, `sync.*`, `contact.*`,
//! `calendar.*`, `signature.*`, `config.*`, `operation.*`, `diagnostic.*`,
//! `daemon.*` - and `outbox` is not among them. `docs/parity-matrix.md`
//! SND-07 already writes the three names down as `send.outbox_list`,
//! `send.outbox_retry` and `send.outbox_discard`. Two committed documents
//! agree, so this file follows them rather than opening a fourteenth family
//! for three methods whose whole subject is what a send left behind.
//!
//! ## Why `send.invite` is its own method
//!
//! An invitation by mail (`mp event create` on an account without a server
//! calendar) takes no draft. It builds a `VEVENT` from flags, wraps
//! it in an iMIP MIME tree and submits it through the outbox; there is no
//! selector to name and nothing on disk afterwards. Folding it into
//! `send.draft` as an optional `invite` object would make `selector` optional
//! in a method whose entire subject is a draft, and would put the `ANO-4`
//! Graph refusal - which is about the *invitation*, not about the draft - on a
//! method that has to serve Graph drafts perfectly well. `SND-05` already
//! names `send.invite`.
//!
//! ## Kinds, and the one that is not obvious
//!
//! - `send.outbox_list` is a [`MethodKind::Query`]: it reads rows and changes
//!   nothing.
//! - `send.outbox_discard` is a [`MethodKind::Command`]: one committed
//!   transaction against the local store, no network, so it "changes state at
//!   once and reports the revision it moved to", which is the protocol's own
//!   definition.
//! - `send.outbox_retry` is a [`MethodKind::Operation`], **and this is the
//!   choice this unit had to make**. It looks like a command - it re-arms one
//!   row - but `cmd_outbox` re-arms the row and then calls
//!   `send::resume_outbox`, which submits over SMTP and APPENDs to the Sent
//!   mailbox. That is an unbounded network round trip whose progress a GUI
//!   wants to watch and whose result the CLI prints two lines from, which is
//!   an operation by every criterion the protocol gives. A command that took
//!   thirty seconds and reported one revision would be a lie about what it
//!   did.
//! - `send.draft`, `send.invite` and `send.approved` are operations for the
//!   same reason, and `send.approved` additionally reports one
//!   `operation.progress` per draft so a batch of nine is visible while it
//!   runs.
//!
//! ## `--all-accounts` is a loop in the client
//!
//! Exactly as `mp sync --all-accounts` is (P4-U9), and for the same reason:
//! today's loop walks `global_config.accounts` in **configuration order**,
//! prints a `Summary <account>: …` line per account and keeps going past a
//! failure. `account` is therefore a required string parameter of
//! `send.approved` with no `all_accounts` beside it, and a caller that sends
//! one is told rather than quietly served one account.
//!
//! ## The hold is not here
//!
//! `SND-04`'s undo-send countdown lives inside the TUI process today and
//! `mp draft send` and `mp draft send-approved` bypass it (`ANO-7`). Phase 6 moves it into
//! the daemon and *keeps* the CLI bypassing it. So this slice's methods take
//! no `hold` and no `countdown` parameter - a caller that sends one is
//! refused, [`the_cli_send_paths_take_no_hold`] - and a routed `mp draft send -y`
//! finishes without waiting, which is asserted as elapsed time in
//! [`a_routed_send_delivers_without_waiting_out_a_hold`] rather than left to
//! be discovered when someone's script hangs for twenty seconds.
//!
//! ## Results are path-free
//!
//! Nothing this family answers may name `store.sqlite3`, a blob path, a
//! runtime path or an account directory: a Sent copy lives on a server and a
//! queued message lives in a blob the client has no business opening. The
//! drafts *path* travels only where the oracle prints something derived from
//! it - `mp draft send-approved`'s listing prints a file **name** - and then it is
//! rendered client-side from a `path` field, exactly as the draft slice does.
//!
//! # The `-y` prompt stays in the client
//!
//! `prompt_confirmation` reads stdin. A daemon has no stdin, and a daemon that
//! asked a question would have to invent a way to be answered. So the client
//! previews, prompts, and only then calls: a run without `-y` whose stdin is
//! not a terminal prints the prompt, reads EOF, prints [`CANCELLED`] and exits
//! **0** without a single `send.*` call. Every fixture run here has
//! `Stdio::null()` for stdin, which is what makes that reproducible, and the
//! parity rows prove the routed binary produces the oracle's bytes for it -
//! including the preview above it, which the client renders from the draft
//! family's existing queries.
//!
//! # Parity, and what proves routing
//!
//! Every parity row is `fixture.mp_routed(args)` against `oracle(args, root)`
//! over the same seeded root: stdout, stderr and exit code, literally. The
//! routed side runs under `MAILYPOPPINS_DAEMON_REQUIRE=1`, so a command that
//! quietly answered in process fails instead of passing for the daemon's work,
//! and [`no_send_command_can_still_answer_without_a_daemon`] covers what that
//! variable cannot: with nothing listening and auto-start off, a command with
//! no in-process path left exits 4.
//!
//! **Two masks, and nothing else.** A send mints a `Message-ID` and an
//! invitation mints a `UID`; neither is reproducible and both reach exactly
//! one line of output. [`mask_uid`] removes the invite preview's `  UID: …`
//! line, in the one row that prints it. No other row masks anything, and no
//! timestamp is masked at all, because [`send_fixture::FIXED_UPDATED`]
//! backdates every seeded row so `mp outbox list`'s time column is a literal.
//!
//! **Mutating rows restore first.** Half of this slice writes. A parity
//! comparison of a writing command cannot run the two binaries one after the
//! other over one root - the second would see the first one's work - so
//! [`Slice::both_mutating`] stops the daemon, takes a
//! [`send_fixture::Pristine`] copy of the `accounts/` tree, starts it again,
//! runs the routed binary, stops the daemon, restores, runs the oracle,
//! compares both the bytes and the resulting state, restores again and starts
//! the daemon back up. The daemon is stopped around the copy and the restore
//! deliberately: it holds the store open in WAL mode, replacing
//! `store.sqlite3` under an open connection is undefined, and copying it
//! while its sidecars come and go is torn (PERSO-222).
//!
//! # What this fixture cannot reach, and the servers that fix it
//!
//! The fixture's accounts are the read fixture's, which configure no server,
//! so the parity rows can compare against the pre-daemon oracle. To reach the
//! success paths over them a row moves the default account onto the fake
//! SMTP and IMAP servers of `tests/support/` before its daemon starts
//! ([`Slice::wired`], [`WireServers`], PERSO-331): the send submits over
//! STARTTLS and files its Sent copy with an IMAP APPEND, as it does for a
//! user, and the test reads back what the servers were given. That makes a
//! successful routed send, the partly-delivered outcome (`SND-08`), the
//! sent-copy append (`SND-09`) and the racing-drain twin non-vacuous.
//!
//! The oracle has no account on those servers: **every wired row is a
//! routed-side assertion, not a parity row**, and each one says so in its own
//! doc comment. That is the same licence `tests/daemon_sync_slice.rs` takes
//! for its engine-lock row.
//!
//! The `wire` module at the end of this file runs the same servers under an
//! account of their own (PERSO-210): a send, a refused recipient in the
//! server's words, a send with no verdict parked and retried, and a lost
//! APPEND answer deduped on retry.
//!
//! What stays out of reach:
//!
//! - The Graph *send* path (#0036, blocked on #0035). Only its refusals and
//!   its preview shape are pinned.
//!
//! # The legacy suites, twinned
//!
//! `tests/outbox_integration.rs` and `tests/imip_integration.rs` keep running
//! unchanged. Neither spawns a process and neither has ever gone through the
//! CLI: the first drives `outbox::enqueue`, `record_submission` and
//! `drain_guarded_at` directly, the second drives `parse_rfc822_to_fetched_email`
//! and `ingest_message`. Routing changes nothing about library calls, so
//! "rerun them through the harness" means, for these two, re-running the
//! *scenarios* that have a CLI shape:
//!
//! - `two_racing_drains_append_each_row_exactly_once` is twinned as
//!   [`two_racing_routed_drains_append_each_row_exactly_once`]: two concurrent
//!   `send.outbox_retry` operations against one account, one of them parked
//!   inside its APPEND, and the server's Sent folder must hold exactly one
//!   copy per message-id.
//! - `a_drain_killed_mid_append_leaves_the_row_reclaimable_and_deduped`
//!   **is kept direct, deliberately**. It kills a drain *inside* its APPEND by
//!   dropping the future, which through the daemon would mean killing the
//!   daemon and losing every other row's state with it - the scenario would
//!   stop being about the row. Its reachable half, the dedup that the ambiguity
//!   arms, is twinned instead as
//!   [`a_routed_retry_after_a_swallowed_ack_dedupes_rather_than_duplicating`],
//!   through an IMAP server that files each APPEND and hangs up before its
//!   answer.
//! - The rest of `outbox_integration.rs` - the crash windows, the backoff, the
//!   blob accounting, the envelope encoding - is library behaviour every build
//!   ships and is not re-run here.
//! - `imip_integration.rs` is a *receive* suite. The send slice's iMIP half is
//!   `mp event create` on an account without a server calendar, whose
//!   deterministic surface is its refusals and its preview, both pinned
//!   below; `ANO-4` is [`mp_event_create_by_mail_refuses_a_graph_account`].

mod support;

use std::path::Path;
use std::process::Output;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tempfile::TempDir;

use mp_client::format::{
    outbox_cli_lines, outbox_discard_line, outbox_retry_lines, send_approved_line,
    send_approved_summary, send_cli_lines, CANCELLED_LINE,
};
use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::send::{
    ApprovedOutcome, OutboxCounts, OutboxListing, OutboxRetryOutcome, OutboxRow, RecipientOutcome,
    SendOutcome, SentCopy,
};
use mp_protocol::{ErrorCode, RpcError};

use mailypoppins::daemon::dispatch::{CancelScope, MethodKind};
use mailypoppins::daemon::methods::send::SEND_METHOD_SPECS;
use mailypoppins::daemon::state::FAKE_COMMIT_HOLD_ENV;
use mailypoppins::outbox::OutboxState;

use support::fake_imap::LoginPolicy;
use support::fake_smtp::{SmtpAnswer, SmtpStep};
use support::parity::{
    assert_byte_identical, mp_command, mp_no_daemon, oracle_command, pin_font_size, socket_path,
    DaemonFixture, EXIT_UNAVAILABLE, REQUIRE_ENV,
};
use support::send_fixture as fixture;
use support::wire_fixture::WireServers;

/// Upper bound on any single wait: a connection, a handshake, one call.
const DEADLINE: Duration = Duration::from_secs(20);

/// Upper bound on waiting for an operation to settle.
const SETTLE_DEADLINE: Duration = Duration::from_secs(30);

/// The JSON-RPC code this file asserts on by number, because it is the
/// standard one rather than a daemon-range name.
///
/// Everything this slice refuses is the caller naming something the daemon
/// cannot act on - a draft that is not there, an account that cannot send an
/// invitation, a row a retry may not re-arm - so `-32602` carries all of it
/// and `-32603` appears nowhere: an internal error here would mean the daemon
/// failed, not that the request was wrong.
const INVALID_PARAMS: i32 = -32602;

/// The default undo-send hold (`email.send_hold_secs`, `SND-04`). No CLI send
/// path may wait it out, so it is the ceiling
/// [`a_routed_send_delivers_without_waiting_out_a_hold`] measures against.
const HOLD_SECS: u64 = 20;

/// The six methods of the family, in the order their spec array declares them,
/// which is method-name order like every other family.
const SEND_METHODS: [&str; 8] = [
    "send.approved",
    "send.cancel_hold",
    "send.draft",
    "send.hold_status",
    "send.invite",
    "send.outbox_discard",
    "send.outbox_list",
    "send.outbox_retry",
];

/// The family declares exactly those names, checked while the tree compiles:
/// an array that grew a method nobody wrote down fails here, naming the
/// constant, before a single test runs.
const _: () = assert!(SEND_METHOD_SPECS.len() == SEND_METHODS.len());

// ---------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------

/// A seeded root, a daemon serving it, and the pre-daemon oracle beside it.
///
/// The field order is the drop order: the daemon dies before the directory it
/// was reading is removed.
struct Slice {
    daemon: Option<DaemonFixture>,
    env: Vec<(String, String)>,
    /// The fake servers the default account submits to and files its Sent
    /// copies in, for a routed-side row that needs a send to go out.
    wire: Option<WireServers>,
    tmp: TempDir,
}

impl Slice {
    /// Seed the root, then start a daemon over it. In that order: the daemon
    /// loads `config.toml` once, at startup.
    fn start() -> Slice {
        Slice::start_with(&[])
    }

    /// The same, with hooks put back on top of the sandbox.
    ///
    /// `sandbox_env` removes every entry of `DAEMON_ENV_HOOKS`, which is what
    /// keeps a developer's exported variable out of a parity comparison, so a
    /// test that wants a hook has to ask for it here.
    fn start_with(env: &[(&str, &str)]) -> Slice {
        let tmp = TempDir::new().expect("a temporary send-slice root");
        fixture::seed(tmp.path());
        pin_font_size(tmp.path());
        let owned: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        let daemon = DaemonFixture::start_with(tmp.path(), None, env);
        Slice {
            daemon: Some(daemon),
            env: owned,
            wire: None,
            tmp,
        }
    }

    /// A root whose default account submits to the fake SMTP server and
    /// files its Sent copies on the fake IMAP server (PERSO-331), as
    /// [`WireServers::wire`] sets it up, with what `setup` makes of the two
    /// servers once the daemon's first drain has sent the seeded queued row
    /// and filed the copies the seeded rows owe
    /// ([`WireServers::await_startup_drain`]).
    fn wired(setup: impl FnOnce(&WireServers)) -> Slice {
        let slice = Slice::wired_with(
            |_| Vec::new(),
            |wire, root| wire.wire(root, fixture::ACCOUNT),
        );
        setup(slice.wire());
        slice
    }

    /// The same with no setup, the hooks `env` builds from the root on top of
    /// the sandbox, and `wire` given the root to configure: the daemon starts
    /// once both returned, and this returns once its first drain did.
    fn wired_with(
        env: impl FnOnce(&Path) -> Vec<(String, String)>,
        wire: impl FnOnce(&WireServers, &Path),
    ) -> Slice {
        let tmp = TempDir::new().expect("a temporary send-slice root");
        fixture::seed(tmp.path());
        pin_font_size(tmp.path());
        let servers = WireServers::start();
        wire(&servers, tmp.path());
        let env = env(tmp.path());
        let borrowed: Vec<(&str, &str)> =
            env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let daemon = DaemonFixture::start_with(tmp.path(), None, &borrowed);
        servers.await_startup_drain(tmp.path(), fixture::ACCOUNT);
        Slice {
            daemon: Some(daemon),
            env,
            wire: Some(servers),
            tmp,
        }
    }

    /// A wired root plus the hook that holds every commit point until its
    /// operation is cancelled, its markers in [`fixture::commit_hold_dir`].
    fn with_commit_hold() -> Slice {
        Slice::wired_with(
            |root| {
                let hold = fixture::commit_hold_dir(root);
                vec![(
                    FAKE_COMMIT_HOLD_ENV.to_string(),
                    hold.to_string_lossy().into_owned(),
                )]
            },
            |wire, root| wire.wire(root, fixture::ACCOUNT),
        )
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    /// The fake servers of a wired root.
    fn wire(&self) -> &WireServers {
        self.wire
            .as_ref()
            .expect("this row's root is wired to the fake servers")
    }

    fn daemon(&self) -> &DaemonFixture {
        self.daemon
            .as_ref()
            .expect("a daemon is running for this call")
    }

    /// The client under test, made to prove it reached the daemon.
    fn routed(&self, args: &[&str]) -> Output {
        self.daemon().mp_routed(args)
    }

    /// The pre-daemon binary over the same root: the definition of parity.
    fn oracle(&self, args: &[&str]) -> Output {
        support::parity::todays_command_names(
            args,
            support::parity::todays_password_refusals(support::parity::graph_without_smtp_warning(
                oracle_command(self.root())
                    .args(support::parity::oracle_argv(args))
                    .output()
                    .unwrap_or_else(|e| panic!("run oracle `mp {}`: {e}", args.join(" "))),
            )),
        )
    }

    /// Assert the two binaries agree byte for byte, and hand the routed output
    /// back for any further assertion.
    ///
    /// For a command that writes nothing: the two runs share one root and the
    /// second must see exactly what the first did.
    fn both(&self, args: &[&str]) -> Output {
        let routed = self.routed(args);
        let direct = self.oracle(args);
        assert_byte_identical(&routed, &direct);
        routed
    }

    /// Assert the two binaries agree byte for byte, and run `check` over each
    /// of their outputs.
    fn for_each_binary(&self, args: &[&str], check: impl Fn(&str, &Output)) {
        let routed = self.routed(args);
        let direct = self.oracle(args);
        assert_byte_identical(&routed, &direct);
        check("pre-daemon", &direct);
        check("routed", &routed);
    }

    /// The same comparison for a command that writes, with the fixture put
    /// back between the two runs and the resulting state compared.
    ///
    /// `state` is read after each binary has run and must agree: bytes alone
    /// would let a routed command print the right sentence about the wrong
    /// row. The daemon is stopped around the copy and before the restore, and
    /// started again after each, because it holds the store open.
    fn both_mutating<S: std::fmt::Debug + PartialEq>(
        &mut self,
        args: &[&str],
        state: impl Fn(&Path) -> S,
    ) -> Output {
        self.stop_daemon();
        let pristine = fixture::Pristine::take(self.root());
        self.start_daemon();

        let routed = self.routed(args);
        let after_routed = state(self.root());

        self.stop_daemon();
        pristine.restore();

        let direct = self.oracle(args);
        let after_direct = state(self.root());

        pristine.restore();
        self.start_daemon();

        assert_byte_identical(&routed, &direct);
        assert_eq!(
            after_routed,
            after_direct,
            "`mp {}` printed the same bytes and left a different fixture behind",
            args.join(" ")
        );
        routed
    }

    /// End the daemon and wait until it is really gone.
    fn stop_daemon(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            daemon.stop();
        }
    }

    /// Start a daemon over the same root, with the same hooks.
    fn start_daemon(&mut self) {
        let env: Vec<(&str, &str)> = self
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        self.daemon = Some(DaemonFixture::start_with(self.tmp.path(), None, &env));
    }

    /// A connected, initialized client of this daemon.
    async fn connect(&self) -> Connection {
        let mut conn = within(
            "Connection::connect",
            Connection::connect(&socket_path(self.root())),
        )
        .await
        .expect("connecting to a live daemon socket succeeds");
        within(
            "Connection::initialize",
            conn.initialize(
                ClientInfo {
                    kind: ClientKind::Cli,
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                },
                Identity {
                    data_dir: self.root().to_path_buf(),
                    config_dir: self.root().to_path_buf(),
                },
                &[],
                &[],
            ),
        )
        .await
        .expect("a compatible handshake succeeds");
        conn
    }
}

/// Bound every await, so a daemon that stops answering fails the test rather
/// than the session.
async fn within<F, T>(what: &str, future: F) -> T
where
    F: std::future::Future<Output = T>,
{
    match tokio::time::timeout(DEADLINE, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not answer within {DEADLINE:?}"),
    }
}

/// Call a method that must succeed.
async fn call(conn: &mut Connection, method: &str, params: Value) -> Value {
    within(method, conn.call(method, params))
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {e:?}"))
}

/// Call a method that must be refused, and return the typed error.
async fn call_err(conn: &mut Connection, method: &str, params: Value) -> RpcError {
    let error = within(method, conn.call(method, params))
        .await
        .expect_err("this call must be refused");
    match error {
        ClientError::Rpc(error) => error,
        other => panic!("{method}: expected a typed RPC error, got {other:?}"),
    }
}

/// The `data` payload an error code fixes.
fn data_of(error: &RpcError) -> &Value {
    error
        .data
        .as_ref()
        .unwrap_or_else(|| panic!("code {} fixes a data payload", error.code))
}

/// The operation id an operation method answered with.
fn operation_id(result: &Value) -> String {
    let id = result["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("an operation answers with an operation_id: {result}"));
    assert!(!id.is_empty(), "an operation id is never empty");
    id.to_string()
}

/// Poll `operation.status` until the operation leaves `queued`/`running`, and
/// return the terminal status object.
async fn settle(conn: &mut Connection, id: &str) -> Value {
    let start = Instant::now();
    loop {
        let status = call(conn, "operation.status", json!({"operation_id": id})).await;
        let state = status["state"]
            .as_str()
            .unwrap_or_else(|| panic!("operation.status always carries a state: {status}"))
            .to_string();
        if matches!(state.as_str(), "succeeded" | "failed" | "cancelled") {
            return status;
        }
        assert!(
            start.elapsed() < SETTLE_DEADLINE,
            "operation {id} was still {state} after {SETTLE_DEADLINE:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Start an operation and wait for its terminal status in one step.
async fn run_operation(conn: &mut Connection, method: &str, params: Value) -> Value {
    let started = call(conn, method, params).await;
    assert_eq!(
        started.as_object().map(|o| o.len()),
        Some(1),
        "{method} answers with the id and nothing else: {started}"
    );
    settle(conn, &operation_id(&started)).await
}

/// Nothing this slice answers may name a file the client cannot open, or a
/// file it has no business knowing about.
fn assert_path_free(what: &str, value: &Value) {
    let text = value.to_string();
    for needle in ["store.sqlite3", "/blobs/", "/runtime/", "/accounts/"] {
        assert!(
            !text.contains(needle),
            "{what} leaked {needle:?} into its result: {text}"
        );
    }
}

/// stdout as text.
fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).expect("this slice prints UTF-8")
}

/// stderr as text.
fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).expect("this slice prints UTF-8")
}

/// Assert a failing run carried `sentence` as its `Error:` line.
fn assert_refused(out: &Output, sentence: &str) {
    assert_eq!(out.status.code(), Some(1), "a refusal exits 1: {out:?}");
    assert!(
        stderr(out).contains(&format!("Error: {sentence}")),
        "expected the refusal {sentence:?}, got:\n{}",
        stderr(out)
    );
}

/// Assert a run stopped at the confirmation prompt without sending anything.
fn assert_cancelled(which: &str, out: &Output) {
    assert_eq!(
        out.status.code(),
        Some(0),
        "{which}: declining a prompt is not an error"
    );
    let text = stdout(out);
    assert!(
        text.contains(fixture::CANCELLED),
        "{which} must say it stopped:\n{text}"
    );
}

/// The invite preview's `UID:` line, which `invite::generate_uid` mints per
/// run and which is therefore the only unreproducible line in that row.
fn mask_uid(out: &Output) -> Output {
    let masked: String = stdout(out)
        .lines()
        .filter(|line| !line.trim_start().starts_with("UID:"))
        .map(|line| format!("{line}\n"))
        .collect();
    Output {
        status: out.status,
        stdout: masked.into_bytes(),
        stderr: out.stderr.clone(),
    }
}

/// A synthetic outcome with every clause of the formatter reachable: two
/// recipients, one of whom never got it, a Sent copy that was filed, and a
/// draft that could not be retired.
fn partly_delivered() -> SendOutcome {
    SendOutcome {
        account: fixture::ACCOUNT.to_string(),
        selector: Some(fixture::selector(fixture::ACCOUNT, fixture::APPROVED)),
        message_id: "<synthetic@example.com>".to_string(),
        status_line: "partly delivered, see `mp outbox list`".to_string(),
        recipients: vec![
            RecipientOutcome {
                address: fixture::TO.to_string(),
                role: "To".to_string(),
                delivered: true,
                error: None,
                nothing_sent: false,
            },
            RecipientOutcome {
                address: fixture::REJECTED.to_string(),
                role: "To".to_string(),
                delivered: false,
                error: Some(fixture::REJECTION.to_string()),
                nothing_sent: false,
            },
        ],
        sent_copy: SentCopy::Filed,
        settle_error: None,
        retry_until: None,
    }
}

/// The same outcome with everyone delivered, which is what a plain success
/// looks like.
fn all_delivered() -> SendOutcome {
    let mut outcome = partly_delivered();
    outcome.recipients[1].delivered = true;
    outcome.recipients[1].error = None;
    outcome.status_line = "sent + saved".to_string();
    outcome
}

// ---------------------------------------------------------------------------
// 1. The methods themselves
// ---------------------------------------------------------------------------

/// The six declarations, and the four facts each one fixes: the wire name, the
/// kind, the first protocol version and what a disconnect does to it.
#[test]
fn the_send_family_declares_six_methods() {
    let names: Vec<&str> = SEND_METHOD_SPECS.iter().map(|spec| spec.name).collect();
    assert_eq!(names, SEND_METHODS, "the family serves exactly these eight");

    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "the array is in method-name order");

    for spec in SEND_METHOD_SPECS {
        assert_eq!(spec.since, 1, "{} is served from protocol 1", spec.name);
    }
}

/// A send outlives the client that asked for it, without exception.
///
/// There is no client-scoped method in this family and there may not be one: a
/// submission abandoned because a window closed is exactly the ambiguous state
/// `sweep_pending_sends` has to park for a human, and manufacturing that state
/// on every disconnect would be the opposite of what the durable outbox is
/// for.
#[test]
fn every_send_method_is_durable() {
    for spec in SEND_METHOD_SPECS {
        assert_eq!(
            spec.cancel_scope,
            CancelScope::Durable,
            "{} must not be abandoned when its client goes away",
            spec.name
        );
    }
}

/// Three operations, one query, one command, and the reasoning for each.
#[test]
fn the_kinds_follow_what_each_method_actually_does() {
    let kind = |name: &str| {
        SEND_METHOD_SPECS
            .iter()
            .find(|spec| spec.name == name)
            .unwrap_or_else(|| panic!("{name} is declared"))
            .kind
    };

    for name in ["send.approved", "send.draft", "send.invite"] {
        assert_eq!(
            kind(name),
            MethodKind::Operation,
            "{name} talks to a server for as long as the server takes"
        );
    }
    assert_eq!(
        kind("send.outbox_retry"),
        MethodKind::Operation,
        "a retry re-arms the row and then drains it against SMTP and IMAP"
    );
    assert_eq!(
        kind("send.outbox_list"),
        MethodKind::Query,
        "listing rows changes nothing"
    );
    assert_eq!(
        kind("send.outbox_discard"),
        MethodKind::Command,
        "a discard is one committed transaction against the local store"
    );
}

/// A method may not be served without being advertised: the handshake derives
/// the capability list from the dispatcher, so the names appearing there is
/// what says they are registered rather than merely declared.
#[tokio::test]
async fn the_daemon_advertises_the_send_slice_methods() {
    let slice = Slice::start();
    let mut conn = within(
        "Connection::connect",
        Connection::connect(&socket_path(slice.root())),
    )
    .await
    .expect("connect");
    let result = within(
        "Connection::initialize",
        conn.initialize(
            ClientInfo {
                kind: ClientKind::Cli,
                app_version: env!("CARGO_PKG_VERSION").to_string(),
            },
            Identity {
                data_dir: slice.root().to_path_buf(),
                config_dir: slice.root().to_path_buf(),
            },
            &[],
            &[],
        ),
    )
    .await
    .expect("handshake");

    for method in SEND_METHODS {
        assert!(
            result.capabilities.iter().any(|c| c == method),
            "{method} is served, so it is advertised: {:?}",
            result.capabilities
        );
    }
}

/// No send path this slice serves takes a countdown or a delay of its own.
///
/// `SND-04`'s undo-send moved into the daemon in P6-U2 *without* reaching the
/// CLI's path (`ANO-7`): `send.draft` and `send.approved` gained one optional
/// `hold: bool`, which the CLI never passes and which therefore defaults to
/// off, and the window itself stayed the daemon's. So `hold_secs` and
/// `countdown` are still refused everywhere - a caller may not name the window
/// - and `hold` is still refused on `send.invite`, which has no undo key
/// behind it.
#[tokio::test]
async fn the_cli_send_paths_take_no_hold() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    for method in ["send.draft", "send.approved", "send.invite"] {
        let refusable: &[&str] = if method == "send.invite" {
            &["hold", "hold_secs", "countdown"]
        } else {
            &["hold_secs", "countdown"]
        };
        for extra in refusable.iter().copied() {
            let refused = call_err(
                &mut conn,
                method,
                json!({
                    "account": fixture::ACCOUNT,
                    "selector": fixture::selector(fixture::ACCOUNT, fixture::APPROVED),
                    "subject": "x",
                    "start": "2026-07-20T14:00",
                    "to": fixture::TO,
                    extra: 5,
                }),
            )
            .await;
            assert_eq!(
                refused.code, INVALID_PARAMS,
                "{method} has no {extra} parameter; the CLI send paths bypass the hold"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 2. `send.draft`
// ---------------------------------------------------------------------------

/// Every way of naming no draft, or the wrong one, is refused before anything
/// is built - and each refusal is the sentence the user reads.
#[tokio::test]
async fn send_draft_refuses_what_it_cannot_send() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let missing = call_err(&mut conn, "send.draft", json!({})).await;
    assert_eq!(missing.code, INVALID_PARAMS);
    assert!(
        missing.message.contains("account"),
        "the refusal names the parameter it wanted: {}",
        missing.message
    );

    let no_selector = call_err(
        &mut conn,
        "send.draft",
        json!({"account": fixture::ACCOUNT}),
    )
    .await;
    assert_eq!(
        no_selector.code, INVALID_PARAMS,
        "`selector` is required: an invitation is `send.invite`, not a draft-less `send.draft`"
    );

    let unknown_account = call_err(
        &mut conn,
        "send.draft",
        json!({
            "account": fixture::UNKNOWN_ACCOUNT,
            "selector": fixture::selector(fixture::UNKNOWN_ACCOUNT, fixture::VALID),
        }),
    )
    .await;
    assert_eq!(unknown_account.code, ErrorCode::AccountUnknown.code());
    assert_eq!(
        data_of(&unknown_account)["account"],
        fixture::UNKNOWN_ACCOUNT
    );

    let plural = call_err(
        &mut conn,
        "send.draft",
        json!({
            "account": fixture::ACCOUNT,
            "selector": fixture::selector(fixture::ACCOUNT, fixture::VALID),
            "all_accounts": true,
        }),
    )
    .await;
    assert_eq!(
        plural.code, INVALID_PARAMS,
        "there is no all_accounts on a method that sends one draft"
    );
}

/// A selector naming another account is refused rather than sent from the
/// wrong transport.
///
/// The account and the selector are both on the wire and they have to agree:
/// `ensure_selector_account_matches` is the CLI's guard today and it moves
/// into the daemon with the rest of the account knowledge.
#[tokio::test]
async fn send_draft_refuses_a_cross_account_selector() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let crossed = call_err(
        &mut conn,
        "send.draft",
        json!({
            "account": fixture::ACCOUNT,
            "selector": fixture::selector(fixture::OTHER_ACCOUNT, fixture::BETA_DRAFT),
        }),
    )
    .await;
    assert_eq!(crossed.code, INVALID_PARAMS);
    assert!(
        crossed.message.contains(fixture::OTHER_ACCOUNT),
        "the refusal names the account the selector asked for: {}",
        crossed.message
    );
}

/// A draft that does not validate never reaches a transport, and the operation
/// fails rather than the call: the client renders it beside every other
/// per-send failure.
#[tokio::test]
async fn send_draft_fails_the_operation_on_an_invalid_draft() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let settled = run_operation(
        &mut conn,
        "send.draft",
        json!({
            "account": fixture::ACCOUNT,
            "selector": fixture::selector(fixture::ACCOUNT, fixture::NO_SUBJECT),
        }),
    )
    .await;

    assert_eq!(settled["method"], "send.draft");
    assert_eq!(settled["scope"], "durable");
    assert_eq!(settled["state"], "failed", "{settled}");
    assert!(settled["result"].is_null(), "a failure produced nothing");
    assert_path_free("send.draft", &settled);
}

/// An unknown draft is the caller's parameter being wrong, not an internal
/// failure, and it is refused before an operation id exists.
#[tokio::test]
async fn send_draft_refuses_an_unknown_draft_before_it_starts() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let refused = call_err(
        &mut conn,
        "send.draft",
        json!({
            "account": fixture::ACCOUNT,
            "selector": fixture::selector(fixture::ACCOUNT, fixture::UNKNOWN_DRAFT),
        }),
    )
    .await;
    assert_eq!(refused.code, INVALID_PARAMS);
    assert!(
        refused.message.contains(fixture::UNKNOWN_DRAFT),
        "the refusal names what could not be resolved: {}",
        refused.message
    );
    assert_path_free("send.draft", &json!(refused.data));
}

// ---------------------------------------------------------------------------
// 3. `send.invite`
// ---------------------------------------------------------------------------

/// `ANO-4` at the wire: a Graph account is refused for an invitation, in the
/// sentence `src/main.rs` prints today, and *before* anything else about the
/// invitation is examined.
///
/// The ordering is the contract, not an accident. The GUI shows the action as
/// disabled with its reason (`SND-05`), which it can only do if the refusal
/// arrives from a call that carried no valid invitation - so an invite with no
/// subject, no start and no recipients still earns the Graph refusal rather
/// than a complaint about the subject.
#[tokio::test]
async fn send_invite_refuses_a_graph_account_before_it_looks_at_anything_else() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let refused = call_err(
        &mut conn,
        "send.invite",
        json!({"account": fixture::GRAPH_ACCOUNT}),
    )
    .await;
    assert_eq!(
        refused.code, INVALID_PARAMS,
        "the caller named an account that cannot do this, which is a parameter problem"
    );
    assert_eq!(
        refused.message,
        fixture::GRAPH_INVITE_REFUSAL,
        "the sentence is the user's, verbatim"
    );
    assert_eq!(data_of(&refused)["account"], fixture::GRAPH_ACCOUNT);

    // And with a complete, valid invitation: the same refusal, so the reason
    // is about the account and never about the arguments.
    let complete = call_err(
        &mut conn,
        "send.invite",
        json!({
            "account": fixture::GRAPH_ACCOUNT,
            "to": fixture::TO,
            "subject": "Planning",
            "start": "2026-07-20T14:00",
            "duration": "1h",
        }),
    )
    .await;
    assert_eq!(complete.message, fixture::GRAPH_INVITE_REFUSAL);
}

/// The invitation's own parameters, and the refusals each missing one earns,
/// in the order `plan_invite` makes them.
#[tokio::test]
async fn send_invite_refuses_an_incomplete_invitation() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let account = fixture::SMTP_ACCOUNT;

    let no_subject = call_err(&mut conn, "send.invite", json!({"account": account})).await;
    assert_eq!(no_subject.code, INVALID_PARAMS);
    assert_eq!(no_subject.message, fixture::INVITE_NEEDS_A_SUBJECT);

    let no_start = call_err(
        &mut conn,
        "send.invite",
        json!({"account": account, "subject": "Planning"}),
    )
    .await;
    assert_eq!(no_start.message, fixture::INVITE_NEEDS_A_START);

    let no_recipient = call_err(
        &mut conn,
        "send.invite",
        json!({
            "account": account,
            "subject": "Planning",
            "start": "2026-07-20T14:00",
            "duration": "1h",
        }),
    )
    .await;
    assert_eq!(no_recipient.message, fixture::INVITE_NEEDS_A_RECIPIENT);

    // `--end` and `--duration` answer the same question, and `invite::
    // resolve_times` refuses the pair; the refusal crosses as a parameter
    // error because that is what it is.
    let both_ends = call_err(
        &mut conn,
        "send.invite",
        json!({
            "account": account,
            "to": fixture::TO,
            "subject": "Planning",
            "start": "2026-07-20T14:00",
            "end": "2026-07-20T15:00",
            "duration": "1h",
        }),
    )
    .await;
    assert_eq!(both_ends.code, INVALID_PARAMS);
}

/// The all-day grammar and the update's `sequence` are refused at the wire
/// with the client's words, and a bad `sequence` never displaces the Graph
/// refusal, which stays the first thing a Graph account meets.
#[tokio::test]
async fn send_invite_refuses_a_mixed_span_and_a_bad_sequence() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let invite = |extra: Value| {
        let mut params = json!({
            "account": fixture::SMTP_ACCOUNT,
            "to": fixture::TO,
            "subject": "Kita closed",
            "start": "2026-12-24",
        });
        for (k, v) in extra.as_object().unwrap() {
            params[k] = v.clone();
        }
        params
    };

    let mixed = call_err(
        &mut conn,
        "send.invite",
        invite(json!({"end": "2027-01-08T10:00"})),
    )
    .await;
    assert_eq!(mixed.code, INVALID_PARAMS);
    assert!(mixed.message.contains("same kind"), "{}", mixed.message);

    let partial_day = call_err(
        &mut conn,
        "send.invite",
        invite(json!({"duration": "PT5H"})),
    )
    .await;
    assert!(
        partial_day.message.contains("whole days"),
        "{}",
        partial_day.message
    );

    let backwards = call_err(
        &mut conn,
        "send.invite",
        invite(json!({"end": "2026-12-23"})),
    )
    .await;
    assert!(
        backwards.message.contains("before --start"),
        "{}",
        backwards.message
    );

    for bad in [
        json!(-1),
        json!("2"),
        json!(1.5),
        json!(u64::from(u32::MAX) + 1),
    ] {
        let refused = call_err(
            &mut conn,
            "send.invite",
            invite(json!({"uid": "earlier@example.com", "sequence": bad})),
        )
        .await;
        assert_eq!(refused.code, INVALID_PARAMS, "sequence {bad}");
        assert!(
            refused.message.contains("`sequence`"),
            "{}",
            refused.message
        );
    }

    // `zone` and `all_day` read the times as `event.create` does
    // (PERSO-437).
    let unknown_zone = call_err(
        &mut conn,
        "send.invite",
        invite(json!({"zone": "Mars/Olympus"})),
    )
    .await;
    assert_eq!(unknown_zone.code, INVALID_PARAMS);
    assert_eq!(
        unknown_zone.message,
        "unknown time zone \"Mars/Olympus\"; use an IANA name like Europe/Berlin"
    );
    let timed_all_day = call_err(
        &mut conn,
        "send.invite",
        invite(json!({"start": "2026-12-24T10:00", "duration": "1h", "all_day": true})),
    )
    .await;
    assert_eq!(
        timed_all_day.message,
        "An all-day event takes bare dates (2026-11-18), not times"
    );
    for bad in [json!("yes"), json!(1)] {
        let refused = call_err(&mut conn, "send.invite", invite(json!({"all_day": bad}))).await;
        assert_eq!(refused.code, INVALID_PARAMS, "all_day {bad}");
        assert_eq!(
            refused.message,
            format!("`all_day` is true or false, not {bad}")
        );
    }

    let graph = call_err(
        &mut conn,
        "send.invite",
        json!({"account": fixture::GRAPH_ACCOUNT, "sequence": "nope", "all_day": "nope"}),
    )
    .await;
    assert_eq!(graph.message, fixture::GRAPH_INVITE_REFUSAL);
}

/// An invitation cancelled before its submission is dropped: the transport
/// sees nothing and no outbox row is minted for it.
#[tokio::test]
async fn an_invitation_cancelled_before_its_submission_sends_nothing() {
    let slice = Slice::with_commit_hold();
    let mut conn = slice.connect().await;
    let hold = fixture::commit_hold_dir(slice.root());
    let rows_before = fixture::all_rows(slice.root(), fixture::ACCOUNT);

    let started = call(
        &mut conn,
        "send.invite",
        json!({
            "account": fixture::ACCOUNT,
            "to": fixture::TO,
            "subject": "Planning",
            "start": "2026-07-20T14:00",
            "duration": "1h",
        }),
    )
    .await;
    let id = operation_id(&started);

    fixture::await_commit_marker(&hold, "send.invite", "held", SETTLE_DEADLINE).await;
    let cancelled = call(&mut conn, "operation.cancel", json!({"operation_id": id})).await;
    assert_eq!(cancelled["state"], "cancelled", "{cancelled}");
    fixture::await_commit_marker(&hold, "send.invite", "dropped", SETTLE_DEADLINE).await;
    assert!(
        !hold.join("send.invite.committed").exists(),
        "the invitation committed after its cancel"
    );
    // The verdict is deterministic; this grace is only so a worker that sent
    // anyway, ignoring its own verdict, has done so before the test looks.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let status = call(&mut conn, "operation.status", json!({"operation_id": id})).await;
    assert_eq!(status["state"], "cancelled", "{status}");
    assert_eq!(
        status["error"]["code"],
        ErrorCode::OperationCancelled.code(),
        "{status}"
    );

    assert!(
        slice.wire().untouched_but_for(&fixture::SEEDED_MIDS),
        "a cancelled invitation reached the servers: {:?}, {:?}",
        slice.wire().submissions(),
        slice.wire().imap.contents(support::wire_fixture::SENT)
    );
    assert_eq!(
        fixture::all_rows(slice.root(), fixture::ACCOUNT),
        rows_before,
        "a cancelled invitation left an outbox row"
    );
}

/// The invitation the request id tests send, under `request_id`.
fn requested_invitation(request_id: &str) -> Value {
    json!({
        "account": fixture::ACCOUNT,
        "to": fixture::TO,
        "subject": "Planning",
        "start": "2026-07-20T14:00",
        "duration": "1h",
        "request_id": request_id,
    })
}

/// How many invitations the fake server took.
fn invitations(slice: &Slice) -> usize {
    slice
        .wire()
        .smtp
        .deliveries()
        .iter()
        .filter(|delivery| String::from_utf8_lossy(&delivery.data).contains("METHOD:REQUEST"))
        .count()
}

/// A form whose answer came late sends the same request again: the second one
/// mails nothing and settles with the first one's result, after a restart of
/// the daemon too, and another id is another invitation.
#[tokio::test]
async fn an_invitation_requested_twice_under_one_id_is_sent_once() {
    let mut slice = Slice::wired(|_| {});
    let mut conn = slice.connect().await;
    let first = run_operation(&mut conn, "send.invite", requested_invitation("mp-1")).await;
    assert_eq!(first["state"], "succeeded", "{first}");
    assert_eq!(
        first["result"]["recipients"][0]["delivered"], true,
        "{first}"
    );
    assert_eq!(invitations(&slice), 1);

    let again = run_operation(&mut conn, "send.invite", requested_invitation("mp-1")).await;
    assert_eq!(again["result"], first["result"], "{again}");
    assert_eq!(invitations(&slice), 1, "the repeated request mailed again");

    drop(conn);
    slice.stop_daemon();
    slice.start_daemon();
    let mut conn = slice.connect().await;
    let restarted = run_operation(&mut conn, "send.invite", requested_invitation("mp-1")).await;
    assert_eq!(restarted["result"], first["result"], "{restarted}");
    assert_eq!(invitations(&slice), 1, "a restart forgot the request");

    let other = run_operation(&mut conn, "send.invite", requested_invitation("mp-2")).await;
    assert_eq!(other["state"], "succeeded", "{other}");
    assert_eq!(invitations(&slice), 2, "another id is another invitation");
}

/// A repeat that comes while the first is still on its way waits for it and
/// settles with its result.
#[tokio::test]
async fn an_invitation_repeated_while_the_first_is_running_is_sent_once() {
    let slice = Slice::with_commit_hold();
    let mut conn = slice.connect().await;
    let hold = fixture::commit_hold_dir(slice.root());

    let first = call(&mut conn, "send.invite", requested_invitation("mp-1")).await;
    fixture::await_commit_marker(&hold, "send.invite", "held", SETTLE_DEADLINE).await;
    let second = call(&mut conn, "send.invite", requested_invitation("mp-1")).await;
    // Long enough for a second worker that does not wait to reach its own
    // commit point, where the release lets it send too.
    tokio::time::sleep(Duration::from_millis(300)).await;
    fixture::release_commit_hold(&hold, "send.invite");

    let first = settle(&mut conn, &operation_id(&first)).await;
    let second = settle(&mut conn, &operation_id(&second)).await;
    assert_eq!(first["state"], "succeeded", "{first}");
    assert_eq!(second["result"], first["result"], "{second}");
    assert_eq!(invitations(&slice), 1);
}

/// While the outbox cannot be read, nothing says whether the invitation went
/// out, so a repeat sends nothing and asks for another try.
#[tokio::test]
async fn an_invitation_repeated_while_the_outbox_cannot_be_read_is_not_sent() {
    let slice = Slice::wired(|_| {});
    let mut conn = slice.connect().await;
    let first = run_operation(&mut conn, "send.invite", requested_invitation("mp-1")).await;
    assert_eq!(invitations(&slice), 1, "{first}");

    let store = slice
        .root()
        .join("accounts")
        .join(fixture::ACCOUNT)
        .join("store.sqlite3");
    let rename = |from: &str, to: &str| {
        rusqlite::Connection::open(&store)
            .and_then(|db| {
                db.execute_batch(&format!("ALTER TABLE outbox RENAME COLUMN {from} TO {to}"))
            })
            .expect("rename the column");
    };
    rename("state", "state_away");
    let refused = call_err(&mut conn, "send.invite", requested_invitation("mp-1")).await;
    assert!(refused.message.contains("try again"), "{refused:?}");
    assert_eq!(invitations(&slice), 1, "the invitation was mailed twice");

    rename("state_away", "state");
    let again = run_operation(&mut conn, "send.invite", requested_invitation("mp-1")).await;
    assert_eq!(again["result"], first["result"], "{again}");
    assert_eq!(invitations(&slice), 1);
}

/// A repeat of an invitation one recipient was refused reports the refusal and
/// tries the address no second time.
#[tokio::test]
async fn a_repeated_invitation_reports_the_recipient_the_first_was_refused_for() {
    let slice = Slice::wired(refusing_the_rejected_recipient);
    let mut conn = slice.connect().await;
    let mut request = requested_invitation("mp-1");
    request["cc"] = json!(fixture::REJECTED);
    let first = run_operation(&mut conn, "send.invite", request.clone()).await;
    let tried = slice.wire().smtp.rcpts().len();
    let again = run_operation(&mut conn, "send.invite", request).await;
    assert_eq!(
        first["result"]["recipients"][1]["delivered"], false,
        "{first}"
    );
    assert_eq!(again["result"], first["result"], "{again}");
    assert_eq!(slice.wire().smtp.rcpts().len(), tried);
}

/// The form was changed before it was sent again: the invitation is already
/// out, so the change is refused by name instead of being reported as sent.
#[tokio::test]
async fn a_changed_invitation_under_a_used_id_is_refused_and_not_reported_as_sent() {
    let slice = Slice::wired(|_| {});
    let mut conn = slice.connect().await;
    let first = run_operation(&mut conn, "send.invite", requested_invitation("mp-1")).await;
    assert_eq!(first["state"], "succeeded", "{first}");

    for (field, value) in [
        ("start", json!("2026-07-21T14:00")),
        ("to", json!("dora@example.com")),
        ("description", json!("Agenda")),
    ] {
        let mut changed = requested_invitation("mp-1");
        changed[field] = value;
        let refused = call_err(&mut conn, "send.invite", changed).await;
        assert_eq!(refused.code, INVALID_PARAMS, "{field}");
        assert!(
            refused.message.contains("the change is not sent"),
            "{field}: {}",
            refused.message
        );
    }
    // Blanks around a value and a field left empty are no change.
    let mut same = requested_invitation("mp-1");
    same["subject"] = json!(" Planning ");
    same["location"] = json!("");
    let again = run_operation(&mut conn, "send.invite", same).await;
    assert_eq!(again["result"], first["result"], "{again}");
    assert_eq!(invitations(&slice), 1);

    for bad in [json!(7), json!(" ")] {
        let mut request = requested_invitation("mp-1");
        request["request_id"] = bad;
        let refused = call_err(&mut conn, "send.invite", request).await;
        assert!(
            refused.message.contains("`request_id`"),
            "{}",
            refused.message
        );
    }
}

/// A client drops the request id for a daemon that does not know it, and knows
/// that daemon by this refusal: the sentence of today's daemon for a parameter
/// it lacks is the one an older daemon has for `request_id`.
#[tokio::test]
async fn a_refused_unknown_parameter_reads_as_lacking_it() {
    let slice = Slice::wired(|_| {});
    let mut conn = slice.connect().await;
    let mut request = requested_invitation("mp-1");
    request["later_field"] = json!("x");

    let refused = call_err(&mut conn, "send.invite", request).await;

    let lacks = |param| mp_client::session::lacks_param(&refused.message, "send.invite", param);
    assert!(lacks("later_field"), "{}", refused.message);
    assert!(!lacks("request_id"), "{}", refused.message);
    assert_eq!(invitations(&slice), 0);
}

/// An invitation every recipient was refused reached nobody, so the corrected
/// form is sent under the same id.
#[tokio::test]
async fn an_invitation_that_reached_nobody_goes_out_once_its_address_is_corrected() {
    let slice = Slice::wired(refusing_the_rejected_recipient);
    let mut conn = slice.connect().await;
    let before = listed_rows(&mut conn).await;
    let mut mistyped = requested_invitation("mp-1");
    mistyped["to"] = json!(fixture::REJECTED);
    let first = run_operation(&mut conn, "send.invite", mistyped).await;
    assert_eq!(
        first["result"]["recipients"][0]["delivered"], false,
        "{first}"
    );
    assert_eq!(invitations(&slice), 0);
    assert_eq!(listed_rows(&mut conn).await.len(), before.len() + 1);

    let corrected = run_operation(&mut conn, "send.invite", requested_invitation("mp-1")).await;
    assert_eq!(
        corrected["result"]["recipients"][0]["delivered"], true,
        "{corrected}"
    );
    assert_eq!(invitations(&slice), 1);
    // The refused one is gone from the outbox, where a retry would send the
    // invitation a second time.
    assert_eq!(listed_rows(&mut conn).await, before);
}

/// The ids of the rows `send.outbox_list` answers.
async fn listed_rows(conn: &mut Connection) -> Vec<i64> {
    let account = json!({"account": fixture::ACCOUNT});
    let listed = call(conn, "send.outbox_list", account).await;
    let rows = listed["rows"].as_array().expect("a list of rows");
    rows.iter().map(|row| row["id"].as_i64().unwrap()).collect()
}

// ---------------------------------------------------------------------------
// 4. `send.approved`
// ---------------------------------------------------------------------------

/// One account per call, and every way of naming none or several is the
/// caller's parameter being wrong.
#[tokio::test]
async fn send_approved_names_exactly_one_account() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let missing = call_err(&mut conn, "send.approved", json!({})).await;
    assert_eq!(missing.code, INVALID_PARAMS);

    let plural = call_err(
        &mut conn,
        "send.approved",
        json!({"account": fixture::ACCOUNT, "all_accounts": true}),
    )
    .await;
    assert_eq!(
        plural.code, INVALID_PARAMS,
        "`--all-accounts` is a loop in the client, in configuration order"
    );

    let unknown = call_err(
        &mut conn,
        "send.approved",
        json!({"account": fixture::UNKNOWN_ACCOUNT}),
    )
    .await;
    assert_eq!(unknown.code, ErrorCode::AccountUnknown.code());
}

/// An account with nothing approved is a batch of zero, not a refusal.
///
/// `mp draft send-approved` prints one line and exits 0 over such an account, and it
/// keeps going to the next one under `--all-accounts`; an error would make the
/// loop's exit code depend on which accounts happened to be empty.
#[tokio::test]
async fn send_approved_over_an_empty_batch_succeeds_with_nothing_in_it() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let settled = run_operation(
        &mut conn,
        "send.approved",
        json!({"account": fixture::OTHER_ACCOUNT}),
    )
    .await;
    assert_eq!(settled["state"], "succeeded", "{settled}");

    let outcome: ApprovedOutcome = serde_json::from_value(settled["result"].clone())
        .expect("send.approved answers with an ApprovedOutcome");
    assert_eq!(outcome.account, fixture::OTHER_ACCOUNT);
    assert!(outcome.results.is_empty(), "nothing was approved");
    assert_eq!(outcome.sent, 0);
    assert_eq!(outcome.failed, 0);
    assert_path_free("send.approved", &settled);
}

// ---------------------------------------------------------------------------
// 5. The outbox methods
// ---------------------------------------------------------------------------

/// The listing is a query over one account, and it carries every field
/// `mp outbox list` prints and no path at all.
#[tokio::test]
async fn outbox_list_carries_every_field_the_listing_renders() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let result = call(
        &mut conn,
        "send.outbox_list",
        json!({"account": fixture::ACCOUNT}),
    )
    .await;
    assert_path_free("send.outbox_list", &result);

    let listing: OutboxListing =
        serde_json::from_value(result).expect("send.outbox_list answers with an OutboxListing");
    assert_eq!(listing.account, fixture::ACCOUNT);
    assert!(
        listing.ever_used,
        "this account has a store, which is what the 'nothing has been queued' line asks"
    );

    let ids: Vec<i64> = listing.rows.iter().map(|row| row.id).collect();
    assert_eq!(
        ids,
        fixture::listed_rows(slice.root(), fixture::ACCOUNT),
        "the listing is the store's own unfinished rows, in id order"
    );

    let queued: &OutboxRow = listing
        .rows
        .iter()
        .find(|row| row.id == fixture::QUEUED_ROW)
        .expect("the never-submitted row is listed");
    assert_eq!(queued.state, OutboxState::PendingSend.as_str());
    assert!(!queued.partial);
    assert!(
        queued.never_submitted,
        "no marker, so the next sync sends it, and the listing says so"
    );
    assert_eq!(queued.message_id, fixture::QUEUED_MID);
    assert_eq!(
        queued.target_mailbox.as_deref(),
        Some(fixture::SENT_MAILBOX)
    );
    assert_eq!(queued.updated, fixture::FIXED_UPDATED);

    let failed: &OutboxRow = listing
        .rows
        .iter()
        .find(|row| row.id == fixture::FAILED_ROW)
        .expect("the parked row is listed");
    assert_eq!(failed.state, OutboxState::Failed.as_str());
    assert_eq!(failed.last_error.as_deref(), Some(fixture::AMBIGUOUS));

    // SND-08: a `done` row that kept a note is `partial`, not `done`, because
    // calling it done would bury the recipient who never got it.
    let partial: &OutboxRow = listing
        .rows
        .iter()
        .find(|row| row.id == fixture::PARTIAL_ROW)
        .expect("the partly delivered row is listed");
    assert_eq!(
        partial.state,
        OutboxState::Done.as_str(),
        "the row's own state is what the store holds"
    );
    assert!(
        partial.partial,
        "and `partial` is the flag the listing colours it by"
    );
    assert_eq!(
        partial.rejected,
        vec![(
            fixture::REJECTED.to_string(),
            fixture::REJECTION.to_string()
        )],
        "the recipient who never got it, and the reason"
    );

    let counts: &OutboxCounts = &listing.counts;
    assert_eq!(counts.open, 2, "the queued row and the appending one");
    assert_eq!(counts.failed, 1);
    assert_eq!(counts.partial, 1);
}

/// An account whose store was never created has never queued anything, and
/// that is a fact in the answer rather than an error.
///
/// `mp outbox list` prints "nothing has been queued for <account> yet" and
/// exits 0 for it, so the daemon has to be able to say it: an `account_unknown`
/// or an internal error would leave the client no way to reproduce the line.
#[tokio::test]
async fn outbox_list_of_a_storeless_account_answers_that_nothing_was_queued() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let result = call(
        &mut conn,
        "send.outbox_list",
        json!({"account": fixture::STORELESS_ACCOUNT}),
    )
    .await;
    let listing: OutboxListing = serde_json::from_value(result).expect("an OutboxListing");
    assert!(!listing.ever_used);
    assert!(listing.rows.is_empty());
    assert_eq!(listing.counts.open, 0);

    let unknown = call_err(
        &mut conn,
        "send.outbox_list",
        json!({"account": fixture::UNKNOWN_ACCOUNT}),
    )
    .await;
    assert_eq!(unknown.code, ErrorCode::AccountUnknown.code());
}

/// A discard is a command: one row, one transaction, one revision, and the
/// message-id in the answer so the client can name what it dropped without
/// having listed first.
#[tokio::test]
async fn outbox_discard_is_a_command_that_names_what_it_dropped() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let unknown_row = call_err(
        &mut conn,
        "send.outbox_discard",
        json!({"account": fixture::ACCOUNT, "row_id": fixture::UNKNOWN_ROW}),
    )
    .await;
    assert_eq!(unknown_row.code, INVALID_PARAMS);
    assert_eq!(
        unknown_row.message,
        fixture::no_such_row(fixture::UNKNOWN_ROW),
        "the refusal is the sentence `mp outbox discard` prints"
    );

    let result = call(
        &mut conn,
        "send.outbox_discard",
        json!({"account": fixture::ACCOUNT, "row_id": fixture::FAILED_ROW}),
    )
    .await;
    assert_eq!(result["discarded"], true);
    assert_eq!(result["row_id"], fixture::FAILED_ROW);
    assert_eq!(result["message_id"], fixture::FAILED_MID);
    assert!(
        result["revision"].as_u64().is_some_and(|r| r > 0),
        "a command reports the revision it moved to: {result}"
    );
    assert_path_free("send.outbox_discard", &result);

    assert_eq!(
        fixture::row_state(slice.root(), fixture::ACCOUNT, fixture::FAILED_ROW),
        None,
        "the row is gone, and its bytes with it"
    );
    // A plain mail carries no invitation version to keep, so its discard
    // files no copy anywhere, even though its recipient may hold it.
    let filed: i64 = fixture::store(slice.root(), fixture::ACCOUNT)
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE message_id = ?1",
            [fixture::FAILED_MID],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(filed, 0, "a discarded plain mail is not filed");
}

/// A retry is an operation over one row, and the row has to be one a retry can
/// do anything with.
///
/// `outbox::retry` refuses any state but `failed`: a row that is mid-flight
/// cannot be re-armed under the send path's feet, and the refusal crosses as a
/// parameter error because the caller named the wrong row.
#[tokio::test]
async fn outbox_retry_refuses_a_row_it_may_not_rearm() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let missing = call_err(
        &mut conn,
        "send.outbox_retry",
        json!({"account": fixture::ACCOUNT}),
    )
    .await;
    assert_eq!(missing.code, INVALID_PARAMS);
    assert!(
        missing.message.contains("row_id"),
        "a retry names one row: {}",
        missing.message
    );

    let unknown_row = call_err(
        &mut conn,
        "send.outbox_retry",
        json!({"account": fixture::ACCOUNT, "row_id": fixture::UNKNOWN_ROW}),
    )
    .await;
    assert_eq!(unknown_row.code, INVALID_PARAMS);

    let mid_flight = call_err(
        &mut conn,
        "send.outbox_retry",
        json!({"account": fixture::ACCOUNT, "row_id": fixture::APPENDING_ROW}),
    )
    .await;
    assert_eq!(
        mid_flight.code, INVALID_PARAMS,
        "only a parked row may be re-armed: {}",
        mid_flight.message
    );

    // `mp outbox retry` has no `--all`, so neither has the method.
    let all = call_err(
        &mut conn,
        "send.outbox_retry",
        json!({"account": fixture::ACCOUNT, "all": true}),
    )
    .await;
    assert_eq!(all.code, INVALID_PARAMS);
}

// ---------------------------------------------------------------------------
// 6. The shared wordings
// ---------------------------------------------------------------------------

/// Every line `mp outbox list` prints is `mp_client::format`'s, so P4-U12 can
/// make the TUI adopt the same strings without a second copy of them drifting.
///
/// This is asserted against the *command's own stdout* rather than against a
/// hand-written expectation, because two of those lines pad a coloured column
/// and a hand-derived width would pin the harness's guess at `colored`'s
/// `Display` rather than the wording. What makes it a real assertion is that
/// the same stdout is proven byte-identical to the oracle's in
/// [`mp_outbox_list_renders_every_row_shape_exactly_as_before`].
#[tokio::test]
async fn the_client_wordings_are_the_lines_mp_outbox_list_prints() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let listing: OutboxListing = serde_json::from_value(
        call(
            &mut conn,
            "send.outbox_list",
            json!({"account": fixture::ACCOUNT}),
        )
        .await,
    )
    .expect("an OutboxListing");

    let rendered = outbox_cli_lines(&listing)
        .into_iter()
        .map(|line| format!("{line}\n"))
        .collect::<String>();
    assert_eq!(
        rendered,
        stdout(&slice.routed(&["outbox", "list"])),
        "the CLI prints the client wordings and nothing else"
    );

    // The annotations, which carry no padded column and can be named.
    assert!(
        rendered.contains("        never submitted; the next sync sends it"),
        "the never-submitted note:\n{rendered}"
    );
    assert!(
        rendered.contains(&format!("        sent copy -> {}", fixture::SENT_MAILBOX)),
        "the target mailbox:\n{rendered}"
    );
    assert!(
        rendered.contains(&format!(
            "        never delivered to: {} ({})",
            fixture::REJECTED,
            fixture::REJECTION
        )),
        "SND-08's recipient line:\n{rendered}"
    );
    assert!(
        rendered.contains("  ↻ 2 working, 1 failed, 1 partly delivered"),
        "the counts line:\n{rendered}"
    );
}

/// An account that never queued anything, and one whose outbox is clear, are
/// two different sentences and neither of them is a row.
#[tokio::test]
async fn the_empty_outbox_wordings_are_two_different_sentences() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let storeless: OutboxListing = serde_json::from_value(
        call(
            &mut conn,
            "send.outbox_list",
            json!({"account": fixture::STORELESS_ACCOUNT}),
        )
        .await,
    )
    .expect("an OutboxListing");
    assert_eq!(
        outbox_cli_lines(&storeless),
        vec![fixture::never_queued_line(fixture::STORELESS_ACCOUNT)]
    );

    let clear = OutboxListing {
        account: fixture::OTHER_ACCOUNT.to_string(),
        ever_used: true,
        rows: Vec::new(),
        counts: OutboxCounts::default(),
    };
    assert_eq!(
        outbox_cli_lines(&clear),
        vec![fixture::outbox_clear_line(fixture::OTHER_ACCOUNT)],
        "a store that exists and holds nothing is clear, not unused"
    );
}

/// The two lines a retry prints, and the third it prints only when a copy was
/// filed or found already on the server.
#[test]
fn the_retry_wordings_report_the_row_and_the_copies() {
    let landed = OutboxRetryOutcome {
        row_id: fixture::FAILED_ROW,
        state: Some(OutboxState::Done.as_str().to_string()),
        completed: 1,
        deduped: 0,
        partial: false,
    };
    assert_eq!(
        outbox_retry_lines(&landed),
        vec![
            format!(
                "  ↻ row {} is queued again; sending it now",
                fixture::FAILED_ROW
            ),
            format!("  ✓ row {} is now done", fixture::FAILED_ROW),
            "  ✓ 1 sent copy/copies filed".to_string(),
        ]
    );

    // A row the retry finished and discarded is gone rather than in a state,
    // and no copies means no third line.
    let gone = OutboxRetryOutcome {
        row_id: fixture::FAILED_ROW,
        state: None,
        completed: 0,
        deduped: 0,
        partial: false,
    };
    assert_eq!(
        outbox_retry_lines(&gone),
        vec![
            format!(
                "  ↻ row {} is queued again; sending it now",
                fixture::FAILED_ROW
            ),
            format!("  ✓ row {} is gone", fixture::FAILED_ROW),
        ]
    );

    // A copy the dedup search found already on the server, after an APPEND
    // whose answer was lost, is no copy filed by this retry (PERSO-210).
    let found = OutboxRetryOutcome {
        row_id: fixture::FAILED_ROW,
        state: Some(OutboxState::Done.as_str().to_string()),
        completed: 3,
        deduped: 1,
        partial: false,
    };
    assert_eq!(
        outbox_retry_lines(&found)[2..],
        [
            "  ✓ 2 sent copy/copies filed".to_string(),
            "  ✓ 1 sent copy/copies already on the server, none filed again".to_string(),
        ]
    );
}

/// The discard line names the row and the message, because an operator who
/// just dropped a message is owed both.
#[test]
fn the_discard_wording_names_the_row_and_the_message() {
    assert_eq!(
        outbox_discard_line(fixture::FAILED_ROW, fixture::FAILED_MID),
        format!(
            "  ✓ discarded row {} ({}); its bytes are released",
            fixture::FAILED_ROW,
            fixture::FAILED_MID
        )
    );
}

/// Every line `mp draft send` prints about an outcome, over a payload that reaches
/// every clause: two recipients, one refused, and the partly-delivered tail.
#[test]
fn the_client_wordings_are_the_lines_mp_send_prints() {
    let lines = send_cli_lines(&partly_delivered());
    assert_eq!(
        lines,
        vec![
            format!("  ✓ {} (To)", fixture::TO),
            format!("  ✗ {} (To): {}", fixture::REJECTED, fixture::REJECTION),
            "⚠ Partial send: 1 succeeded, 1 failed [partly delivered, see `mp outbox list`] \
             (marked as sent -- see logs for details)"
                .to_string(),
        ],
        "SND-08 is a warning about a message that went out, not a failure"
    );

    // Everyone got it: the same recipient lines, a different tail.
    assert_eq!(
        send_cli_lines(&all_delivered()).last().map(String::as_str),
        Some("✓ Email sent successfully to all 2 recipient(s) [sent + saved]")
    );

    // The message is out and the bookkeeping failed: a warning above the
    // success line, never a failed send, because the draft's status is not the
    // message.
    let mut settled = all_delivered();
    settled.settle_error = Some("permission denied".to_string());
    let lines = send_cli_lines(&settled);
    assert_eq!(
        lines[lines.len() - 2],
        "⚠ (sent but failed to retire draft: permission denied)",
        "{lines:?}"
    );
    assert!(
        lines
            .last()
            .is_some_and(|line| line.starts_with("✓ Email sent successfully")),
        "a draft that could not be retired is still a message that went out: {lines:?}"
    );
}

/// The batch's per-draft line and its summary, which are the only two things
/// `mp draft send-approved` prints that `mp draft send` does not.
#[test]
fn the_batch_wordings_are_the_lines_mp_send_approved_prints() {
    assert_eq!(send_approved_line(&all_delivered()), "✓ [sent + saved]");

    assert_eq!(
        send_approved_line(&partly_delivered()),
        "⚠ (partial: 1/2 recipients) [partly delivered, see `mp outbox list`]"
    );

    // The batch's bookkeeping warning is its own sentence, not `mp draft send`'s.
    let mut settled = all_delivered();
    settled.settle_error = Some("permission denied".to_string());
    assert_eq!(
        send_approved_line(&settled),
        "⚠ (sent but failed to update status: permission denied)"
    );

    // A draft the send guard refused is its own line, with the refusal.
    let mut refused = all_delivered();
    refused.recipients.clear();
    refused.status_line = "this draft's server copy is no longer in Drafts: it was sent or \
                           discarded on another machine"
        .to_string();
    assert_eq!(
        send_approved_line(&refused),
        "✗ this draft's server copy is no longer in Drafts: it was sent or discarded on another \
         machine"
    );

    let outcome = ApprovedOutcome {
        account: fixture::ACCOUNT.to_string(),
        results: vec![all_delivered(), partly_delivered()],
        sent: 2,
        failed: 0,
    };
    assert_eq!(
        send_approved_summary(&outcome),
        fixture::approved_summary(fixture::ACCOUNT, 2, 0)
    );
}

/// The one word a declined prompt prints, in one place, because both commands
/// print it and the parity rows compare it literally.
#[test]
fn the_cancelled_wording_is_one_constant() {
    assert_eq!(CANCELLED_LINE, fixture::CANCELLED);
}

// ---------------------------------------------------------------------------
// 7. Parity: `mp draft send`
// ---------------------------------------------------------------------------

/// `mp draft send` without a selector has nothing to send: a usage error, now
/// that the invitation it once sent without one is `mp event create`'s
/// (PERSO-437).
#[test]
fn mp_send_without_a_selector_is_a_usage_error() {
    let slice = Slice::start();
    let out = slice.routed(&["draft", "send"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("<SELECTOR>"), "{}", stderr(&out));
    assert!(
        stdout(&out).is_empty(),
        "previewed something it could not resolve:\n{}",
        stdout(&out)
    );
}

/// A draft nothing resolves to, an account nothing configures, and a selector
/// naming the other account: three refusals, three sets of bytes.
#[test]
fn mp_send_refuses_what_it_cannot_resolve_exactly_as_before() {
    let slice = Slice::start();
    for args in [
        vec!["draft", "send", fixture::UNKNOWN_DRAFT],
        vec![
            "draft",
            "send",
            "-A",
            fixture::UNKNOWN_ACCOUNT,
            fixture::VALID,
        ],
        vec![
            "draft",
            "send",
            &fixture::selector(fixture::OTHER_ACCOUNT, fixture::BETA_DRAFT),
        ],
    ] {
        let out = slice.both(&args);
        assert_eq!(
            out.status.code(),
            Some(1),
            "`mp {}` must refuse:\n{}",
            args.join(" "),
            stderr(&out)
        );
    }
}

/// A draft that does not validate is refused after its selector is echoed and
/// before anything is built.
#[test]
fn mp_send_refuses_an_invalid_draft_exactly_as_before() {
    let slice = Slice::start();
    let args = ["draft", "send", fixture::NO_SUBJECT, "-y"];
    slice.for_each_binary(&args, |which, out| {
        assert_eq!(out.status.code(), Some(1), "{which}");
        assert!(
            stdout(out).contains(&fixture::selector(fixture::ACCOUNT, fixture::NO_SUBJECT)),
            "{which} echoes what it resolved before it refuses:\n{}",
            stdout(out)
        );
        assert!(
            !stdout(out).contains("Sending email..."),
            "{which} started a send it should have refused:\n{}",
            stdout(out)
        );
    });
}

/// The prompt, and what a closed stdin answers.
///
/// This is the whole of the `-y` contract: without it, the client previews,
/// asks, reads EOF, prints `Cancelled.` and exits 0 - and nothing crosses the
/// socket, which the unchanged outbox afterwards is the proof of.
#[test]
fn mp_send_without_yes_previews_and_cancels_exactly_as_before() {
    let slice = Slice::start();
    let selector = fixture::selector(fixture::ACCOUNT, fixture::VALID);
    let before = fixture::listed_rows(slice.root(), fixture::ACCOUNT);

    slice.for_each_binary(&["draft", "send", &selector], |which, out| {
        assert_cancelled(which, out);
        let text = stdout(out);
        assert!(
            text.contains("=== Email Draft Preview ==="),
            "{which} must preview before it asks:\n{text}"
        );
        assert!(
            text.contains(fixture::SEND_PROMPT),
            "{which} must ask:\n{text}"
        );
        assert!(
            !text.contains("Sending email..."),
            "{which} sent a message nobody confirmed:\n{text}"
        );
    });

    assert_eq!(
        fixture::listed_rows(slice.root(), fixture::ACCOUNT),
        before,
        "a declined prompt queues nothing"
    );
    assert_eq!(
        fixture::draft_status(slice.root(), fixture::ACCOUNT, "angebot.md"),
        "draft",
        "and retires nothing"
    );
}

/// The Graph transport's preview is the simplified block, not the draft
/// preview, and it is still followed by the same prompt and the same
/// cancellation.
#[test]
fn mp_send_over_graph_previews_the_simplified_block_exactly_as_before() {
    let slice = Slice::start();
    let args = [
        "draft",
        "send",
        "-A",
        fixture::GRAPH_ACCOUNT,
        &fixture::selector(fixture::GRAPH_ACCOUNT, fixture::GRAPH_DRAFT),
    ];
    slice.for_each_binary(&args, |which, out| {
        assert_cancelled(which, out);
        let text = stdout(out);
        assert!(
            text.contains("--- Email Preview ---"),
            "{which} prints the Graph preview:\n{text}"
        );
        assert!(
            !text.contains("=== Email Draft Preview ==="),
            "{which} printed the SMTP preview for a Graph account:\n{text}"
        );
    });
}

// ---------------------------------------------------------------------------
// 7b. Parity: `mp event create` on an account without a server calendar,
//     the oracle's `send --invite` (PERSO-437)
// ---------------------------------------------------------------------------

/// `mp event create` from a Graph account without a server calendar: `ANO-4`,
/// byte for byte with the oracle's `send --invite`, with nothing previewed
/// and nothing sent, before the missing attendee of the first run is looked
/// at. The oracle's sentence named its own `mp send --invite`; the harness
/// maps it to today's wording ([`support::parity::todays_command_names`]),
/// the one rewording of the move.
#[test]
fn mp_event_create_by_mail_refuses_a_graph_account() {
    let slice = Slice::start();
    let base = [
        "event",
        "create",
        "-A",
        fixture::GRAPH_ACCOUNT,
        "--summary",
        "Planning",
        "--start",
        "2026-07-20T14:00",
        "--duration",
        "1h",
    ];
    let mut complete = base.to_vec();
    complete.extend(["--to", fixture::TO, "-y"]);
    for args in [base.to_vec(), complete] {
        slice.for_each_binary(&args, |which, out| {
            assert_refused(out, fixture::GRAPH_INVITE_REFUSAL);
            assert!(
                stdout(out).is_empty(),
                "{which} previewed an invitation it refuses to send:\n{}",
                stdout(out)
            );
        });
    }
}

/// The invitation's own refusals: an empty summary and no attendee in the
/// daemon's words; no summary, no start and both ends at once as clap's
/// usage errors, which `event create`'s flags make them.
#[test]
fn mp_event_create_by_mail_refuses_an_incomplete_invitation() {
    let slice = Slice::start();
    let account = fixture::SMTP_ACCOUNT;
    let timed = ["--start", "2026-07-20T14:00", "--duration", "1h"];
    let run = |extra: &[&str]| {
        let mut args = vec!["event", "create", "-A", account];
        args.extend(extra);
        let out = slice.routed(&args);
        assert!(
            stdout(&out).is_empty(),
            "`mp {}` previewed an invitation it refuses:\n{}",
            args.join(" "),
            stdout(&out)
        );
        out
    };

    let mut empty_summary = vec!["--summary", " ", "--to", fixture::TO];
    empty_summary.extend(timed);
    assert_refused(&run(&empty_summary), fixture::INVITE_NEEDS_A_SUBJECT);
    let mut nobody = vec!["--summary", "Planning"];
    nobody.extend(timed);
    assert_refused(&run(&nobody), fixture::INVITE_NEEDS_A_RECIPIENT);

    let mut no_summary = vec!["--to", fixture::TO];
    no_summary.extend(timed);
    let no_start = ["--summary", "Planning", "--to", fixture::TO];
    let mut both_ends = vec!["--summary", "Planning", "--to", fixture::TO];
    both_ends.extend(timed);
    both_ends.extend(["--end", "2026-07-20T15:00"]);
    for (args, flag) in [
        (&no_summary[..], "--summary"),
        (&no_start[..], "--start"),
        (&both_ends[..], "--duration"),
    ] {
        let out = run(args);
        assert_eq!(out.status.code(), Some(2), "a clap usage error: {args:?}");
        assert!(stderr(&out).contains(flag), "{}", stderr(&out));
    }
}

/// The server calendar's flags on an account without one are refused by
/// name before anything is previewed (PERSO-437).
#[test]
fn mp_event_create_by_mail_refuses_the_server_calendar_flags() {
    let slice = Slice::start();
    let out = slice.routed(&[
        "event",
        "create",
        "-A",
        fixture::SMTP_ACCOUNT,
        "--summary",
        "Planning",
        "--start",
        "2026-07-20T14:00",
        "--duration",
        "1h",
        "--to",
        fixture::TO,
        "--teams",
        "--show-as",
        "free",
    ]);
    assert_refused(
        &out,
        &format!(
            "{} has no server calendar, so mp event create mails the invitation (iMIP), which \
             takes no --teams, --show-as: they are for an event in a server calendar",
            fixture::SMTP_ACCOUNT
        ),
    );
    assert!(stdout(&out).is_empty(), "{}", stdout(&out));
}

/// A complete invitation over an SMTP account: the preview, the prompt, the
/// cancellation - and the `UID:` line masked, because `invite::generate_uid`
/// mints it per run. The oracle runs it as `send --invite` with `--subject`
/// and `--description`.
///
/// That mask is one of the two in this file and it removes one line. What is
/// left - the summary, the organizer, the attendee list, the resolved times,
/// the prompt, the exit code - is compared literally.
#[test]
fn mp_event_create_by_mail_previews_and_cancels_with_the_uid_masked() {
    let slice = Slice::start();
    let args = [
        "event",
        "create",
        "-A",
        fixture::SMTP_ACCOUNT,
        "--to",
        fixture::TO,
        "--summary",
        "Planning",
        "--start",
        "2026-07-20T14:00",
        "--duration",
        "1h30m",
        "--location",
        "Room 1",
        "--body",
        "Agenda",
    ];
    let routed = slice.routed(&args);
    let direct = slice.oracle(&args);

    assert_byte_identical(&mask_uid(&routed), &mask_uid(&direct));
    assert_cancelled("routed", &routed);

    let text = stdout(&routed);
    assert!(
        text.contains("--- Invite Preview ---"),
        "the invitation is previewed:\n{text}"
    );
    assert!(
        text.contains(fixture::INVITE_PROMPT),
        "and then asked about:\n{text}"
    );
    assert!(
        text.lines()
            .any(|line| line.trim_start().starts_with("UID:")),
        "the masked line was really there:\n{text}"
    );
}

/// An all-day invitation previews its dates, not a UTC instant, and asks for
/// no `--end` or `--duration`. Routed only: the oracle predates the form.
#[test]
fn mp_event_create_by_mail_previews_an_all_day_event_by_its_dates() {
    let slice = Slice::start();
    let base = [
        "event",
        "create",
        "-A",
        fixture::SMTP_ACCOUNT,
        "--to",
        fixture::TO,
        "--summary",
        "Kita closed",
        "--start",
        "2026-12-24",
    ];

    let single = slice.routed(&base);
    assert_cancelled("single day", &single);
    let text = stdout(&single);
    assert!(
        text.contains("When: 2026-12-24 (all day)"),
        "a single all-day date:\n{text}"
    );
    assert!(!text.contains("T00:00"), "no instant:\n{text}");
    assert!(!text.contains("Sequence:"), "a new invitation:\n{text}");

    let mut range_args = base.to_vec();
    range_args.extend(["--end", "2027-01-08"]);
    let range = slice.routed(&range_args);
    assert_cancelled("range", &range);
    let text = stdout(&range);
    assert!(
        text.contains("When: 2026-12-24  \u{2192}  2027-01-08 (all day, 16 days)"),
        "an inclusive range:\n{text}"
    );

    let mut flagged = base.to_vec();
    flagged.push("--all-day");
    let flagged = slice.routed(&flagged);
    assert_cancelled("--all-day", &flagged);
    assert!(
        stdout(&flagged).contains("When: 2026-12-24 (all day)"),
        "{}",
        stdout(&flagged)
    );
}

/// `--zone` reads a wall-clock time in the zone named, as it does for a
/// server event: 14:00 in New York is 18:00 UTC in July.
#[test]
fn mp_event_create_by_mail_reads_its_times_in_the_zone() {
    let slice = Slice::start();
    let out = slice.routed(&[
        "event",
        "create",
        "-A",
        fixture::SMTP_ACCOUNT,
        "--to",
        fixture::TO,
        "--summary",
        "Planning",
        "--start",
        "2026-07-20T14:00",
        "--duration",
        "1h",
        "--zone",
        "America/New_York",
    ]);
    assert_cancelled("zone", &out);
    let text = stdout(&out);
    assert!(
        text.contains("When: 2026-07-20T18:00:00+00:00  \u{2192}  2026-07-20T19:00:00+00:00"),
        "{text}"
    );
}

/// `--uid` and `--sequence` preview the update the user asked for: the UID
/// named, not a fresh one, and the sequence beside it. `--sequence` alone is
/// a usage error, since an update with a fresh UID would be a new event.
#[test]
fn mp_event_create_by_mail_previews_an_update_with_its_uid_and_sequence() {
    let slice = Slice::start();
    let args = [
        "event",
        "create",
        "-A",
        fixture::SMTP_ACCOUNT,
        "--to",
        fixture::TO,
        "--summary",
        "Kita closed",
        "--start",
        "2026-12-24",
        "--uid",
        "earlier-uid@example.com",
        "--sequence",
        "2",
    ];
    let out = slice.routed(&args);
    assert_cancelled("update", &out);
    let text = stdout(&out);
    assert!(
        text.contains("UID: earlier-uid@example.com"),
        "the UID named:\n{text}"
    );
    assert!(
        text.contains("Sequence: 2 (update of the invitation with this UID)"),
        "and its sequence:\n{text}"
    );

    let without_uid = slice.routed(&[
        "event",
        "create",
        "-A",
        fixture::SMTP_ACCOUNT,
        "--to",
        fixture::TO,
        "--summary",
        "Kita closed",
        "--start",
        "2026-12-24",
        "--sequence",
        "2",
    ]);
    assert_eq!(without_uid.status.code(), Some(2), "a clap usage error");
    assert!(
        stderr(&without_uid).contains("--uid"),
        "{}",
        stderr(&without_uid)
    );
}

/// `mp event create -y` on an account without a server calendar puts the
/// iMIP `REQUEST` on the wire, each flag where `send --invite`'s put it: the
/// summary as the subject and `SUMMARY`, `--body` as `DESCRIPTION`, `--cc`
/// on the Cc line and as an attendee, `--uid` and `--sequence` as given
/// (PERSO-437).
#[test]
fn mp_event_create_by_mail_sends_the_invitation_on_the_wire() {
    let slice = Slice::wired(|_| {});
    let out = slice.routed(&[
        "event",
        "create",
        "-A",
        fixture::ACCOUNT,
        "--to",
        fixture::TO,
        "--cc",
        "carol@example.com",
        "--summary",
        "Planning",
        "--start",
        "2026-07-20T14:00:00Z",
        "--duration",
        "1h30m",
        "--location",
        "Room 1",
        "--body",
        "Agenda",
        "--no-signature",
        "--uid",
        "perso-437@example.com",
        "--sequence",
        "1",
        "-y",
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout(&out),
        stderr(&out)
    );
    let deliveries = slice.wire().smtp.deliveries();
    let invitation = deliveries
        .iter()
        .map(|delivery| String::from_utf8_lossy(&delivery.data).into_owned())
        .find(|data| data.contains("METHOD:REQUEST"))
        .unwrap_or_else(|| panic!("no invitation reached the server: {deliveries:?}"))
        // The long `ATTENDEE` lines are folded twice, by quoted-printable's
        // soft breaks and by RFC 5545's: join both so each reads whole.
        .replace("=\r\n", "")
        .replace("\r\n ", "");
    for line in [
        "Subject: Planning\r\n",
        "Cc: carol@example.com\r\n",
        "UID:perso-437@example.com\r\n",
        "SEQUENCE:1\r\n",
        "SUMMARY:Planning\r\n",
        "DTSTART:20260720T140000Z\r\n",
        "DTEND:20260720T153000Z\r\n",
        "LOCATION:Room 1\r\n",
        "DESCRIPTION:Agenda\r\n",
        "ROLE=3DREQ-PARTICIPANT;RSVP=3DTRUE:mailto:bob@example.com\r\n",
        "ROLE=3DREQ-PARTICIPANT;RSVP=3DTRUE:mailto:carol@example.com\r\n",
    ] {
        assert!(invitation.contains(line), "{line:?} in:\n{invitation}");
    }
}

/// `mp event create` by mail run again with the transaction id of the first run
/// mails nothing more and reports what the first run did.
#[test]
fn mp_event_create_by_mail_rerun_with_its_transaction_id_mails_once() {
    let slice = Slice::wired(|_| {});
    let create = [
        "event",
        "create",
        "-A",
        fixture::ACCOUNT,
        "--to",
        fixture::TO,
        "--summary",
        "Planning",
        "--start",
        "2026-07-20T14:00:00Z",
        "--duration",
        "1h",
        "--transaction-id",
        "mp-rerun",
        "-y",
    ];
    for run in ["first", "rerun"] {
        let out = slice.routed(&create);
        assert_eq!(out.status.code(), Some(0), "{run}: {}", stderr(&out));
        assert!(
            stdout(&out).contains(fixture::TO),
            "{run}: {}",
            stdout(&out)
        );
        assert_eq!(invitations(&slice), 1, "{run}");
    }
}

// ---------------------------------------------------------------------------
// 8. Parity: `mp draft send-approved`
// ---------------------------------------------------------------------------

/// An account with nothing approved: one line, exit 0, no summary claiming a
/// batch that never ran.
#[test]
fn mp_send_approved_over_an_empty_batch_matches_exactly() {
    let slice = Slice::start();
    slice.for_each_binary(
        &["draft", "send-approved", "-A", fixture::OTHER_ACCOUNT],
        |which, out| {
            assert_eq!(out.status.code(), Some(0), "{which}: nothing to do is fine");
            assert!(
                stdout(out).contains(&fixture::no_approved_drafts(fixture::OTHER_ACCOUNT)),
                "{which} says why it did nothing:\n{}",
                stdout(out)
            );
            assert!(
                !stdout(out).contains("Summary"),
                "{which} summarised a batch it never ran:\n{}",
                stdout(out)
            );
        },
    );
}

/// The batch listing, the prompt and the cancellation, and the drafts still
/// approved afterwards.
#[test]
fn mp_send_approved_without_yes_lists_and_cancels_exactly_as_before() {
    let slice = Slice::start();
    slice.for_each_binary(&["draft", "send-approved"], |which, out| {
        assert_cancelled(which, out);
        let text = stdout(out);
        assert!(
            text.contains("approved email(s) found:"),
            "{which} lists the batch first:\n{text}"
        );
        assert!(
            text.contains("freigabe.md -> ivana@example.com"),
            "{which} names the file and the recipient, and nothing else about the path:\n{text}"
        );
    });

    assert_eq!(
        fixture::draft_status(slice.root(), fixture::ACCOUNT, "freigabe.md"),
        "approved",
        "a declined prompt retires nothing"
    );
}

/// `--all-accounts` walks the configured accounts in configuration order and
/// keeps going past the ones with nothing to send.
#[test]
fn mp_send_approved_all_accounts_walks_them_in_configuration_order() {
    let slice = Slice::start();
    slice.for_each_binary(
        &["draft", "send-approved", "--all-accounts"],
        |which, out| {
            let text = stdout(out);
            let mut at = 0usize;
            for account in [fixture::OTHER_ACCOUNT, fixture::STORELESS_ACCOUNT] {
                let line = fixture::no_approved_drafts(account);
                let found = text[at..].find(&line).unwrap_or_else(|| {
                    panic!("{which}: {account} was not walked in configuration order:\n{text}")
                });
                at += found + line.len();
            }
        },
    );
}

/// The pre-daemon global signature flags, offered since 2026-10-22 only by the
/// commands that write a signature.
const SCOPED_SIGNATURE_FLAGS: [&str; 2] = ["-s, --signature <SIGNATURE>", "--no-signature"];

/// The oracle's `mp send --invite` flags and what `mp event create --help`
/// lists for each now (PERSO-437); `--invite` itself is the command.
const INVITE_FLAGS_MOVED: [(&str, Option<&str>); 9] = [
    ("--invite", None),
    ("--to <TO>", Some("--to <ADDR>")),
    ("--cc <CC>", Some("--cc <ADDR>")),
    ("--subject <SUBJECT>", Some("--summary <TEXT>")),
    ("--start <START>", Some("--start <WHEN>")),
    ("--end <END>", Some("--end <WHEN>")),
    ("--duration <DURATION>", Some("--duration <D>")),
    ("--location <LOCATION>", Some("--location <TEXT>")),
    ("--description <DESCRIPTION>", Some("--body <TEXT>")),
];

/// The subcommand helps still offer every flag the pre-daemon binary did.
///
/// This is where `-y`, `--all-accounts` and the invitation's eight flags are
/// pinned as a flag set: `tests/cli_help_snapshot.rs` covers
/// `mp --help`, which never shows a subcommand's arguments. The help prose is
/// no longer frozen (the post-cutover divergences in
/// `docs/baselines/pre-daemon/README.md`), and the living pin on the wording is
/// `tests/cli_help_snapshot.rs`, so this compares only the flag spellings: the
/// oracle's set must be a subset of this binary's.
///
/// The invitation left `mp draft send` for `mp event create` (PERSO-437): its
/// flags must be in that command's help, under the names [`INVITE_FLAGS_MOVED`]
/// gives them.
#[test]
fn the_subcommand_helps_keep_the_pre_daemon_flag_set() {
    /// The `-y, --yes` part of each option line, before the two-space gap
    /// that starts its description.
    fn flags(help: &str) -> std::collections::BTreeSet<String> {
        help.lines()
            .map(str::trim_start)
            .filter(|line| line.starts_with('-'))
            .map(|line| line.split("  ").next().unwrap_or(line).to_string())
            .collect()
    }

    let slice = Slice::start();
    let create = slice.routed(&["event", "create", "--help"]);
    assert_eq!(create.status.code(), Some(0), "`mp event create --help`");
    let create = flags(&stdout(&create));
    for flag in ["-s, --signature <NAME>", "--no-signature", "-y, --yes"] {
        assert!(create.contains(flag), "`mp event create` offers {flag}");
    }
    for args in [
        vec!["draft", "send", "--help"],
        vec!["draft", "send-approved", "--help"],
        vec!["outbox", "--help"],
        vec!["outbox", "retry", "--help"],
    ] {
        let command = args.join(" ");
        let routed = slice.routed(&args);
        let direct = slice.oracle(&args);
        assert_eq!(routed.status.code(), Some(0), "`mp {command}`");
        assert_eq!(direct.status.code(), Some(0), "oracle `mp {command}`");
        let ours = flags(&stdout(&routed));
        let theirs = flags(&stdout(&direct));
        assert!(
            theirs.len() > 2,
            "the oracle's `mp {command}` lists its flags"
        );
        // `-s` and `--no-signature` left every command but the ones that
        // write a signature (decided 2026-10-22), `mp event create` among them
        // since the invitation moved there.
        let moved = |flag: &str| -> bool {
            command == "draft send --help"
                && INVITE_FLAGS_MOVED
                    .iter()
                    .find(|(old, _)| *old == flag)
                    .is_some_and(|(_, new)| new.is_none_or(|new| create.contains(new)))
        };
        let missing: Vec<&String> = theirs
            .difference(&ours)
            .filter(|flag| !SCOPED_SIGNATURE_FLAGS.contains(&flag.as_str()))
            .filter(|flag| !moved(flag))
            .collect();
        assert!(
            missing.is_empty(),
            "`mp {command}` lost pre-daemon flags {missing:?}\n{}",
            stdout(&routed)
        );
    }
}

// ---------------------------------------------------------------------------
// 9. Parity: `mp outbox`
// ---------------------------------------------------------------------------

/// Every row shape in one listing: never-submitted, parked, partly delivered
/// and appending, plus the counts line under them.
#[test]
fn mp_outbox_list_renders_every_row_shape_exactly_as_before() {
    let slice = Slice::start();
    slice.for_each_binary(&["outbox", "list"], |which, out| {
        assert_eq!(out.status.code(), Some(0), "{which}");
        let text = stdout(out);
        for needle in [
            fixture::QUEUED_MID,
            fixture::FAILED_MID,
            fixture::PARTIAL_MID,
            fixture::APPENDING_MID,
            "never submitted; the next sync sends it",
            "never delivered to:",
            "partly delivered",
        ] {
            assert!(
                text.contains(needle),
                "{which} is missing {needle:?}:\n{text}"
            );
        }
    });
}

/// An account with no store, and one whose outbox has nothing to say: two
/// sentences, both exit 0.
#[test]
fn mp_outbox_list_of_an_empty_account_matches_exactly() {
    let slice = Slice::start();
    slice.for_each_binary(
        &["outbox", "list", "-A", fixture::STORELESS_ACCOUNT],
        |which, out| {
            assert_eq!(out.status.code(), Some(0), "{which}");
            assert!(
                stdout(out).contains(&fixture::never_queued_line(fixture::STORELESS_ACCOUNT)),
                "{which}:\n{}",
                stdout(out)
            );
        },
    );

    slice.for_each_binary(
        &["outbox", "list", "-A", fixture::OTHER_ACCOUNT],
        |which, out| {
            assert_eq!(out.status.code(), Some(0), "{which}");
            assert!(
                stdout(out).contains(&fixture::outbox_clear_line(fixture::OTHER_ACCOUNT)),
                "{which}:\n{}",
                stdout(out)
            );
        },
    );
}

/// `mp outbox list --json` prints the daemon's `OutboxListing` and nothing
/// else on stdout, for an account that has never queued anything too.
#[test]
fn mp_outbox_list_json_prints_the_listing_as_json() {
    let slice = Slice::start();
    let out = slice.routed(&["outbox", "list", "--json"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let listing: Value = serde_json::from_str(&stdout(&out))
        .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", stdout(&out)));
    assert_eq!(listing["account"], fixture::ACCOUNT);
    assert_eq!(listing["ever_used"], true);
    assert!(listing["counts"].is_object(), "{listing}");
    let rows = listing["rows"].as_array().expect("a rows array");
    let mids: Vec<&str> = rows
        .iter()
        .filter_map(|r| r["message_id"].as_str())
        .collect();
    for mid in [
        fixture::QUEUED_MID,
        fixture::FAILED_MID,
        fixture::PARTIAL_MID,
    ] {
        assert!(mids.contains(&mid), "{mid} missing from {mids:?}");
    }
    assert!(rows.iter().all(|r| r["id"].is_i64()), "{listing}");

    let out = slice.routed(&["outbox", "list", "--json", "-A", fixture::STORELESS_ACCOUNT]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let listing: Value = serde_json::from_str(&stdout(&out))
        .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {}", stdout(&out)));
    assert_eq!(listing["ever_used"], false);
    assert_eq!(listing["rows"], json!([]));
}

/// A row id nothing holds: the refusal, and no row touched either way.
#[test]
fn mp_outbox_of_an_unknown_row_refuses_exactly_as_before() {
    let mut slice = Slice::start();
    let id = fixture::UNKNOWN_ROW.to_string();
    let out = slice.both_mutating(&["outbox", "discard", &id], |root| {
        fixture::listed_rows(root, fixture::ACCOUNT)
    });
    assert_refused(&out, &fixture::no_such_row(fixture::UNKNOWN_ROW));
}

/// `mp outbox discard`: the sentence, the row gone, and the same row gone on
/// both sides.
///
/// The one mutating parity row of this file. The fixture is restored between
/// the two binaries and the resulting row list is compared, because bytes
/// alone would let a routed discard print the right sentence about the wrong
/// row.
#[test]
fn mp_outbox_discard_drops_the_same_row_in_both_binaries() {
    let mut slice = Slice::start();
    let id = fixture::FAILED_ROW.to_string();

    let out = slice.both_mutating(&["outbox", "discard", &id], |root| {
        fixture::listed_rows(root, fixture::ACCOUNT)
    });

    assert_eq!(out.status.code(), Some(0));
    assert!(
        stdout(&out).contains(&outbox_discard_line(
            fixture::FAILED_ROW,
            fixture::FAILED_MID
        )),
        "the discard names the row and the message:\n{}",
        stdout(&out)
    );
    // `both_mutating` puts the fixture back after the second binary has run,
    // so what is asserted here is the *harness*: a comparison that left the
    // root half-discarded would silently poison every row after it.
    assert!(
        fixture::listed_rows(slice.root(), fixture::ACCOUNT).contains(&fixture::FAILED_ROW),
        "the fixture is pristine again once both binaries have had their turn"
    );
}

/// A pristine copy taken while an engine holds an account's store refuses
/// (PERSO-222): a live daemon opens and closes connections while it brings
/// accounts up, so a store's `-wal` and `-shm` sidecars come and go under the
/// walk (one vanished between the walk and the read under load), and a copy
/// of a store some process is writing is torn anyway. `both_mutating` stops
/// the daemon before it takes the copy.
#[test]
fn a_pristine_copy_refuses_while_an_engine_holds_a_store() {
    let tmp = TempDir::new().expect("a temporary send-slice root");
    fixture::seed(tmp.path());
    let lock = tmp
        .path()
        .join("accounts")
        .join(fixture::ACCOUNT)
        .join("store.lock");
    let held = mailypoppins::engine_lock::EngineLock::try_acquire_at(&lock, fixture::ACCOUNT)
        .expect("the lock file opens")
        .expect("nothing else holds a fresh root's lock");

    let taken = std::panic::catch_unwind(|| fixture::Pristine::take(tmp.path()));
    let refusal = taken
        .err()
        .expect("a copy under a live engine is refused, not taken");
    let message = refusal
        .downcast_ref::<String>()
        .cloned()
        .unwrap_or_default();
    assert!(
        message.contains("engine lock") && message.contains(fixture::ACCOUNT),
        "the refusal names the account whose store is held: {message}"
    );

    drop(held);
    fixture::Pristine::take(tmp.path());
}

/// A pristine copy waits for an engine lock that is being released instead of
/// refusing at once (PERSO-222).
///
/// `flock` belongs to the open file description, and a child forked while a
/// lock's fd is open shares that description until its `exec` closes it. Other
/// tests of this binary spawn daemons and oracles all the time, so the lock of
/// a daemon just stopped, or of a holder just dropped, can outlive its owner
/// for a moment; `take` refused in that moment in 4 of 50 runs of the binary
/// after a test of its own dropped its holder. The release
/// here comes from a thread a beat later, which is the same moment made
/// deterministic.
#[test]
fn a_pristine_copy_waits_for_an_engine_lock_being_released() {
    let tmp = TempDir::new().expect("a temporary send-slice root");
    fixture::seed(tmp.path());
    let lock = tmp
        .path()
        .join("accounts")
        .join(fixture::ACCOUNT)
        .join("store.lock");
    let held = mailypoppins::engine_lock::EngineLock::try_acquire_at(&lock, fixture::ACCOUNT)
        .expect("the lock file opens")
        .expect("nothing else holds a fresh root's lock");

    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        drop(held);
    });
    fixture::Pristine::take(tmp.path());
    release.join().expect("the releasing thread ends");
}

// ---------------------------------------------------------------------------
// 10. Determinism, and what proves routing
// ---------------------------------------------------------------------------

/// Two routed runs of the same read-only command produce the same bytes.
///
/// Only the rows that write nothing belong here; the mutating ones are
/// compared through [`Slice::both_mutating`], which is where their determinism
/// is asserted.
#[test]
fn two_routed_runs_agree() {
    let slice = Slice::start();
    for args in [
        vec!["outbox", "list"],
        vec!["outbox", "list", "-A", fixture::STORELESS_ACCOUNT],
        vec!["draft", "send"],
        vec!["draft", "send", fixture::UNKNOWN_DRAFT],
        vec!["draft", "send-approved"],
        vec!["draft", "send-approved", "-A", fixture::OTHER_ACCOUNT],
    ] {
        let first = slice.routed(&args);
        let second = slice.routed(&args);
        assert_byte_identical(&first, &second);
    }
}

/// With nothing listening and auto-start off, no command of this slice can
/// answer at all: it exits 4, the code plan section 3.0 fixes for "daemon
/// unavailable".
///
/// This is the proof `MAILYPOPPINS_DAEMON_REQUIRE` cannot give: that variable
/// is checked at the end of `main`, so a command that returned early would
/// escape it, while a command with no in-process path left cannot produce an
/// answer without a socket.
#[test]
fn no_send_command_can_still_answer_without_a_daemon() {
    let tmp = TempDir::new().expect("a temporary root");
    fixture::seed(tmp.path());

    for args in [
        vec!["draft", "send", fixture::VALID, "-y"],
        vec!["draft", "send-approved", "-y"],
        vec!["outbox", "list"],
        vec!["outbox", "retry", "2"],
        vec!["outbox", "discard", "2"],
    ] {
        let out = mp_no_daemon(&args, tmp.path());
        assert_eq!(
            out.status.code(),
            Some(EXIT_UNAVAILABLE),
            "`mp {}` answered without a daemon:\nstdout: {}\nstderr: {}",
            args.join(" "),
            stdout(&out),
            stderr(&out)
        );
    }
}

/// A run under the require gate that finds no daemon is not a run that
/// silently answered: the gate and the unavailable path agree.
#[test]
fn the_require_gate_and_the_unavailable_exit_agree() {
    let tmp = TempDir::new().expect("a temporary root");
    fixture::seed(tmp.path());

    let out = mp_command(tmp.path())
        .env(REQUIRE_ENV, "1")
        .env("MAILYPOPPINS_DAEMON_AUTOSTART", "0")
        .args(["outbox", "list"])
        .output()
        .expect("run `mp outbox list` with no daemon and the require gate on");
    assert_eq!(
        out.status.code(),
        Some(EXIT_UNAVAILABLE),
        "stdout: {}\nstderr: {}",
        stdout(&out),
        stderr(&out)
    );
}

// ---------------------------------------------------------------------------
// 11. The successful paths, over the fake servers
// ---------------------------------------------------------------------------
//
// Every test below moves the default account onto the fake SMTP and IMAP
// servers ([`Slice::wired`]), which the pre-daemon oracle has no account on.
// They are **routed-side assertions, not parity rows**, and they exist because
// without them the slice's whole success half - a message that goes out, a
// draft that is retired, a Sent copy that is filed - would be unpinned.

/// A routed `mp draft send -y` delivers, retires the draft, files the Sent copy and
/// prints the success line.
///
/// Routed side only (fake servers). What it proves is the shape of a
/// successful send end to end: the SMTP server took the message, the outbox
/// row reached `done`, the draft file is gone from `drafts/`, and the line the
/// user reads came out of the daemon's own outcome.
///
/// "Retired" is the file leaving `drafts/`, not its `status:` line being
/// rewritten. `draft::settle_sent_draft` marks the file sent and then moves it
/// into `drafts/.retired/` (#0143) whenever every recipient took the message
/// and an outbox row is behind it, because from that moment the copy that
/// matters is the server's: the durable row APPENDs it to Sent and ingest
/// reads it back, so a file left in `drafts/` would be a second, staler copy
/// showing up in `mp draft list` and the TUI with nothing left to do to it. So the
/// assertion is the pair the retirement rests on - no file in `drafts/`, and a
/// row in the outbox.
#[test]
fn a_routed_send_delivers_retires_the_draft_and_files_the_copy() {
    let slice = Slice::wired(|_| {});
    let selector = fixture::selector(fixture::ACCOUNT, fixture::APPROVED);

    let out = slice.routed(&["draft", "send", &selector, "-y"]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout(&out),
        stderr(&out)
    );

    let text = stdout(&out);
    assert!(
        text.contains("✓ Email sent successfully to all"),
        "the success line:\n{text}"
    );
    let path = fixture::drafts_dir(slice.root(), fixture::ACCOUNT).join(fixture::APPROVED_FILE);
    assert!(
        !path.exists(),
        "a fully delivered draft is retired, file and all: {} is still there",
        path.display()
    );
    let minted: Vec<i64> = fixture::all_rows(slice.root(), fixture::ACCOUNT)
        .into_iter()
        .filter(|id| !fixture::SEEDED_ROWS.contains(id))
        .collect();
    assert_eq!(
        minted.len(),
        1,
        "the send left exactly one new outbox row, which is what the retirement rests on: {minted:?}"
    );
    assert_eq!(
        fixture::row_state(slice.root(), fixture::ACCOUNT, minted[0]),
        Some(OutboxState::Done),
        "and that row is finished: SMTP took it and the Sent copy is filed"
    );

    let submitted = slice.wire().submitted_message_ids(&fixture::SEEDED_MIDS);
    // SND-09 is about *this* message's copy, counted by its Message-ID rather
    // than by the Sent folder's size: the send drains the account's outbox on
    // its way out, so the seeded row that was waiting on its APPEND
    // (`APPENDING_ROW`) files its copy in the same run and a total of two is
    // the drain doing its job.
    let mid = submitted
        .first()
        .cloned()
        .unwrap_or_else(|| panic!("the send submitted nothing"));
    assert_eq!(
        slice.wire().sent_copies_of(&mid),
        1,
        "SND-09: exactly one Sent copy, and it was filed by this send: {:?}",
        slice.wire().imap.contents(support::wire_fixture::SENT)
    );
    assert!(
        !text.contains(".sqlite3") && !text.contains("/blobs/"),
        "the outcome named a file the user cannot open:\n{text}"
    );
}

/// PERSO-317: `mp draft path` on the selector of a draft that has gone out says it
/// was already sent, instead of the "no match" that reads as a wrong selector.
///
/// Routed side only (fake servers). The send is the real one, `mp draft send -y`
/// through the daemon, so the draft ends where a sent draft really ends: marked
/// `status: sent` with its `sent_at:` and `message_id:`, and retired into
/// `drafts/.retired/`, out of the directory the drafts index scans. Those
/// retired-file facts are checked first, as preconditions: they are what a
/// "sent on <date> as <selector>" answer can be built from, and the drafts
/// index itself keeps no row for a retired draft.
#[test]
fn mp_path_on_a_sent_draft_says_it_was_already_sent() {
    let slice = Slice::wired(|_| {});
    let selector = fixture::selector(fixture::ACCOUNT, fixture::APPROVED);

    let sent = slice.routed(&["draft", "send", &selector, "-y"]);
    assert_eq!(
        sent.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout(&sent),
        stderr(&sent)
    );

    let drafts = fixture::drafts_dir(slice.root(), fixture::ACCOUNT);
    assert!(
        !drafts.join(fixture::APPROVED_FILE).exists(),
        "a fully delivered draft leaves the drafts directory"
    );
    let retired = drafts
        .join(mailypoppins::draft::RETIRED_DIR)
        .join(fixture::APPROVED_FILE);
    let record = std::fs::read_to_string(&retired)
        .unwrap_or_else(|e| panic!("the sent draft is retired to {}: {e}", retired.display()));
    for field in [
        "status: sent\n",
        "sent_at: ",
        "message_id: ",
        &format!("id: {}", fixture::APPROVED),
    ] {
        assert!(
            record.contains(field),
            "the retired draft records {field:?}:\n{record}"
        );
    }

    let out = slice.routed(&["draft", "path", &selector]);
    let err = stderr(&out);
    assert_ne!(
        out.status.code(),
        Some(0),
        "a sent draft has no path: {out:?}"
    );
    assert_eq!(stdout(&out), "", "a refusal prints no path");
    assert!(
        err.contains("already sent"),
        "the refusal says the draft was already sent:\n{err}"
    );
    assert!(
        !err.contains("no match for"),
        "a sent draft does not read as a wrong selector:\n{err}"
    );

    // When it went, from the record's own `sent_at:`, in UTC.
    let sent_at = frontmatter_value(&record, "sent_at");
    let when = chrono::DateTime::parse_from_rfc3339(&sent_at)
        .unwrap_or_else(|e| panic!("sent_at {sent_at:?} is RFC 3339: {e}"))
        .with_timezone(&chrono::Utc)
        .format("%Y-%m-%d at %H:%M UTC");
    assert!(
        err.contains(&format!(
            "{} in {}/drafts was already sent on {when}",
            fixture::APPROVED,
            fixture::ACCOUNT
        )),
        "the refusal says when the draft was sent ({when}):\n{err}"
    );
}

/// The guard beside it: a drafts selector that never named a draft keeps the
/// plain "no match", so the already-sent answer is only given to a draft that
/// really went out.
#[test]
fn mp_path_on_a_draft_that_never_existed_still_answers_no_match() {
    let slice = Slice::wired(|_| {});
    let selector = fixture::selector(fixture::ACCOUNT, fixture::UNKNOWN_DRAFT);

    let out = slice.routed(&["draft", "path", &selector]);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "a miss exits 1: {out:?}");
    assert!(
        err.contains(&format!(
            "no match for {} in the drafts index of {}/drafts",
            fixture::UNKNOWN_DRAFT,
            fixture::ACCOUNT
        )),
        "{err}"
    );
    assert!(!err.contains("already sent"), "{err}");
}

/// The SMTP server refuses [`fixture::REJECTED`] at `RCPT` for good, with
/// [`fixture::REJECTION`], and takes every other recipient.
fn refusing_the_rejected_recipient(wire: &WireServers) {
    wire.smtp.answer_for(
        fixture::REJECTED,
        SmtpStep::Rcpt,
        Some(SmtpAnswer::reply(fixture::REJECTION)),
    );
}

/// One frontmatter value of a draft record, as its line spells it with the
/// YAML quotes taken off.
fn frontmatter_value(record: &str, key: &str) -> String {
    let prefix = format!("{key}: ");
    record
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(|value| value.trim().trim_matches('"').to_string())
        .unwrap_or_else(|| panic!("the record carries {key}:\n{record}"))
}

/// `mp draft send -y` of the approved draft, then the record it retired into
/// `drafts/.retired/`, with the selector that named it.
fn send_the_approved_draft(slice: &Slice) -> (String, String) {
    let selector = fixture::selector(fixture::ACCOUNT, fixture::APPROVED);
    let sent = slice.routed(&["draft", "send", &selector, "-y"]);
    assert_eq!(
        sent.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        stdout(&sent),
        stderr(&sent)
    );
    let retired = fixture::drafts_dir(slice.root(), fixture::ACCOUNT)
        .join(mailypoppins::draft::RETIRED_DIR)
        .join(fixture::APPROVED_FILE);
    let record = std::fs::read_to_string(&retired)
        .unwrap_or_else(|e| panic!("the sent draft is retired to {}: {e}", retired.display()));
    assert!(record.contains("status: sent\n"), "{record}");
    (selector, record)
}

/// The store's rows for `message_id` that sit in a sent mailbox.
fn stored_sent_copies(root: &Path, message_id: &str) -> Vec<String> {
    let store = fixture::store(root, fixture::ACCOUNT);
    mailypoppins::store::read::find_by_message_id(&store, fixture::ACCOUNT, message_id)
        .expect("the store answers a Message-ID lookup")
        .into_iter()
        .filter(|row| mailypoppins::reconcile::is_sent_copy(&row.mailbox))
        .map(|row| row.mailbox)
        .collect()
}

/// PERSO-317, the copy found: a send whose APPEND the server took finishes its
/// outbox row, and finishing it ingests the sent copy into the store's `sent`
/// mailbox (`outbox::finish_done`). So the refusal names that copy by its
/// selector, and `mp mail show` reads it; the daemon's `-32602` carries the same
/// facts as fields.
///
/// Routed side only (fake servers, APPEND acknowledged).
#[tokio::test]
async fn a_sent_draft_whose_copy_is_stored_names_the_copy_mp_show_reads() {
    let slice = Slice::wired(|_| {});
    let (selector, record) = send_the_approved_draft(&slice);
    let sent_at = frontmatter_value(&record, "sent_at");
    let message_id = frontmatter_value(&record, "message_id");
    assert_eq!(
        stored_sent_copies(slice.root(), &message_id),
        vec!["sent".to_string()],
        "the send ingested its copy into the store's sent mailbox"
    );

    let out = slice.routed(&["draft", "path", &selector]);
    let err = stderr(&out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "a sent draft has no path: {out:?}"
    );
    let prefix = format!("; its sent copy is mp://{}/sent/", fixture::ACCOUNT);
    let copy = err
        .find(&prefix)
        .map(|at| &err[at + "; its sent copy is ".len()..])
        .and_then(|rest| rest.split(',').next())
        .unwrap_or_else(|| panic!("the refusal names the sent copy by its selector:\n{err}"))
        .to_string();
    assert!(
        !err.contains("Message-ID"),
        "a stored copy is named by its selector, not its Message-ID:\n{err}"
    );

    let shown = slice.routed(&["mail", "show", &copy]);
    assert_eq!(
        shown.status.code(),
        Some(0),
        "`mp mail show {copy}` reads the sent copy:\nstdout: {}\nstderr: {}",
        stdout(&shown),
        stderr(&shown)
    );
    assert!(
        stdout(&shown).contains("Freigabe"),
        "and it is the message that went out:\n{}",
        stdout(&shown)
    );

    let mut conn = slice.connect().await;
    let refused = call_err(
        &mut conn,
        "draft.path",
        json!({"account": fixture::ACCOUNT, "selector": selector}),
    )
    .await;
    assert_eq!(refused.code, INVALID_PARAMS);
    assert_eq!(
        data_of(&refused),
        &json!({
            "account": fixture::ACCOUNT,
            "id": fixture::APPROVED,
            "status": "sent",
            "sent_at": sent_at,
            "message_id": message_id,
            "sent_copy": copy,
        })
    );
}

/// PERSO-340: a Sent folder that holds a second copy of the message that went
/// out names the sent copy by its own selector, UID included, so `mp mail show`
/// reads it; the bare selector names both copies and is refused as ambiguous.
///
/// Routed side only (fake servers, APPEND acknowledged).
#[tokio::test]
async fn a_sent_copy_beside_a_second_one_is_named_by_its_own_uid() {
    let slice = Slice::wired(|_| {});
    let (selector, record) = send_the_approved_draft(&slice);
    let message_id = frontmatter_value(&record, "message_id");
    let store = fixture::store(slice.root(), fixture::ACCOUNT);
    let copy = mailypoppins::store::read::find_by_message_id(&store, fixture::ACCOUNT, &message_id)
        .expect("the store answers a Message-ID lookup")
        .into_iter()
        .find(|row| row.mailbox == "sent")
        .expect("the send ingested its copy into the store's sent mailbox");
    support::read_fixture::ingest_copy_of(
        slice.root(),
        fixture::ACCOUNT,
        "sent",
        copy.uid + 100,
        &copy.message_id,
    );
    let expected = format!(
        "{}/{}",
        mailypoppins::selector::Selector::for_message(fixture::ACCOUNT, &copy),
        copy.uid
    );

    let out = slice.routed(&["draft", "path", &selector]);
    let err = stderr(&out);
    assert!(
        err.contains(&format!(
            "; its sent copy is {expected}, which `mp mail show` reads"
        )),
        "the refusal names the sent copy by its own selector, {expected}:\n{err}"
    );
    let shown = slice.routed(&["mail", "show", &expected]);
    assert_eq!(
        shown.status.code(),
        Some(0),
        "`mp mail show {expected}` reads the sent copy:\nstdout: {}\nstderr: {}",
        stdout(&shown),
        stderr(&shown)
    );

    let mut conn = slice.connect().await;
    let refused = call_err(
        &mut conn,
        "draft.path",
        json!({"account": fixture::ACCOUNT, "selector": selector}),
    )
    .await;
    assert_eq!(data_of(&refused)["sent_copy"], json!(expected));
}

/// PERSO-317, the copy not found: a send whose APPEND the server refused has
/// delivered every recipient, so the draft is retired as sent, but its outbox
/// row waits on the APPEND and the store holds no sent copy yet. The refusal
/// then names the `Message-ID` it went out with, and the daemon's `-32602`
/// carries `sent_copy: null`.
///
/// Routed side only (fake servers, APPEND refused).
#[tokio::test]
async fn a_sent_draft_whose_copy_is_not_stored_names_its_message_id() {
    let slice = Slice::wired(|wire| {
        wire.imap
            .refuse("APPEND", Some("NO [SERVERBUG] the Sent folder refused it"))
    });
    let (selector, record) = send_the_approved_draft(&slice);
    let sent_at = frontmatter_value(&record, "sent_at");
    let message_id = frontmatter_value(&record, "message_id");
    assert_eq!(
        stored_sent_copies(slice.root(), &message_id),
        Vec::<String>::new(),
        "a refused APPEND leaves no sent copy in the store"
    );

    let out = slice.routed(&["draft", "path", &selector]);
    let err = stderr(&out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "a sent draft has no path: {out:?}"
    );
    assert!(
        err.contains(&format!("; it went out as Message-ID {message_id}")),
        "the refusal names the Message-ID it went out with:\n{err}"
    );
    assert!(
        !err.contains("/sent/"),
        "no selector names a copy the store does not hold:\n{err}"
    );

    let mut conn = slice.connect().await;
    let refused = call_err(
        &mut conn,
        "draft.path",
        json!({"account": fixture::ACCOUNT, "selector": selector}),
    )
    .await;
    assert_eq!(refused.code, INVALID_PARAMS);
    assert_eq!(
        data_of(&refused),
        &json!({
            "account": fixture::ACCOUNT,
            "id": fixture::APPROVED,
            "status": "sent",
            "sent_at": sent_at,
            "message_id": message_id,
            "sent_copy": null,
        })
    );
}

/// A draft discarded rather than sent is retired into `drafts/.retired/` too,
/// but with its own status, so its selector keeps the plain "no match": only a
/// sent record answers "already sent".
#[test]
fn mp_path_on_a_discarded_draft_still_answers_no_match() {
    let slice = Slice::wired(|_| {});
    let made = slice.routed(&["draft", "new", "verworfen"]);
    assert_eq!(made.status.code(), Some(0), "{}", stderr(&made));
    let selector = stdout(&made).trim().to_string();
    let id = selector
        .rsplit('/')
        .next()
        .expect("`mp draft new` prints the draft's selector")
        .to_string();

    let discarded = slice.routed(&["draft", "delete", &selector]);
    assert_eq!(discarded.status.code(), Some(0), "{}", stderr(&discarded));
    let retired =
        fixture::drafts_dir(slice.root(), fixture::ACCOUNT).join(mailypoppins::draft::RETIRED_DIR);
    let records: Vec<String> = std::fs::read_dir(&retired)
        .unwrap_or_else(|e| panic!("the discard retires into {}: {e}", retired.display()))
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter(|record| record.contains(&format!("id: {id}\n")))
        .collect();
    assert_eq!(
        records.len(),
        1,
        "the discarded draft is retired, not deleted"
    );
    assert!(
        !records[0].contains("status: sent"),
        "and it was not sent:\n{}",
        records[0]
    );

    let out = slice.routed(&["draft", "path", &selector]);
    let err = stderr(&out);
    assert_eq!(out.status.code(), Some(1), "a miss exits 1: {out:?}");
    assert!(
        err.contains(&format!(
            "no match for {id} in the drafts index of {}/drafts",
            fixture::ACCOUNT
        )),
        "{err}"
    );
    assert!(!err.contains("already sent"), "{err}");
}

/// The CLI send path does not wait out the undo-send hold.
///
/// Routed side only (fake servers). `SND-04`'s default is twenty seconds and
/// `ANO-7` records that `mp draft send` bypasses it; Phase 6 moves the hold into the
/// daemon and must keep that true, so the bound is asserted rather than
/// assumed.
#[test]
fn a_routed_send_delivers_without_waiting_out_a_hold() {
    let slice = Slice::wired(|_| {});
    let selector = fixture::selector(fixture::ACCOUNT, fixture::APPROVED);

    let start = Instant::now();
    let out = slice.routed(&["draft", "send", &selector, "-y"]);
    let elapsed = start.elapsed();

    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(
        elapsed < Duration::from_secs(HOLD_SECS / 2),
        "`mp draft send -y` took {elapsed:?}, which is long enough to have waited out a hold"
    );
}

/// `SND-08` end to end: a server that refuses one recipient produces a partly
/// delivered row, a warning rather than a failure, and a listing an operator
/// can act on.
///
/// Routed side only (fake servers). The refused address is
/// [`fixture::REJECTED`], which the fixture puts on the approved draft's `cc:`
/// line for exactly this row: a draft with one recipient is delivered whole or
/// refused whole, and "partly" needs two.
#[test]
fn a_routed_send_whose_recipient_is_refused_is_partly_delivered() {
    let slice = Slice::wired(refusing_the_rejected_recipient);

    let selector = fixture::selector(fixture::ACCOUNT, fixture::APPROVED);
    let out = slice.routed(&["draft", "send", &selector, "-y"]);

    assert_eq!(
        out.status.code(),
        Some(0),
        "a message that went out to somebody is not a failed command:\n{}",
        stderr(&out)
    );
    assert!(
        stdout(&out).contains("⚠ Partial send:"),
        "SND-08 is a warning:\n{}",
        stdout(&out)
    );

    let listing = slice.routed(&["outbox", "list"]);
    assert!(
        stdout(&listing).contains(&format!("never delivered to: {}", fixture::REJECTED)),
        "the operator is told who never got it:\n{}",
        stdout(&listing)
    );
}

/// A routed `mp outbox retry` re-arms the parked row, drains it and reports
/// both the new state and the copies it filed.
///
/// Routed side only (fake servers).
#[test]
fn a_routed_outbox_retry_rearms_and_drains_the_parked_row() {
    let slice = Slice::wired(|_| {});
    let id = fixture::FAILED_ROW.to_string();

    let out = slice.routed(&["outbox", "retry", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let text = stdout(&out);
    assert!(
        text.contains(&format!(
            "  ↻ row {} is queued again; sending it now",
            fixture::FAILED_ROW
        )),
        "the retry says what it did:\n{text}"
    );
    assert!(
        text.contains(&format!("  ✓ row {} is now ", fixture::FAILED_ROW))
            || text.contains(&format!("  ✓ row {} is gone", fixture::FAILED_ROW)),
        "and what became of the row:\n{text}"
    );
    assert_eq!(
        slice.wire().sent_copies_of(fixture::FAILED_MID),
        1,
        "exactly one copy in Sent for the row that was retried"
    );
}

/// PERSO-237: a retried row reaches the contacts index as the retry delivers
/// it, as a live send does, rather than at the next sync or rebuild. The
/// retry drains the account's whole outbox, so every row it finished is
/// counted, once each: what a rebuild of the store then counts.
///
/// Routed side only (fake servers).
#[test]
fn a_routed_outbox_retry_counts_the_recipient_it_delivered_to() {
    let slice = Slice::wired(|_| {});
    let rebuilt = slice.routed(&["contacts", "rebuild", "-A", fixture::ACCOUNT]);
    assert_eq!(rebuilt.status.code(), Some(0), "{}", stderr(&rebuilt));
    let cache = fixture::account_dir(slice.root(), fixture::ACCOUNT).join("contacts-cache.json");
    let sent_to = || {
        let index: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&cache).expect("the cache")).unwrap();
        index["contacts"][fixture::TO]["sent_to"]
            .as_u64()
            .unwrap_or_default()
    };
    let before = sent_to();

    let id = fixture::FAILED_ROW.to_string();
    let out = slice.routed(&["outbox", "retry", &id]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    let counted = sent_to();
    assert!(counted > before, "counted as the retry delivered it");
    let again = slice.routed(&["contacts", "rebuild", "-A", fixture::ACCOUNT]);
    assert_eq!(again.status.code(), Some(0), "{}", stderr(&again));
    assert_eq!(sent_to(), counted, "what a rebuild counts, once each");
}

/// A row the resume sends was built from a draft that is still `approved`,
/// because its live send never succeeded: the resume retires that file, or
/// `mp draft send-approved` would send the message a second time (#0063 review).
///
/// Routed side only (fake servers). The parked row is made the approved
/// draft's by its envelope, which is what a live send that failed
/// ambiguously leaves.
#[test]
fn a_routed_outbox_retry_retires_the_draft_the_row_was_built_from() {
    let slice = Slice::wired(|_| {});
    let store = fixture::store(slice.root(), fixture::ACCOUNT);
    let mut row = mailypoppins::outbox::load(&store, fixture::FAILED_ROW)
        .unwrap()
        .unwrap();
    let mut envelope = row.envelope.take().unwrap();
    envelope.draft_key = Some(format!("id:{}", fixture::APPROVED));
    store
        .conn()
        .execute(
            "UPDATE outbox SET envelope = ?2 WHERE id = ?1",
            rusqlite::params![fixture::FAILED_ROW, envelope.encode()],
        )
        .unwrap();
    let path = fixture::drafts_dir(slice.root(), fixture::ACCOUNT).join(fixture::APPROVED_FILE);
    assert!(path.exists());

    let out = slice.routed(&["outbox", "retry", &fixture::FAILED_ROW.to_string()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));

    assert_eq!(
        slice.wire().sent_copies_of(fixture::FAILED_MID),
        1,
        "the retried row went out once"
    );
    assert!(
        !path.exists(),
        "the draft the resumed row was built from is retired: {} is still there",
        path.display()
    );
}

/// A draft whose newest outbox row is `done` is not sent again, even with the
/// file still `approved`: the second guard behind retiring it (#0063 review).
///
/// Routed side only (fake servers). The partly delivered seeded row, which
/// is `done`, is made the approved draft's by its envelope.
#[test]
fn a_routed_send_of_a_draft_already_sent_is_refused() {
    let slice = Slice::wired(|_| {});
    let store = fixture::store(slice.root(), fixture::ACCOUNT);
    let mut row = mailypoppins::outbox::load(&store, fixture::PARTIAL_ROW)
        .unwrap()
        .unwrap();
    assert_eq!(row.state, OutboxState::Done);
    let mut envelope = row.envelope.take().unwrap();
    envelope.draft_key = Some(format!("id:{}", fixture::APPROVED));
    store
        .conn()
        .execute(
            "UPDATE outbox SET envelope = ?2 WHERE id = ?1",
            rusqlite::params![fixture::PARTIAL_ROW, envelope.encode()],
        )
        .unwrap();

    let selector = fixture::selector(fixture::ACCOUNT, fixture::APPROVED);
    let out = slice.routed(&["draft", "send", &selector, "-y"]);
    assert_ne!(out.status.code(), Some(0), "{}", stdout(&out));
    assert!(
        stderr(&out).contains("already sent as <partial@example.com>"),
        "the refusal names the send: {}",
        stderr(&out)
    );
    assert!(
        slice.wire().untouched_but_for(&fixture::SEEDED_MIDS),
        "nothing reached the servers: {:?}",
        slice.wire().submissions()
    );
}

/// A send every recipient refused delivered nothing, so a corrected draft goes
/// out (#0063 final review): the refusal clears the submission marker, and the
/// gate's "may have reached its recipients" check does not hold the draft.
///
/// Routed side only (fake servers). The server refuses both recipients of
/// the approved draft with a 550 at `RCPT`; the file is then readdressed to
/// one it accepts, still `approved`, and sent again.
#[test]
fn a_routed_send_refused_by_every_recipient_can_be_corrected_and_sent() {
    let slice = Slice::wired(|wire| {
        for address in ["ivana@example.com", fixture::REJECTED] {
            wire.smtp.answer_for(
                address,
                SmtpStep::Rcpt,
                Some(SmtpAnswer::reply(fixture::REJECTION)),
            );
        }
    });
    let selector = fixture::selector(fixture::ACCOUNT, fixture::APPROVED);
    let seeded = [
        fixture::QUEUED_MID,
        fixture::FAILED_MID,
        fixture::PARTIAL_MID,
        fixture::APPENDING_MID,
    ];
    // What the server took of a message this test sent, the seeded rows a
    // drain may send beside it left out.
    let submits = |wire: &WireServers| -> Vec<(String, String, bool)> {
        wire.submissions()
            .into_iter()
            .filter(|(message_id, _, _)| !seeded.contains(&message_id.as_str()))
            .collect()
    };

    let first = slice.routed(&["draft", "send", &selector, "-y"]);
    let refused: Vec<String> = slice
        .wire()
        .refused_recipients()
        .into_iter()
        .map(|(address, _)| address)
        .collect();
    assert!(
        refused.iter().any(|a| a == "ivana@example.com")
            && refused.iter().any(|a| a == fixture::REJECTED)
            && submits(slice.wire()).is_empty(),
        "every recipient refused the first send: {refused:?}, {:?}\nstdout: {}\nstderr: {}",
        submits(slice.wire()),
        stdout(&first),
        stderr(&first)
    );

    let path = fixture::drafts_dir(slice.root(), fixture::ACCOUNT).join(fixture::APPROVED_FILE);
    std::fs::write(
        &path,
        support::draft_fixture::document(
            fixture::APPROVED,
            fixture::TO,
            "Freigabe",
            "approved",
            "Bereit.\n",
        ),
    )
    .unwrap();

    let second = slice.routed(&["draft", "send", &selector, "-y"]);
    assert_eq!(
        second.status.code(),
        Some(0),
        "a corrected draft whose last send reached nobody is sent:\nstdout: {}\nstderr: {}",
        stdout(&second),
        stderr(&second)
    );
    // The first send left nothing on the server, so all it holds of this
    // test's mail is the corrected send.
    let resent = submits(slice.wire());
    assert_eq!(
        resent.len(),
        1,
        "the corrected draft went out once, to its one recipient: {resent:?}"
    );
    assert_eq!(resent[0].1, fixture::TO);
    assert!(resent[0].2, "and the server took it: {resent:?}");
}

/// A retry that delivers a parked row to every recipient settles with the
/// row `done` and not partial, so a client tells it from a partly delivered
/// row, which is `done` too.
///
/// Routed side only (fake servers).
#[tokio::test]
async fn a_retry_that_delivers_to_everyone_is_done_and_not_partial() {
    let slice = Slice::wired(|_| {});
    let mut conn = slice.connect().await;
    let started = call(
        &mut conn,
        "send.outbox_retry",
        json!({"account": fixture::ACCOUNT, "row_id": fixture::FAILED_ROW}),
    )
    .await;
    let settled = settle(&mut conn, &operation_id(&started)).await;
    assert_eq!(settled["state"], "succeeded", "{settled}");
    let result = &settled["result"];
    assert_eq!(result["state"], "done", "{result}");
    assert_eq!(result["partial"], false, "{result}");
}

/// `tests/outbox_integration.rs::two_racing_drains_append_each_row_exactly_once`,
/// twinned through the daemon.
///
/// Routed side only (fake servers). Two `send.outbox_retry` operations are
/// started from two connections against one account, with the first parked
/// inside its APPEND so the second lands in exactly the window the legacy test
/// opens with its `Hold::Until`. Whatever the drains decide between them - one
/// refused by the engine lock, or both serialised behind it - the server's
/// Sent folder has to hold exactly one copy per message-id, which is the
/// invariant #0116 is about.
#[tokio::test]
async fn two_racing_routed_drains_append_each_row_exactly_once() {
    // The server parks 300 ms inside each APPEND, which is the window the
    // legacy test opens with its `Hold::Until`.
    let slice = Slice::wired(|wire| wire.imap.set_append_delay(Duration::from_millis(300)));

    let mut first = slice.connect().await;
    let mut second = slice.connect().await;

    // Two rows: the parked one, re-armed, and the one whose SMTP is already
    // done and whose copy is outstanding. One drain each, at the same time.
    let started_first = call(
        &mut first,
        "send.outbox_retry",
        json!({"account": fixture::ACCOUNT, "row_id": fixture::FAILED_ROW}),
    )
    .await;
    let started_second = call(
        &mut second,
        "send.outbox_retry",
        json!({"account": fixture::ACCOUNT, "row_id": fixture::FAILED_ROW}),
    )
    .await;

    let first_id = operation_id(&started_first);
    let second_id = operation_id(&started_second);
    let (one, two) = tokio::join!(
        settle(&mut first, &first_id),
        settle(&mut second, &second_id),
    );
    for settled in [&one, &two] {
        assert!(
            matches!(
                settled["state"].as_str(),
                Some("succeeded") | Some("failed")
            ),
            "both drains settled: {settled}"
        );
    }

    assert_eq!(
        slice.wire().sent_copies_of(fixture::FAILED_MID),
        1,
        "the row two drains raced for must not be appended twice: {:?}",
        slice.wire().imap.contents(support::wire_fixture::SENT)
    );
    assert_eq!(
        fixture::row_state(slice.root(), fixture::ACCOUNT, fixture::FAILED_ROW),
        Some(OutboxState::Done),
        "and it finished rather than being left mid-flight by the loser"
    );
}

/// The reachable half of
/// `tests/outbox_integration.rs::a_drain_killed_mid_append_leaves_the_row_reclaimable_and_deduped`.
///
/// Routed side only (fake servers). The killing itself is **kept direct** in
/// the legacy suite: it drops a drain future while it is inside its APPEND,
/// which through the daemon would mean killing the daemon and losing every
/// other row with it, and the scenario would stop being about the row. What is
/// reachable here is what the ambiguity arms: a copy the server filed while
/// the acknowledgement was lost must be found by the dedup search rather than
/// appended a second time. The IMAP server files every APPEND and closes the
/// connection before its answer.
#[test]
fn a_routed_retry_after_a_swallowed_ack_dedupes_rather_than_duplicating() {
    let slice = Slice::wired(|wire| wire.imap.hang_up_after_appends(usize::MAX));
    let id = fixture::FAILED_ROW.to_string();

    // The first drain files the copy and loses the acknowledgement.
    let first = slice.routed(&["outbox", "retry", &id]);
    assert_eq!(first.status.code(), Some(0), "{}", stderr(&first));
    assert_eq!(
        slice.wire().sent_copies_of(fixture::FAILED_MID),
        1,
        "the server filed it once"
    );

    // The row's attempt counter arms the dedup search, so the reclaim looks
    // before it appends and the copy count stays at one.
    let second = slice.routed(&["outbox", "retry", &id]);
    assert!(
        second.status.code() == Some(0) || second.status.code() == Some(1),
        "the second retry ran:\n{}",
        stderr(&second)
    );
    assert!(
        slice.wire().sent_searches() >= 1,
        "the reclaim must look before it appends: {:?}",
        slice.wire().imap.searches()
    );
    assert_eq!(
        slice.wire().sent_copies_of(fixture::FAILED_MID),
        1,
        "exactly one copy in Sent: {:?}",
        slice.wire().imap.contents(support::wire_fixture::SENT)
    );
}

/// The outcome the client renders is the one the daemon published: a real
/// `send.draft` result, deserialised into the payload type and handed to the
/// same formatter the CLI uses.
///
/// Routed side only (fake servers). What is being proved is the path -
/// operation result on the wire, payload out of it, lines out of the payload -
/// and not the send.
#[tokio::test]
async fn a_send_result_renders_through_the_shared_wordings() {
    let slice = Slice::wired(|_| {});
    let mut conn = slice.connect().await;

    let settled = run_operation(
        &mut conn,
        "send.draft",
        json!({
            "account": fixture::ACCOUNT,
            "selector": fixture::selector(fixture::ACCOUNT, fixture::APPROVED),
        }),
    )
    .await;
    assert_eq!(settled["state"], "succeeded", "{settled}");
    assert_path_free("send.draft", &settled);

    let outcome: SendOutcome = serde_json::from_value(settled["result"].clone())
        .expect("send.draft answers with a SendOutcome");
    assert_eq!(outcome.account, fixture::ACCOUNT);
    // The Message-ID the build minted, which is the one the server took and
    // the one an outbox row is matched by (#0131: it used to be "").
    let submitted = slice
        .wire()
        .submitted_message_ids(&fixture::SEEDED_MIDS)
        .first()
        .cloned();
    assert_eq!(Some(outcome.message_id.clone()), submitted);
    assert_eq!(
        outcome.selector.as_deref(),
        Some(fixture::selector(fixture::ACCOUNT, fixture::APPROVED).as_str())
    );
    assert!(
        outcome.recipients.iter().all(|r| r.delivered),
        "the SMTP server accepted everyone: {:?}",
        outcome.recipients
    );
    assert_eq!(
        outcome.sent_copy,
        SentCopy::Filed,
        "SND-09: the copy is filed, and the status says so without naming a path"
    );

    let lines = send_cli_lines(&outcome);
    assert!(
        lines
            .last()
            .is_some_and(|line| line.starts_with("✓ Email sent successfully to all")),
        "the CLI's line comes out of the daemon's payload and nowhere else: {lines:?}"
    );
}

/// A draft the mirror pushed is claimed from the server Drafts folder before
/// it is sent (#0143), so mp on two machines holding the same approved draft
/// cannot both send it. A server that cannot be checked refuses the send:
/// both `send.draft` and the `send.approved` batch go through the guard, and
/// nothing reaches the transport.
///
/// Routed side only (fake servers). The account mirrors its drafts, and its
/// IMAP server refuses every login, which is a Drafts folder the guard cannot
/// reach.
#[tokio::test]
async fn a_mirrored_draft_is_not_sent_when_its_server_copy_cannot_be_claimed() {
    let slice = Slice::wired_with(
        |_| Vec::new(),
        |wire, root| {
            wire.wire_mirroring(root, fixture::ACCOUNT);
            wire.imap.set_policy(LoginPolicy::Reject);
        },
    );
    let path = fixture::drafts_dir(slice.root(), fixture::ACCOUNT).join(fixture::APPROVED_FILE);
    let text = std::fs::read_to_string(&path).unwrap();
    let pushed = text.replacen(
        "status: approved\n",
        "status: approved\nserver_message_id: \"<mp-draft.guard@example.com>\"\n",
        1,
    );
    assert_ne!(pushed, text, "the approved draft has a status line");
    std::fs::write(&path, pushed).unwrap();
    let mut conn = slice.connect().await;

    let settled = run_operation(
        &mut conn,
        "send.draft",
        json!({
            "account": fixture::ACCOUNT,
            "selector": fixture::selector(fixture::ACCOUNT, fixture::APPROVED),
        }),
    )
    .await;
    assert_eq!(settled["state"], "failed", "{settled}");
    let said = settled.to_string();
    assert!(
        said.contains("could not be reached") && said.contains("nothing was sent"),
        "the refusal says why: {said}"
    );

    let settled = run_operation(
        &mut conn,
        "send.approved",
        json!({"account": fixture::ACCOUNT}),
    )
    .await;
    assert_eq!(settled["state"], "succeeded", "{settled}");
    let outcome: ApprovedOutcome = serde_json::from_value(settled["result"].clone())
        .expect("send.approved answers with an ApprovedOutcome");
    assert_eq!(outcome.sent, 0, "{outcome:?}");
    assert!(
        outcome
            .results
            .iter()
            .any(|r| r.status_line.contains("nothing was sent")),
        "{outcome:?}"
    );

    assert!(
        slice.wire().untouched_but_for(&fixture::SEEDED_MIDS),
        "nothing went out: {:?}",
        slice.wire().submissions()
    );
    assert!(path.exists(), "the draft stays");
}

/// `mp draft send-approved` prints a line per message as it goes (PERSO-223): each
/// draft of the batch is announced by an `operation.progress` of phase
/// `draft` before it is sent and closed by one of phase `draft_done` once it
/// was, whose `outcome` is that draft's `SendOutcome`, a failure included, and
/// both come before the operation's finish. The daemon sends the data and no
/// wording: the client renders the line, with the formatter it uses at the
/// settle.
///
/// Routed side only (fake servers): one draft partly delivered and one
/// refused by its only recipient.
#[tokio::test]
async fn send_approved_reports_each_draft_as_it_settles() {
    let slice = Slice::wired(refusing_the_rejected_recipient);
    std::fs::write(
        fixture::drafts_dir(slice.root(), fixture::ACCOUNT).join("abgelehnt.md"),
        support::draft_fixture::document(
            "d-refused",
            fixture::REJECTED,
            "Abgelehnt",
            "approved",
            "Nobody will take this.\n",
        ),
    )
    .expect("write a second approved draft");

    let mut conn = slice.connect().await;
    call(&mut conn, "state.bootstrap", json!({})).await;
    let started = call(
        &mut conn,
        "send.approved",
        json!({"account": fixture::ACCOUNT}),
    )
    .await;
    let id = operation_id(&started);

    let mut reports = Vec::new();
    let result = within("the batch to finish", async {
        loop {
            let notification = conn
                .next_notification()
                .await
                .expect("the daemon keeps the connection open");
            let payload = &notification.params["payload"];
            if payload["operation_id"] != json!(id) {
                continue;
            }
            match notification.params["kind"].as_str() {
                Some("operation.progress") => reports.push(payload.clone()),
                Some("operation.finished") => return payload["result"].clone(),
                _ => {}
            }
        }
    })
    .await;
    let outcome: ApprovedOutcome = serde_json::from_value(result).expect("an ApprovedOutcome");
    assert_eq!(outcome.results.len(), 2, "{outcome:?}");

    let phases: Vec<(&str, u64)> = reports
        .iter()
        .map(|r| (r["phase"].as_str().unwrap(), r["done"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        phases,
        [
            ("draft", 0),
            ("draft_done", 1),
            ("draft", 1),
            ("draft_done", 2)
        ],
        "each draft is opened and closed before the next one starts"
    );
    for (index, result) in outcome.results.iter().enumerate() {
        let opened = &reports[2 * index];
        let closed = &reports[2 * index + 1];
        assert_eq!(opened["message"].as_str(), result.selector.as_deref());
        let reported: SendOutcome = serde_json::from_value(closed["outcome"].clone())
            .unwrap_or_else(|e| {
                panic!("draft_done carries the draft's SendOutcome: {e}: {closed}")
            });
        assert_eq!(
            &reported, result,
            "the result reported as it settles is the one the batch's answer carries"
        );
        assert_eq!(
            closed["message"],
            Value::Null,
            "the daemon sends no wording: {closed}"
        );
    }
    assert!(
        outcome
            .results
            .iter()
            .any(|result| send_approved_line(result).starts_with('\u{2717}')),
        "a draft that failed is reported as it fails: {reports:?}"
    );
}

/// `mp draft send-approved -y` through a pipe: one whole line per draft, each said
/// once, the failure among them, then the summary with the counts alone.
///
/// Routed side only (fake servers).
#[test]
fn a_routed_send_approved_prints_each_draft_once_and_the_counts_after() {
    let slice = Slice::wired(refusing_the_rejected_recipient);
    std::fs::write(
        fixture::drafts_dir(slice.root(), fixture::ACCOUNT).join("abgelehnt.md"),
        support::draft_fixture::document(
            "d-refused",
            fixture::REJECTED,
            "Abgelehnt",
            "approved",
            "Nobody will take this.\n",
        ),
    )
    .expect("write a second approved draft");

    let out = slice.routed(&["draft", "send-approved", "-y"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let text = stdout(&out);
    let sending: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("Sending to "))
        .collect();
    assert_eq!(sending.len(), 2, "one line per draft, each once:\n{text}");
    assert!(
        sending.iter().any(|line| line.starts_with(&format!(
            "Sending to {}... \u{2717} all recipients failed",
            fixture::REJECTED
        ))),
        "the refused draft says so on its own line:\n{text}"
    );
    assert!(
        text.ends_with(&format!(
            "\n\n{}\n",
            fixture::approved_summary(fixture::ACCOUNT, 1, 1)
        )),
        "the summary closes the batch with the counts:\n{text}"
    );
}

/// PERSO-336: a row an older build stored keeps the reasons in lettre's
/// wording (`permanent error (550): ...`, `response error: incomplete
/// response`), and it lists and classifies as it did: the reasons are shown
/// as they were stored, and what the row is (partly delivered, parked, may
/// already be delivered) comes from its state and its envelope, never from
/// its words.
#[tokio::test]
async fn a_row_stored_in_lettres_old_wording_lists_and_classifies_as_before() {
    use mailypoppins::outbox::{self, Envelope, RecipientVerdicts, SubmitOutcome};
    use mailypoppins::send::RecipientRole;
    const OLD_REFUSAL: &str =
        "permanent error (550): 5.1.1 <carol@example.com>: Recipient address rejected: User unknown";
    const OLD_NO_VERDICT: &str = "response error: incomplete response";

    let mut slice = Slice::start();
    slice.stop_daemon();
    {
        let store = fixture::store(slice.root(), fixture::ACCOUNT);
        let blobs = fixture::blobs(slice.root(), fixture::ACCOUNT);
        let envelope = Envelope {
            from: "alpha@example.com".to_string(),
            recipients: vec![
                (fixture::TO.to_string(), RecipientRole::To),
                (fixture::REJECTED.to_string(), RecipientRole::To),
            ],
            ..Default::default()
        };
        let raw = |mid: &str| {
            format!(
                "From: alpha@example.com\r\nTo: {}\r\nSubject: Old\r\nMessage-ID: {mid}\r\n\r\nBody.\r\n",
                fixture::TO
            )
            .into_bytes()
        };
        let partial = "<old-partial@example.com>";
        let id = outbox::enqueue(
            &store,
            &blobs,
            fixture::ACCOUNT,
            None,
            partial,
            &raw(partial),
            &envelope,
        )
        .expect("enqueue the partly delivered row");
        outbox::record_submission(
            &store,
            &blobs,
            id,
            &SubmitOutcome::PerRecipient(RecipientVerdicts {
                delivered: vec![fixture::TO.to_string()],
                rejected: vec![(fixture::REJECTED.to_string(), OLD_REFUSAL.to_string())],
                ..Default::default()
            }),
        )
        .expect("record the partial delivery");
        let parked = "<old-parked@example.com>";
        let id = outbox::enqueue(
            &store,
            &blobs,
            fixture::ACCOUNT,
            Some(fixture::SENT_MAILBOX),
            parked,
            &raw(parked),
            &envelope,
        )
        .expect("enqueue the parked row");
        outbox::mark_submission_started(&store, id).expect("mark the parked row");
        outbox::record_submission(
            &store,
            &blobs,
            id,
            &SubmitOutcome::Ambiguous(OLD_NO_VERDICT.to_string()),
        )
        .expect("park the row");
    }
    slice.start_daemon();

    let mut conn = slice.connect().await;
    let listing: OutboxListing = serde_json::from_value(
        call(
            &mut conn,
            "send.outbox_list",
            json!({"account": fixture::ACCOUNT}),
        )
        .await,
    )
    .expect("an OutboxListing");
    let row = |mid: &str| {
        listing
            .rows
            .iter()
            .find(|row| row.message_id == mid)
            .unwrap_or_else(|| panic!("{mid} is listed: {listing:?}"))
            .clone()
    };
    let partial = row("<old-partial@example.com>");
    assert_eq!(partial.state, "done", "{partial:?}");
    assert!(partial.partial, "{partial:?}");
    assert_eq!(
        partial.rejected,
        vec![(fixture::REJECTED.to_string(), OLD_REFUSAL.to_string())]
    );
    let parked = row("<old-parked@example.com>");
    assert_eq!(parked.state, "failed", "{parked:?}");
    assert!(parked.may_be_delivered, "{parked:?}");
    assert_eq!(
        parked.last_error.as_deref(),
        Some(OLD_NO_VERDICT),
        "{parked:?}"
    );

    let text = stdout(&slice.routed(&["outbox", "list"]));
    assert!(
        text.contains(&format!(
            "\n        never delivered to: {} ({OLD_REFUSAL})\n",
            fixture::REJECTED
        )) && text.contains(&format!("\n        last error: {OLD_NO_VERDICT}\n")),
        "{text}"
    );
}

// ---------------------------------------------------------------------------
// 12. Over the wire (PERSO-210)
// ---------------------------------------------------------------------------
//
// The same send with no hook at all: an account on the fake SMTP and IMAP
// servers of `tests/support/`, so the daemon submits over STARTTLS and files
// the Sent copy with an IMAP APPEND, as it does for a user. Routed side only:
// the oracle has no account on these servers.

mod wire {
    use super::support::fake_smtp::{SmtpAnswer, SmtpStep};
    use super::support::wire_fixture::{
        assert_ok, stdout, wait_for, WireRoot, ADDRESS, DRAFTS, IMAP_PASSWORD, SENT, SMTP_PASSWORD,
    };
    use mailypoppins::outbox::OutboxState;

    /// The header `name` of `raw`, unfolded.
    fn header(raw: &[u8], name: &str) -> String {
        let (headers, _) = mailparse::parse_headers(raw).expect("headers");
        headers
            .iter()
            .find(|h| h.get_key().eq_ignore_ascii_case(name))
            .map(|h| h.get_value())
            .unwrap_or_default()
    }

    /// `mp draft send -y` submits one transaction per recipient over STARTTLS,
    /// logged in with the stored SMTP password, files the very bytes it
    /// sent in the server's Sent folder `\Seen`, under the IMAP password,
    /// retires the draft and leaves the outbox row done.
    #[test]
    fn a_send_goes_out_over_smtp_and_its_copy_is_filed_over_imap() {
        let mut wire = WireRoot::new();
        let selector = wire.draft(
            "a0000000000000w1",
            "ada@example.org, bob@example.org",
            "Over the wire",
            "Sent for real.\n",
        );
        wire.start(&[]);

        let out = wire.mp(&["draft", "send", &selector, "-y"]);
        assert_ok(&out, "mp draft send -y");
        assert!(
            stdout(&out).contains("✓ Email sent successfully to all"),
            "{}",
            stdout(&out)
        );

        let deliveries = wire.smtp.deliveries();
        let recipients: Vec<Vec<String>> =
            deliveries.iter().map(|d| d.recipients.clone()).collect();
        assert_eq!(
            recipients,
            vec![
                vec!["ada@example.org".to_string()],
                vec!["bob@example.org".to_string()]
            ]
        );
        assert!(deliveries
            .iter()
            .all(|d| d.from == ADDRESS && d.acknowledged));
        assert!(wire
            .smtp
            .logins()
            .iter()
            .all(|l| l.username == ADDRESS && l.password == SMTP_PASSWORD));
        assert!(wire.imap.passwords().iter().all(|p| p == IMAP_PASSWORD));

        // The drain that files the copy may be one already running when the
        // send committed its row, which then leaves the APPEND to it; once
        // the outbox owes no APPEND, no copy can come after this count.
        let sent = wire.sent_once_settled();
        assert_eq!(sent.len(), 1, "one Sent copy: {sent:?}");
        let message_id = header(&deliveries[0].data, "Message-ID");
        assert_eq!(sent[0].message_id, message_id);
        assert_eq!(sent[0].flags, vec!["\\Seen".to_string()]);
        let filed = sent[0].raw.clone().expect("the copy's bytes");
        assert_eq!(
            filed, deliveries[0].data,
            "the copy is the message the server was given, byte for byte"
        );
        assert_eq!(header(&filed, "Subject"), "Over the wire");

        assert!(
            !wire.drafts_dir().join("a0000000000000w1.md").exists(),
            "the delivered draft is retired"
        );
        assert!(
            wire.imap
                .contents(DRAFTS)
                .iter()
                .all(|m| m.flags.iter().any(|f| f == "\\Deleted")),
            "no live copy of the draft is left in the server's Drafts: {:?}",
            wire.imap.contents(DRAFTS)
        );
        let account = super::support::wire_fixture::ACCOUNT;
        let rows = super::fixture::all_rows(wire.root(), account);
        assert_eq!(rows.len(), 1, "one outbox row: {rows:?}");
        wait_for("the row to finish", || {
            super::fixture::row_state(wire.root(), account, rows[0]) == Some(OutboxState::Done)
        });
    }

    /// A recipient the server refuses at RCPT is reported in the server's
    /// words, the others are delivered, and the Sent copy is filed: the
    /// message went out.
    #[test]
    fn a_recipient_refused_over_the_wire_is_partly_delivered_in_the_servers_words() {
        let mut wire = WireRoot::new();
        let refusal = "550 5.1.1 <bob@example.org>: Recipient address rejected: User unknown";
        wire.smtp.answer_for(
            "bob@example.org",
            SmtpStep::Rcpt,
            Some(SmtpAnswer::reply(refusal)),
        );
        let selector = wire.draft(
            "a0000000000000w2",
            "ada@example.org, bob@example.org",
            "Partly",
            "Half of it.\n",
        );
        wire.start(&[]);

        let out = wire.mp(&["draft", "send", &selector, "-y"]);
        assert_ok(
            &out,
            "a message that reached somebody is not a failed command",
        );
        assert!(stdout(&out).contains("⚠ Partial send:"), "{}", stdout(&out));

        let listing = wire.mp(&["outbox", "list"]);
        let text = stdout(&listing);
        assert!(
            stdout(&out).contains(
                "\n  ✗ bob@example.org (To): 550 5.1.1 <bob@example.org>: Recipient address \
                 rejected: User unknown\n"
            ),
            "the send names the refusal as the server wrote it, code first:\n{}",
            stdout(&out)
        );
        assert!(
            text.contains(
                "\n        never delivered to: bob@example.org (550 5.1.1 <bob@example.org>: \
                 Recipient address rejected: User unknown)\n"
            ),
            "the operator is told who never got it, and why:\n{text}"
        );
        let delivered: Vec<String> = wire
            .smtp
            .deliveries()
            .into_iter()
            .flat_map(|d| d.recipients)
            .collect();
        assert_eq!(delivered, vec!["ada@example.org".to_string()]);
        assert_eq!(
            wire.sent_once_settled().len(),
            1,
            "one Sent copy, and no later one"
        );
    }

    /// The connection closes after the message went in and before the
    /// server's answer: the send fails with no verdict, the row is parked
    /// for a human rather than sent again on its own, and `mp outbox retry`
    /// re-sends it. The server then holds two copies, the first one the
    /// client never heard about, which is the price of the retry the user
    /// asked for and why it is never automatic.
    #[test]
    fn a_send_with_no_verdict_is_parked_and_a_retry_sends_it_again() {
        let mut wire = WireRoot::new();
        wire.smtp
            .answer_for_next("ada@example.org", SmtpStep::Message, SmtpAnswer::HangUp, 1);
        let selector = wire.draft("a0000000000000w3", "ada@example.org", "Unconfirmed", "x\n");
        wire.start(&[]);

        let out = wire.mp(&["draft", "send", &selector, "-y"]);
        assert_eq!(out.status.code(), Some(1));
        assert!(
            stdout(&out).contains(
                "  ✗ ada@example.org (To): the connection closed before the server answered\n"
            ),
            "{}",
            stdout(&out)
        );
        assert_eq!(
            super::stderr(&out),
            "Error: Failed to send to all 1 recipient(s)\n"
        );
        let listing = stdout(&wire.mp(&["outbox", "list"]));
        assert!(
            listing.contains(" failed ")
                && listing.contains(
                    "last error: no verdict for ada@example.org: the connection closed before the server answered"
                ),
            "{listing}"
        );

        // The retry says first that the server may hold it already
        // (PERSO-330), which it does.
        let out = wire.mp(&["outbox", "retry", "1"]);
        assert_ok(&out, "mp outbox retry");
        assert!(
            stdout(&out).starts_with(
                "  ⚠ row 1 may already have been delivered: mp cannot know whether the server \
                 took it, so its recipients may get it twice\n  ↻ row 1 is queued again; sending \
                 it now\n"
            ),
            "{}",
            stdout(&out)
        );
        let acknowledged: Vec<bool> = wire
            .smtp
            .deliveries()
            .iter()
            .map(|d| d.acknowledged)
            .collect();
        assert_eq!(acknowledged, vec![false, true]);
        assert_eq!(
            wire.sent_once_settled().len(),
            1,
            "one Sent copy, and no later one"
        );
    }

    /// The server files the Sent copy and closes the connection before its
    /// answer: the row waits for its APPEND with the broken connection as its
    /// error, and `mp outbox retry` finds the copy by its Message-ID and
    /// files no second one.
    #[test]
    fn a_retry_after_a_lost_append_answer_finds_the_copy_and_files_no_other() {
        let mut wire = WireRoot::new();
        // The Sent APPEND's alone: the drafts mirror may push the draft
        // first, and its APPEND to Drafts would spend the hang-up.
        wire.imap.hang_up_after_appends_to(SENT, 1);
        let selector = wire.draft("a0000000000000w4", "ada@example.org", "Lost answer", "x\n");
        wire.start(&[]);

        assert_ok(
            &wire.mp(&["draft", "send", &selector, "-y"]),
            "mp draft send -y",
        );
        wait_for("the APPEND to fail", || {
            mailypoppins::outbox::load(&wire.store(), 1)
                .expect("the row")
                .and_then(|row| row.last_error)
                .is_some_and(|e| e.contains("the connection closed during the APPEND to 'Sent'"))
        });
        assert_eq!(
            super::fixture::row_state(wire.root(), super::support::wire_fixture::ACCOUNT, 1),
            Some(OutboxState::SentPendingAppend)
        );
        assert_eq!(wire.imap.contents(SENT).len(), 1, "the server has the copy");

        let out = wire.mp(&["outbox", "retry", "1"]);
        assert_ok(&out, "mp outbox retry");
        assert_eq!(
            stdout(&out),
            "  ↻ row 1 is queued again; sending it now\n  ✓ row 1 is now done\n  \
             ✓ 1 sent copy/copies already on the server, none filed again\n"
        );
        assert_eq!(wire.sent_once_settled().len(), 1, "and no second one");
        assert_eq!(wire.smtp.deliveries().len(), 1, "the message went out once");
    }
}
