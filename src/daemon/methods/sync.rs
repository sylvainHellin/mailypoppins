//! The `sync.*` family: the two passes and the watch (P4-U10).
//!
//! `sync.quick` and `sync.full` are the two ends of one pass. Quick is the
//! newest UIDs per mailbox and takes a `limit`; full is everything the mailbox
//! lists and takes none, because a bounded full pass is a quick pass under
//! another name. Both are [`MethodKind::Operation`]s answering with an
//! `{operation_id}` and nothing else, and both are [`CancelScope::Durable`]: a
//! sync a GUI started must keep running, and be watchable, from the CLI window
//! beside it.
//!
//! `sync.watch` is the exception and is [`CancelScope::ClientScoped`]: a watch
//! exists to answer one client's question, so a `mp watch` the user interrupted
//! must not leave the daemon holding an IDLE on its behalf.
//!
//! ## What the client keeps
//!
//! `--all-accounts` is not on the wire. `account` is a required parameter of all
//! three methods and the loop over the configured accounts is the client's,
//! because the per-account header, the failure denominator and the exit code are
//! all rendering of a per-account result. An operation returning a map would
//! make the client re-derive an ordering the shape no longer carries, and would
//! make `operation.cancel` all-or-nothing where a `^C` stops the account
//! currently running.
//!
//! `--timeout` is not on the wire either: a client's patience is the client's.
//!
//! ## An account with nothing to sync is refused
//!
//! An account that configures neither IMAP nor SMTP has nothing to sync, and
//! that is [`ErrorCode::AccountNotReady`] with `state: "local_only"` rather than
//! an operation that does nothing. Issuing an id for work that will not happen
//! would be a lie the client then has to unpick. The check is here and not in
//! [`super::account::ready_account`] because a sync is what *gives* an account
//! its store: requiring one first would refuse every first sync.
//!
//! An account whose one server is its calendar's (PERSO-318) is no such
//! account: its pass is its runtime's tick, which for it is the calendar sync
//! alone, and answers `{blocked: false, outcome: null, calendar: <what the
//! sync did>}` or fails with the calendar's error ([`calendar_pass`]). A dry
//! run or a mailbox reaches no calendar, and is `-32006` with
//! `state: "calendar_only"`.
//!
//! ## The five phases, and the drain reports
//!
//! A pass is [`run_tick_with_drains`]: the outbox then the mutation queue at the
//! head, the body, and both again at the tail (#0114). Each of the five slots is
//! one `operation.progress` report whose `phase` is
//! [`Phase::as_str`](crate::daemon::runtime::account::Phase::as_str); `done` and
//! `total` are the drain's own two counts (completed, and what it left behind),
//! present only when the drain has something a user would want printed, and
//! `message` carries the reason a drain could not run at all. That is the whole
//! of what `mp sync`'s `↻` lines are rendered from, and the tail label is
//! derived from the phase name.
//!
//! ## Where the pass runs
//!
//! Through [`tick_and_commit_until`] when this daemon holds the account's
//! engine lock and the request fits the runtime's tick, which is the seam the
//! periodic scheduler will use; otherwise through [`sync_mailboxes`], which
//! takes the engine lock for the length of the call and answers `Ok(None)`
//! when another process already holds it. A `mp sync` therefore keeps the #0122 degrade: a
//! blocked pass is a *successful* operation whose result says nothing ran, and
//! the client prints the skip line instead of a summary.
//!
//! The runtime's tick carries neither a mailbox subset nor `--dry-run`, so a
//! request that names either takes the guarded path even when a runtime is
//! live. It carries a quick pass's `limit` (`mp sync -n`), for the tick that
//! pass runs; a pass that joins a tick already running with another bound
//! answers `joined: {limit}` beside its outcome, so the client can say so.
//! A pass that finds a tick already running waits for it to end and then
//! for one that starts after it was asked, which it runs or joins (PERSO-258,
//! [`AccountRuntime::tick_until`]): the tick in flight may have read the
//! server before the user's last change, and the passes that waited on it
//! share one follow-up. The
//! process-local engine gate gives that pass a turn beside the runtime instead
//! of answering it `blocked` by this daemon's own lock; it is recorded in
//! `docs/lessons-learned.md`, and a tick that can carry a subset is in
//! PERSO-223.
//!
//! ## A cancelled pass stops at the next boundary (PERSO-127)
//!
//! Both paths run the body under a [`Stop`] built over the operation's token
//! ([`pass_stop`]), which the engine asks before the fetch, before each
//! mailbox, and between two batches of one mailbox's bodies (PERSO-300). An
//! IMAP pass ingests each batch before it downloads the next, so a cancel
//! waits for one batch at most: the mailboxes already ingested stay written,
//! because a pass is idempotent and the next one resumes from their cursors,
//! a mailbox the cancel landed before is not touched, and the mailbox it
//! landed in is closed once the batch in hand is ingested, rows, flags and
//! cursor, the way a pass cut by its body deadline is closed. The prune pass
//! never runs after a stop.
//!
//! The drains are not stopped: they finish work the user already committed to.
//! A cancelled pass publishes no `sync.completed` and settles nothing of its
//! own, exactly as a cancelled `sync.watch` returns without a result: the
//! registry has already settled it `cancelled`. It does publish the counts of
//! the mailboxes it moved ([`publish_changed_counts`], PERSO-133), because
//! the rows it kept are in the store and a `sync.completed` is what every
//! other client would otherwise have refreshed them on.
//!
//! A pass that waits for or joined a runtime tick already in flight (the
//! scheduler's, the watcher's, another client's) and is cancelled stops that
//! tick as well (PERSO-321): the user asked for the sync of the account to
//! stop, whoever started it, and the scheduler and the watcher tick again
//! later anyway. A tick a cancel stopped commits no outcome, and every pass
//! awaiting it, its runner's included, settles `cancelled`, so no client
//! reads a pass that stopped half way as one that finished. A pass waiting
//! on a tick a cancel stopped runs no follow-up.
//!
//! A `sync.full` that finds a quick tick in flight does not join it: it waits
//! for that tick to end and then runs a full tick of its own
//! ([`AccountRuntime::tick_until`]), so it never settles with a quick pass's
//! outcome. Cancelled while it waits, it settles `cancelled` having run
//! nothing, and the quick tick runs to its end. A `sync.quick` that would
//! otherwise ride a follow-up bounded below its own `limit` waits that one
//! out the same way.
//!
//! [`AccountRuntime::tick_until`]: crate::daemon::runtime::account::AccountRuntime::tick_until

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::{json, Value};

use mp_protocol::events::SyncCompleted;
use mp_protocol::{ErrorCode, RpcError};

use crate::config::{AccountConfig, AuthMethod, ImapConfig};
use crate::daemon::runtime::account::{off_thread, Phase, TickKind, QUICK_TICK_LIMIT};
use crate::daemon::state::{commit_hold_marker, commit_point_blocking, CanonicalState};
use crate::daemon::sync_outcome::from_sync_result;
use crate::sync::tick::run_tick_with_drains;
use crate::sync::{ObservationSink, Stop, StopPoint, SyncResult, SyncTarget};

use super::super::config::ConfigStore;
use super::super::dispatch::{
    CancelScope, CancelToken, ClientCtx, Dispatcher, DomainError, Method, MethodKind, MethodSpec,
    Outcome,
};
use super::super::operations::{OperationHandle, OperationRegistry, Progress};
use super::super::runtime::publish::publish_changed_counts;
use super::super::server::{tick_and_commit_until, RuntimeTable};
use super::super::state::ConnectionId;
use super::{invalid_params, string_param};

/// The three methods of the family, in method-name order.
pub const SYNC_METHOD_SPECS: [MethodSpec; 3] = [
    MethodSpec::new("sync.full", MethodKind::Operation, 1),
    MethodSpec::new("sync.quick", MethodKind::Operation, 1),
    MethodSpec::new("sync.watch", MethodKind::Operation, 1).client_scoped(),
];

/// The only mailbox this build's watcher watches (PERSO-184).
pub const WATCHED_MAILBOX: &str = "INBOX";

/// How long one IDLE round of a watch lasts before it is renewed.
///
/// The watch is a loop of bounded rounds rather than one unbounded IDLE so a
/// cancellation is observed within one round instead of never: the IMAP session
/// is driven on a thread of its own and cannot be dropped from under itself.
const WATCH_ROUND: Duration = Duration::from_secs(60);

/// What [`crate::imap_client::watch_mailbox`] returns when its round expired
/// without the mailbox changing.
const WATCH_TIMED_OUT: i32 = 2;

/// Register the family on `dispatcher`.
pub fn register(
    dispatcher: &mut Dispatcher,
    config: Arc<ConfigStore>,
    runtimes: Arc<RuntimeTable>,
    canonical: Arc<CanonicalState>,
    operations: Arc<OperationRegistry>,
) {
    for spec in SYNC_METHOD_SPECS {
        if spec.name == "sync.watch" {
            dispatcher.register(Arc::new(SyncWatch {
                config: Arc::clone(&config),
                operations: Arc::clone(&operations),
            }));
            continue;
        }
        dispatcher.register(Arc::new(SyncPass {
            spec,
            config: Arc::clone(&config),
            runtimes: Arc::clone(&runtimes),
            canonical: Arc::clone(&canonical),
            operations: Arc::clone(&operations),
        }));
    }
}

// ---------------------------------------------------------------------------
// sync.quick and sync.full
// ---------------------------------------------------------------------------

/// One of the two passes, selected by its own [`MethodSpec`].
pub struct SyncPass {
    /// Which of [`SYNC_METHOD_SPECS`] this instance serves.
    pub spec: MethodSpec,
    /// The live configuration, so a reload is visible to the next pass.
    pub config: Arc<ConfigStore>,
    /// The account runtimes, so a pass this daemon is the engine for goes
    /// through the tick rather than contending with its own lock.
    pub runtimes: Arc<RuntimeTable>,
    /// Where a finished pass commits its outcome.
    pub canonical: Arc<CanonicalState>,
    /// The registry the operation is started in.
    pub operations: Arc<OperationRegistry>,
}

/// One validated pass request.
struct PassRequest {
    /// `sync.quick` or `sync.full`, the name the commit-hold hook records under.
    method: &'static str,
    account: AccountConfig,
    kind: TickKind,
    /// The mailboxes `--mailbox` named, `None` for every configured one.
    mailbox: Option<Vec<String>>,
    dry_run: bool,
    limit: usize,
    secrets: crate::secrets::SecretsBackendKind,
}

impl Method for SyncPass {
    fn spec(&self) -> MethodSpec {
        self.spec
    }

    fn call<'a>(
        &'a self,
        ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(async move {
            let snapshot = self.config.snapshot();
            let request = pass_request(self.spec.name, &params, &snapshot)?;
            // A sync the user started asks the server even about a login it
            // refused and still holds (PERSO-296): the user may have fixed the
            // account on the server's side, and one login per request is
            // nowhere near a lockout. The TUI starts one at every launch.
            for login in crate::login_gate::Login::of_sync(&request.account) {
                crate::login_gate::forget(&login);
            }
            let (id, handle) = self.operations.start(
                ConnectionId(ctx.connection_id),
                self.spec.cancel_scope,
                self.spec.name,
            );
            let runtimes = Arc::clone(&self.runtimes);
            let canonical = Arc::clone(&self.canonical);
            let config = Arc::clone(&self.config);
            tokio::spawn(run_pass(request, handle, runtimes, canonical, config));
            Ok(Outcome::query(json!({"operation_id": id.as_str()})))
        })
    }
}

/// Validate one pass's parameters against the method that took them.
///
/// Strict about what it does not know: `all_accounts` on either method and
/// `limit` on `sync.full` are both `-32602` rather than silently ignored
/// parameters, because a caller that sent one disagrees with the contract and a
/// pass that quietly did something else is worse than a refusal.
fn pass_request(
    method: &'static str,
    params: &Value,
    snapshot: &super::super::config::Snapshot,
) -> Result<PassRequest, RpcError> {
    let quick = method == "sync.quick";
    let allowed: &[&str] = if quick {
        &["account", "limit", "mailbox", "dry_run"]
    } else {
        &["account", "mailbox", "dry_run"]
    };
    if let Some(object) = params.as_object() {
        if let Some(unexpected) = object.keys().find(|key| !allowed.contains(&key.as_str())) {
            return Err(invalid_params(format!(
                "{method} has no {unexpected} parameter; it takes {}",
                allowed.join(", ")
            )));
        }
    }
    let name = string_param(params, "account")?;
    let account = pass_account(&snapshot.accounts, &name, params)?;

    let mailbox = match params.get("mailbox") {
        None | Some(Value::Null) => None,
        Some(Value::Array(names)) => Some(
            names
                .iter()
                .map(|name| {
                    name.as_str().map(str::to_string).ok_or_else(|| {
                        invalid_params("mailbox is an array of server mailbox names")
                    })
                })
                .collect::<Result<Vec<String>, RpcError>>()?,
        ),
        Some(_) => {
            return Err(invalid_params(
                "`--mailbox` repeats, so mailbox is an array of names on the wire",
            ))
        }
    };
    let limit = match params.get("limit") {
        None | Some(Value::Null) => {
            if quick {
                QUICK_TICK_LIMIT
            } else {
                usize::MAX
            }
        }
        Some(value) => value
            .as_u64()
            .and_then(|limit| usize::try_from(limit).ok())
            .ok_or_else(|| invalid_params("limit is a non-negative integer"))?,
    };
    let dry_run = match params.get("dry_run") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => return Err(invalid_params("dry_run is a boolean")),
    };

    Ok(PassRequest {
        method,
        account: account.clone(),
        kind: if quick {
            TickKind::Quick
        } else {
            TickKind::Full
        },
        mailbox,
        dry_run,
        limit,
        secrets: snapshot.config.secrets_backend,
    })
}

/// The configured account behind `name`, once it has something to sync.
///
/// Unknown is `-32005`; configured with no server at all is `-32006` carrying
/// `state: "local_only"`, which is the client's cue to print the skip line and
/// keep the run's exit code at zero. An account naming the retired
/// `auth_method = "oauth2"` is `-32006` with `state: "blocked"` and the
/// sentence that says how to switch it, a failure of that account alone. An
/// account whose store the daemon is still opening is `-32006` with
/// `state: "opening"` (PERSO-109): the pass would open the store a second
/// time and race the runtime start for the engine lock.
pub(super) fn syncable_account<'a>(
    accounts: &'a [AccountConfig],
    name: &str,
) -> Result<&'a AccountConfig, RpcError> {
    let account = super::account::configured_account(accounts, name)?;
    if account.is_local_only() {
        return Err(RpcError {
            code: ErrorCode::AccountNotReady.code(),
            message: format!("{name} configures no server, so it has nothing to sync"),
            data: Some(json!({"account": name, "state": "local_only"})),
        });
    }
    if account.auth_method == AuthMethod::RetiredOAuth2 {
        return Err(RpcError {
            code: ErrorCode::AccountNotReady.code(),
            message: crate::config::retired_oauth2_message(name),
            data: Some(json!({"account": name, "state": "blocked"})),
        });
    }
    super::account::opened(name)?;
    Ok(account)
}

/// The account a `sync.quick` or `sync.full` of `params` runs on:
/// [`syncable_account`], except that an account whose one server is its
/// calendar's (PERSO-318) is synced too, its pass being its calendar sync
/// alone, and is `-32006` with `state: "calendar_only"` for a dry run or a
/// mailbox, neither of which reaches a calendar.
fn pass_account<'a>(
    accounts: &'a [AccountConfig],
    name: &str,
    params: &Value,
) -> Result<&'a AccountConfig, RpcError> {
    let account = super::account::configured_account(accounts, name)?;
    if !account.syncs_only_a_calendar() {
        return syncable_account(accounts, name);
    }
    let named = |key: &str| {
        params
            .get(key)
            .is_some_and(|v| !v.is_null() && *v != json!(false))
    };
    if named("dry_run") || named("mailbox") {
        return Err(RpcError {
            code: ErrorCode::AccountNotReady.code(),
            message: format!(
                "{name} syncs only its calendar, which a dry run or a mailbox does not reach"
            ),
            data: Some(json!({"account": name, "state": "calendar_only"})),
        });
    }
    super::account::opened(name)?;
    Ok(account)
}

/// The [`Stop`] a pass of `method` runs under: the operation's token, asked at
/// every point the engine offers (PERSO-127).
///
/// The second mailbox boundary, the first with an ingested mailbox behind it,
/// is asked through [`commit_point_blocking`], which is the bare token check
/// unless the commit-hold hook is armed, so a test can hold a pass there and
/// cancel it deterministically. The engine asks from its own thread, which is
/// what lets the hook block it.
fn pass_stop(method: &'static str, token: CancelToken) -> Stop {
    Stop::new(move |point| match point {
        StopPoint::Mailbox(1) => !commit_point_blocking(method, &token),
        _ => token.is_cancelled(),
    })
}

/// One pass, then the commit-hold hook's `returned` marker, which tells a test
/// the worker is done and anything it was going to publish is published.
async fn run_pass(
    request: PassRequest,
    handle: OperationHandle,
    runtimes: Arc<RuntimeTable>,
    canonical: Arc<CanonicalState>,
    config: Arc<ConfigStore>,
) {
    let method = request.method;
    let account = request.account.name.clone();
    let dry_run = request.dry_run;
    run_pass_to_end(
        request,
        handle,
        Arc::clone(&runtimes),
        Arc::clone(&canonical),
    )
    .await;
    // A guarded pass may have created the store of an account that had none,
    // and that account's runtime then comes up now rather than at the next
    // daemon start. A no-op for every account that already has one.
    if !dry_run && runtimes.get(&account).is_none() {
        super::super::config::start_after_first_sync(&config, &runtimes, &canonical, &account)
            .await;
    }
    commit_hold_marker(method, "returned");
}

/// The first sync of an account that has never been synced, run by the daemon
/// itself after the account was added or a password of it stored
/// ([`spawn_first_sync_if_new`]), once it has a password to log in with
/// ([`missing_login_password`]).
///
/// The pass a `mp sync` with no flags would run, through the same guarded
/// body, with nothing to drain (a new account has no queued mutations). It
/// commits its outcome like any pass and then starts the runtime, so the
/// account turns `ready` on its own. A failure leaves it `blocked` with a
/// reason that says what failed and how to retry.
///
/// [`spawn_first_sync_if_new`]: super::super::config::spawn_first_sync_if_new
pub async fn first_sync(
    config: Arc<ConfigStore>,
    runtimes: Arc<RuntimeTable>,
    canonical: Arc<CanonicalState>,
    account: String,
) {
    let mark = FirstSyncMark {
        runtimes: Arc::clone(&runtimes),
        account: account.clone(),
    };
    let snapshot = config.snapshot();
    let Some(cfg) = snapshot
        .accounts
        .iter()
        .find(|a| a.name == account)
        .cloned()
    else {
        return;
    };
    if cfg.syncs_only_a_calendar() {
        first_calendar_store(config, runtimes, canonical, mark, cfg).await;
        return;
    }
    let request = PassRequest {
        method: "sync.quick",
        account: cfg,
        kind: TickKind::Quick,
        mailbox: None,
        dry_run: false,
        limit: QUICK_TICK_LIMIT,
        secrets: snapshot.config.secrets_backend,
    };
    if let Some(reason) = missing_login_password(&request.account, request.secrets).await {
        let still_missing = || async {
            missing_login_password(&request.account, request.secrets)
                .await
                .is_some()
        };
        wait_for_password(&config, &runtimes, &canonical, mark, reason, still_missing).await;
        return;
    }
    log::info!("[daemon] {account} has no local store yet; running its first sync");
    let observations = ObservationSink::default();
    // Counted from before the pass commits a row until its patches are
    // published (D3g).
    let change = super::super::list_patch::begin(&canonical, &request.account.name);
    let result = async {
        let targets =
            resolve_targets(&request.account, None).map_err(|e| anyhow::anyhow!(e.message))?;
        super::open_secrets(&account, request.secrets).map_err(|e| anyhow::anyhow!(e.message))?;
        body(&request, &targets, Stop::new(|_| false), &observations).await
    }
    .await;
    // Whatever the pass returned: a first sync that fails half way has
    // committed the rows it got to (PERSO-234).
    index_contacts(&request, &canonical, &observations).await;
    super::super::list_patch::enqueue_listed(
        &canonical,
        &request.account.name,
        observations.take_listed(),
        change,
    );
    // The pass has released the engine lock, so from here a swap may start
    // the runtime itself; whichever of the two gets there first wins, and
    // `take_failure` keeps it to one.
    drop(mark);
    match result {
        Ok(Some(pass)) => {
            let outcome = from_sync_result(&account, &pass, 0, None);
            canonical.apply(super::super::state::Change::SyncCompleted(outcome));
            log::info!("[daemon] {account} finished its first sync");
            super::super::config::start_after_first_sync(&config, &runtimes, &canonical, &account)
                .await;
            // A quick first sync of a large Graph mailbox takes only its newest
            // window; the runtime drains the rest a tick at a time, starting
            // now rather than an interval after it started (PERSO-172).
            // Whoever started the runtime, this pass or a swap, it is in the
            // table by now.
            if !pass.backlogged.is_empty() {
                if let Some(runtime) = runtimes.get(&account) {
                    log::info!(
                        "[daemon] {account}'s first sync left older mail in {}; draining it now",
                        pass.backlogged.join(", ")
                    );
                    runtime.note_backlog();
                }
            }
        }
        // Another process holds the engine lock and is syncing it: its pass
        // creates the store, and a `mp sync` routed here starts the runtime.
        Ok(None) => log::info!("[daemon] {account}'s first sync is another engine's"),
        Err(e) => {
            let reason = format!(
                "the first sync of {account} failed: {e:#}; fix the account and run `{}`",
                mp_core::mp_command::here(&["sync", "-A", &account])
            );
            // Still no runtime, so the table still holds the failed start this
            // replaces; a swap that removed the account meanwhile wins.
            if runtimes.get(&account).is_none()
                && config.accounts().iter().any(|a| a.name == account)
            {
                canonical.apply(super::super::config::blocked_by_failure(
                    &runtimes, &account, reason,
                ));
            }
        }
    }
}

/// The first sync of an account whose one server is its calendar's
/// (PERSO-318): no mail pass, only the store its calendar cache lives in,
/// and then the runtime, whose first scheduled tick syncs the calendar a few
/// seconds later ([`super::super::runtime::scheduler::STARTUP_TICK`]). A
/// store that cannot be created leaves the account `blocked` with why.
async fn first_calendar_store(
    config: Arc<ConfigStore>,
    runtimes: Arc<RuntimeTable>,
    canonical: Arc<CanonicalState>,
    mark: FirstSyncMark,
    cfg: AccountConfig,
) {
    let account = cfg.name.clone();
    log::info!("[daemon] {account} syncs only its calendar; creating its local store");
    let path = crate::config::store_path(&account);
    let created = tokio::task::spawn_blocking(move || crate::store::Store::open(path).map(drop))
        .await
        .map_err(|e| anyhow::anyhow!("the store task {e}"))
        .and_then(|created| created);
    drop(mark);
    match created {
        Ok(()) => {
            super::super::config::start_after_first_sync(&config, &runtimes, &canonical, &account)
                .await;
        }
        Err(e) => {
            let reason = format!("creating the local store of {account} failed: {e:#}");
            if runtimes.get(&account).is_none()
                && config.accounts().iter().any(|a| a.name == account)
            {
                canonical.apply(super::super::config::blocked_by_failure(
                    &runtimes, &account, reason,
                ));
            }
        }
    }
}

/// Why a password account's first sync cannot log in yet: neither its IMAP
/// password nor the SMTP one the login falls back to is stored (PERSO-199).
///
/// The wizards write the account before they store its passwords, since
/// `config.set_password` refuses an account the configuration does not name,
/// so a first sync started by the write would log in with no password, or
/// with the SMTP fallback before the IMAP password arrives, and a refused
/// login is held for minutes, then an hour (PERSO-296). It waits instead, and the
/// `config.set_password` that stores a password starts it; the wizards store
/// the IMAP password first, so the fallback only serves an account that has
/// no IMAP password of its own.
async fn missing_login_password(
    account: &AccountConfig,
    secrets: crate::secrets::SecretsBackendKind,
) -> Option<String> {
    if account.auth_method != AuthMethod::Password {
        return None;
    }
    let account = account.clone();
    tokio::task::spawn_blocking(move || {
        crate::secrets::init(secrets).ok()?;
        match ImapConfig::load(&account) {
            Err(e) if crate::secrets::is_missing(&e) => Some(e.to_string()),
            _ => None,
        }
    })
    .await
    .ok()
    .flatten()
}

/// A first sync that found no password to log in with ([`missing_login_password`]
/// gave `reason`): the account shows `blocked` with the reason, and the
/// `config.set_password` that stores a password starts the first sync again.
///
/// That `config.set_password` finds the first-sync `mark` held while this one
/// runs and starts nothing, so a password stored between the check and the
/// blocked state would be left waiting with the account blocked (PERSO-199).
/// The mark goes once the blocked state is in, and `still_missing` reads the
/// store once more: a password stored before that read is found by it, and
/// one stored after finds no mark and starts the sync itself. No lock is held
/// across the read.
async fn wait_for_password<F>(
    config: &Arc<ConfigStore>,
    runtimes: &Arc<RuntimeTable>,
    canonical: &Arc<CanonicalState>,
    mark: FirstSyncMark,
    reason: String,
    still_missing: impl FnOnce() -> F,
) where
    F: std::future::Future<Output = bool>,
{
    let account = mark.account.clone();
    log::info!("[daemon] {account}'s first sync waits for its password");
    if runtimes.get(&account).is_none() && config.accounts().iter().any(|a| a.name == account) {
        canonical.apply(super::super::config::blocked_by_failure(
            runtimes, &account, reason,
        ));
    }
    drop(mark);
    if !still_missing().await {
        log::info!("[daemon] {account}'s password arrived while its first sync waited");
        super::super::config::spawn_first_sync_if_new(config, runtimes, canonical, &account);
    }
}

/// The in-flight mark of a first sync ([`RuntimeTable::begin_first_sync`]),
/// cleared when dropped, so a first sync that returns early or panics does
/// not leave its account unstartable.
struct FirstSyncMark {
    runtimes: Arc<RuntimeTable>,
    account: String,
}

impl Drop for FirstSyncMark {
    fn drop(&mut self) {
        self.runtimes.end_first_sync(&self.account);
    }
}

/// One pass, from the head drain to the committed outcome.
///
/// Every exit after the body checks the token first: a cancelled pass returns
/// without a result and without a `sync.completed`, because the registry
/// settled it `cancelled` when the cancel landed, and publishes only the
/// counts of what it ingested before the stop ([`publish_cancelled`]).
async fn run_pass_to_end(
    request: PassRequest,
    handle: OperationHandle,
    runtimes: Arc<RuntimeTable>,
    canonical: Arc<CanonicalState>,
) {
    handle.set_running();
    if request.account.syncs_only_a_calendar() {
        return calendar_pass(request, handle, runtimes, canonical).await;
    }
    let stop = pass_stop(request.method, handle.token.clone());
    // Before the drains, exactly as `mp sync` resolved its targets before its
    // tick: a `--mailbox` nothing configures must not drain a queue on its way
    // to being refused.
    let targets = match resolve_targets(&request.account, request.mailbox.as_deref()) {
        Ok(targets) => targets,
        Err(e) => return handle.fail(DomainError::from(e)),
    };
    if let Err(e) = super::open_secrets(&request.account.name, request.secrets) {
        return handle.fail(DomainError::from(e));
    }

    // The runtime's tick when this daemon is the account's engine and the
    // request is one the tick can carry; the guarded pass otherwise. A quick
    // pass's own `limit` (`mp sync -n N`) bounds the tick it runs, so it
    // syncs the calendar, reconciles the drafts and notes a backlog as every
    // tick does, and waits for a tick already running instead of running
    // beside it, then runs or joins one that starts after it (PERSO-258).
    let runtime_tick = request.mailbox.is_none()
        && !request.dry_run
        && runtimes.get(request.account.name.as_str()).is_some();
    if runtime_tick {
        let outcome = tick_and_commit_until(
            &runtimes,
            &canonical,
            &request.account.name,
            request.kind,
            Some(request.limit),
            stop,
            &handle.token,
        )
        .await
        .filter(|outcome| !outcome.blocked);
        // A tick a cancel stopped, this pass's or that of another pass
        // awaiting the same tick, is a cancelled sync for this pass too
        // (PERSO-321): saying it succeeded would claim a pass that did not
        // finish.
        if outcome.as_ref().is_some_and(|outcome| outcome.stopped) {
            handle.cancel();
        }
        if handle.token.is_cancelled() {
            return publish_cancelled(&request, &canonical).await;
        }
        return match outcome {
            None => handle.succeed(blocked_result()),
            Some(outcome) => match outcome.error {
                Some(ref error) => handle.fail(DomainError::internal(error.clone())),
                None => {
                    let mut result = ran_result(outcome.sync.as_ref());
                    if let Some(joined) = joined_another_bound(&request, &outcome) {
                        result["joined"] = joined;
                    }
                    handle.succeed(result)
                }
            },
        };
    }

    let failed_mutations = Arc::new(AtomicU64::new(0));
    let observations = ObservationSink::default();
    // Counted from before the pass commits a row until its patches are
    // published (D3g).
    let change = super::super::list_patch::begin(&canonical, &request.account.name);
    let head = || drain(&request, &handle, &failed_mutations, &observations, false);
    let tail = || drain(&request, &handle, &failed_mutations, &observations, true);
    let (_status, result) = run_tick_with_drains(
        head,
        || async {
            handle.report(Progress {
                phase: Phase::Body.as_str().to_string(),
                done: 0,
                total: None,
                message: None,
                outcome: None,
            });
            body(&request, &targets, stop, &observations).await
        },
        tail,
    )
    .await;
    // Before any exit: a pass cancelled or failing half way has committed the
    // rows it got to, and the next pass resumes past them (PERSO-234).
    index_contacts(&request, &canonical, &observations).await;
    super::super::list_patch::enqueue_listed(
        &canonical,
        &request.account.name,
        observations.take_listed(),
        change,
    );
    if failed_mutations.load(Ordering::SeqCst) > 0 {
        super::super::list_patch::enqueue_rolled_back(&canonical, &request.account.name, None);
    }
    if handle.token.is_cancelled() {
        return publish_cancelled(&request, &canonical).await;
    }

    match result {
        Err(e) => handle.fail(DomainError::internal(format!("{e:#}"))),
        // Another process is this account's engine (#0122): nothing ran, no
        // session was opened, and that is a success the client renders as a
        // skip rather than a summary of a pass that never happened.
        Ok(None) => handle.succeed(blocked_result()),
        Ok(Some(mut pass)) => {
            let outcome = from_sync_result(
                &request.account.name,
                &pass,
                failed_mutations.load(Ordering::SeqCst),
                None,
            );
            if !request.dry_run {
                // A dry run publishes nothing: an outcome counting what *would*
                // have been ingested would read, to every other client, as mail
                // that arrived.
                canonical.apply(super::super::state::Change::SyncCompleted(outcome.clone()));
            }
            hand_arrivals_to_runtime(&runtimes, &request.account.name, request.dry_run, &mut pass);
            handle.succeed(ran_result(Some(&outcome)));
        }
    }
}

/// The pass of an account whose one server is its calendar's (PERSO-318):
/// its runtime's tick, which for it is the calendar sync alone, so it
/// answers the calendar's report or fails with the calendar's error. An
/// account whose runtime is not up yet (its store is being created) has the
/// calendar synced here, under the same calendar lock, and [`run_pass`] then
/// starts its runtime.
async fn calendar_pass(
    request: PassRequest,
    handle: OperationHandle,
    runtimes: Arc<RuntimeTable>,
    canonical: Arc<CanonicalState>,
) {
    if let Err(e) = super::open_secrets(&request.account.name, request.secrets) {
        return handle.fail(DomainError::from(e));
    }
    let name = request.account.name.as_str();
    if runtimes.get(name).is_some() {
        let stop = pass_stop(request.method, handle.token.clone());
        let outcome = tick_and_commit_until(
            &runtimes,
            &canonical,
            name,
            request.kind,
            None,
            stop,
            &handle.token,
        )
        .await
        .filter(|outcome| !outcome.blocked);
        if handle.token.is_cancelled() {
            return;
        }
        return match outcome {
            None => handle.succeed(blocked_result()),
            Some(outcome) => match outcome.error {
                Some(error) => handle.fail(DomainError::internal(error)),
                None => handle.succeed(calendar_result(outcome.calendar.unwrap_or_default())),
            },
        };
    }
    use crate::calendar_sync::Polled;
    let cfg = request.account.clone();
    let polled = off_thread("the calendar sync", move || async move {
        crate::calendar_sync::poll_account(&cfg, chrono::Utc::now()).await
    })
    .await;
    match polled {
        Ok(Polled::Synced(report)) => {
            if report.changed() {
                canonical.publish(super::calendar::calendar_changed(name));
            }
            handle.succeed(calendar_result(mp_protocol::calendar::CalendarSynced {
                calendars: report.calendars,
                upserts: report.upserts,
                removed: report.removed,
                failed: report.failed,
            }))
        }
        Ok(Polled::NoBackend) => handle.succeed(calendar_result(Default::default())),
        Ok(Polled::Failed { error, .. }) => handle.fail(DomainError::internal(error)),
        Err(e) => handle.fail(DomainError::internal(format!("{e:#}"))),
    }
}

/// The result of a calendar-only account's pass (PERSO-318): no mail
/// outcome, and what its calendar sync did.
fn calendar_result(synced: mp_protocol::calendar::CalendarSynced) -> Value {
    json!({"blocked": false, "outcome": null, "calendar": synced})
}

/// Hand the new inbox mail of a guarded pass to the account's runtime, when
/// it has one and the pass was not a dry run (PERSO-186): a `mp sync
/// --mailbox INBOX` moves the mailbox's top past it, so no later tick would
/// announce it, and the runtime queues it for the judges and the arrival
/// runner as for a tick of its own ([`AccountRuntime::note_pass`]).
///
/// [`AccountRuntime::note_pass`]: crate::daemon::runtime::account::AccountRuntime::note_pass
fn hand_arrivals_to_runtime(
    runtimes: &RuntimeTable,
    account: &str,
    dry_run: bool,
    pass: &mut SyncResult,
) {
    if dry_run {
        return;
    }
    if let Some(runtime) = runtimes.get(account) {
        runtime.note_pass(std::mem::take(&mut pass.new_inbox_mail));
    }
}

/// Fold the rows a pass inserted into the account's contact index and
/// announce the write, whatever the pass returned (PERSO-234). A dry run
/// inserted nothing.
async fn index_contacts(
    request: &PassRequest,
    canonical: &CanonicalState,
    observations: &ObservationSink,
) {
    if request.dry_run {
        return;
    }
    let account = &request.account;
    if let Some(contacts) =
        crate::contacts::hooks::bump_after_sync_off_reactor(account, observations.take()).await
    {
        canonical.publish(super::contact::contact_changed(&account.name, contacts));
    }
}

/// What a cancelled pass publishes: the counts of the mailboxes it ingested
/// before the stop, and nothing else (PERSO-133).
///
/// The mailboxes it kept are in the store, and no `sync.completed` will tell
/// another client to re-read them, so their counts are announced exactly as a
/// drain announces its own: compared against the canonical state, which skips
/// every mailbox the pass did not move. No outcome is committed, so the
/// account's `sync_health` is untouched. A dry run wrote nothing and
/// publishes nothing.
async fn publish_cancelled(request: &PassRequest, canonical: &Arc<CanonicalState>) {
    if !request.dry_run {
        publish_changed_counts(canonical, &request.account).await;
    }
}

/// The result of a pass another engine was already running (#0122).
fn blocked_result() -> Value {
    json!({"blocked": true, "outcome": null})
}

/// What a pass that joined a tick already running answers under `joined`
/// (`{"limit": N}`), so the client can say it got fewer messages than it
/// asked for; `None` for a pass that ran its own tick, or joined one that
/// takes as many as it asked or more.
fn joined_another_bound(
    request: &PassRequest,
    outcome: &crate::daemon::runtime::account::TickOutcome,
) -> Option<Value> {
    joined_smaller(
        outcome.joined,
        pass_limit(request.kind, request.limit),
        outcome.limit,
    )
    .map(|limit| json!({ "limit": limit }))
}

/// The bound of the tick a pass joined, when it is smaller than the `asked`
/// one: a pass that joined a tick taking as many or more got what it asked
/// for, which needs no word.
fn joined_smaller(joined: bool, asked: usize, ran: usize) -> Option<usize> {
    (joined && ran < asked).then_some(ran)
}

/// The result of a pass that ran: its `sync.completed` payload and nothing
/// beside it. The pass's new inbox mail reaches a client as `mail.arrived`,
/// once the blocked senders and the hooks have judged it (PERSO-186), so the
/// answer carries no list of its own (PERSO-306).
fn ran_result(outcome: Option<&SyncCompleted>) -> Value {
    json!({"blocked": false, "outcome": outcome})
}

/// One end of the tick: the outbox, then the mutation queue, each reported as
/// its own phase.
///
/// The status suffix [`run_tick_with_drains`] wants is always empty here: this
/// path reports through `operation.progress`, and the string was only ever the
/// TUI's status line.
async fn drain(
    request: &PassRequest,
    handle: &OperationHandle,
    failed_mutations: &AtomicU64,
    observations: &ObservationSink,
    tail: bool,
) -> String {
    let (outbox, mutations) = if tail {
        (Phase::TailOutbox, Phase::TailMutations)
    } else {
        (Phase::HeadOutbox, Phase::HeadMutations)
    };
    // A dry run touches nothing, so it drains nothing either: the queues hold
    // work the user has not asked this invocation to do.
    if request.dry_run {
        return String::new();
    }

    let account = Arc::new(request.account.clone());
    let drained = {
        let account = Arc::clone(&account);
        off_thread("the outbox drain", move || async move {
            crate::send::resume_outbox(&account).await
        })
        .await
    };
    let report = match &drained {
        Ok(drained) => (drained.completed > 0 || drained.still_open > 0).then(|| {
            (
                drained.completed as u64,
                (drained.still_open + drained.awaiting_submission) as u64,
            )
        }),
        Err(_) => None,
    };
    handle.report(Progress {
        phase: outbox.as_str().to_string(),
        done: report.map(|(completed, _)| completed).unwrap_or_default(),
        total: report.map(|(_, pending)| pending),
        message: None,
        outcome: None,
    });

    let ops = {
        let account = Arc::clone(&account);
        off_thread("the mutation-queue drain", move || async move {
            crate::pending_ops::resume_account(&account).await
        })
        .await
        .and_then(|inner| inner)
    };
    if let Ok(Some(ops)) = &ops {
        for mailbox in &ops.restored {
            observations.push_reset(mailbox);
        }
    }
    let (done, total, message) = match ops {
        Ok(Some(ops)) if ops.completed > 0 || ops.failed > 0 => {
            failed_mutations.fetch_add(ops.failed as u64, Ordering::SeqCst);
            (ops.completed as u64, Some(ops.failed as u64), None)
        }
        Ok(_) => (0, None, None),
        // Loud and not fatal: the queue is retried on the next tick, so a drain
        // that could not run may not turn a sync that worked into a failure.
        Err(e) => {
            log::warn!(
                "[pending_ops] draining {} at {mutations:?} failed: {e:#}",
                request.account.name
            );
            (0, None, Some(format!("{e:#}")))
        }
    };
    handle.report(Progress {
        phase: mutations.as_str().to_string(),
        done,
        total,
        message,
        outcome: None,
    });
    String::new()
}

/// The pass itself, guarded by the account's engine lock.
///
/// `Ok(None)` means another engine holds that lock. No body-fetch deadline is
/// passed on either transport (#0113): this is the guarded pass of
/// `mp sync --mailbox`, `mp sync --dry-run` and an account's first sync, which
/// the runtime's tick cannot carry and which must not stop early. A `mp sync`
/// of the whole account on a daemon that is the account's engine runs as a
/// tick instead and carries the budget.
async fn body(
    request: &PassRequest,
    targets: &[SyncTarget],
    stop: Stop,
    observations: &ObservationSink,
) -> anyhow::Result<Option<SyncResult>> {
    let account = Arc::new(request.account.clone());
    let observations = observations.clone();
    let targets = targets.to_vec();
    let (limit, dry_run) = (pass_limit(request.kind, request.limit), request.dry_run);
    // A pass over the whole account lists the server first, as a runtime's
    // first tick does (#0141): an account's first sync, which runs before
    // its runtime exists, then covers every folder it will keep rather than
    // only the configured ones. A dry run writes nothing, the listing
    // included, and a `--mailbox` pass has its folders already.
    // The listing writes the store, so it takes the engine's turn first and
    // lists nothing while another engine holds it: the pass that follows then
    // reports itself blocked, having opened no session at all (#0122).
    // An account whose transport cannot even be configured (no password yet)
    // takes no turn either: the pass fails on the same load a moment later,
    // and the lock stays free for whoever fixes the account.
    let discover = request.mailbox.is_none() && !dry_run;
    off_thread("the sync body", move || async move {
        let configured = if account.auth_method == AuthMethod::Graph {
            crate::config::GraphConfig::load(&account).is_ok()
        } else {
            ImapConfig::load(&account).is_ok()
        };
        let targets = if discover && configured {
            match crate::engine_lock::EngineLock::take_turn(&account.name) {
                Ok(Some(_turn)) => {
                    if let Err(e) = crate::catalogue::discover::refresh(&account).await {
                        log::warn!(
                            "[catalogue] listing the folders of {} failed; syncing the ones it \
                             knew: {e:#}",
                            account.name
                        );
                    }
                }
                Ok(None) => {}
                Err(e) => log::warn!("[catalogue] the engine lock of {}: {e:#}", account.name),
            }
            crate::catalogue::Catalogue::load(&account).targets()
        } else {
            targets
        };
        let pass = if account.auth_method == AuthMethod::Graph {
            let graph = crate::config::GraphConfig::load(&account)?;
            // The Graph path is not guarded yet (#0122 covers the IMAP ingest),
            // so it always reports a pass that ran.
            crate::graph::sync_mailboxes(
                &graph,
                &account.name,
                &targets,
                limit,
                dry_run,
                Some(&stop),
                &observations,
            )
            .await
            .map(Some)
        } else {
            let imap = ImapConfig::load(&account)?;
            crate::imap_client::sync_mailboxes(
                &imap,
                &account.name,
                &targets,
                limit,
                dry_run,
                None,
                Some(stop),
                &observations,
            )
            .await
        };
        // The account's whole list, whatever folders this pass synced: the
        // ones a tick syncs, as the runtime's tick reports it (PERSO-334).
        pass.map(|pass| {
            pass.map(|mut pass| {
                let ticking = crate::catalogue::Catalogue::load(&account).targets();
                crate::sync::retain_given_up_of(&mut pass.given_up, &ticking);
                pass
            })
        })
    })
    .await
    .and_then(|inner| inner)
}

/// How many new messages per mailbox a pass of `kind` downloads, on either
/// transport: a quick pass's own bound, and none on a full one, whatever bound
/// the request carried.
///
/// The Graph branch used to pass `limit` through and ignore the kind, so a
/// `sync.full` with a `limit` was a capped pass on Graph and an unbounded one
/// on IMAP (PERSO-172); a capped pass also takes the delta path where a full
/// one relists the folder ([`crate::graph`]'s `delta_verdict`).
fn pass_limit(kind: TickKind, limit: usize) -> usize {
    crate::daemon::runtime::account::tick_bound(kind, Some(limit))
}

/// The mailboxes one pass covers: the ones `--mailbox` named, or every folder
/// the account's catalogue syncs (#0141).
///
/// A named mailbox resolves through [`Catalogue::sync_target`]: a configured
/// one through its configured mapping, so both halves of the target come
/// from one place (#0064), and any other folder the server lists under its
/// own name.
fn resolve_targets(
    account: &AccountConfig,
    wanted: Option<&[String]>,
) -> Result<Vec<SyncTarget>, RpcError> {
    let catalogue = crate::catalogue::Catalogue::load(account);
    let Some(wanted) = wanted else {
        return Ok(catalogue.targets());
    };
    wanted
        .iter()
        .map(|name| catalogue.sync_target(account, name).map_err(invalid_params))
        .collect()
}

// ---------------------------------------------------------------------------
// sync.watch
// ---------------------------------------------------------------------------

/// `sync.watch`: one IDLE on this build's one watched mailbox.
pub struct SyncWatch {
    /// The live configuration, so a reload is visible to the next watch.
    pub config: Arc<ConfigStore>,
    /// The registry the operation is started in.
    pub operations: Arc<OperationRegistry>,
}

impl Method for SyncWatch {
    fn spec(&self) -> MethodSpec {
        SYNC_METHOD_SPECS[2]
    }

    fn call<'a>(
        &'a self,
        ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(async move {
            let snapshot = self.config.snapshot();
            let name = string_param(&params, "account")?;
            let account = super::account::configured_account(&snapshot.accounts, &name)?;
            match params.get("mailbox") {
                None | Some(Value::Null) => {}
                Some(Value::String(mailbox)) if mailbox.eq_ignore_ascii_case(WATCHED_MAILBOX) => {}
                Some(mailbox) => {
                    return Err(DomainError::invalid_params(format!(
                        "this daemon watches {WATCHED_MAILBOX} only; \
                         watching {mailbox} is not supported yet"
                    ))
                    .with_data(json!({"account": name, "mailbox": mailbox})))
                }
            }
            if account.auth_method == AuthMethod::Graph {
                return Err(DomainError::internal(
                    "IMAP IDLE watch is not supported for Graph accounts. Use 'mp sync' instead.",
                ));
            }
            // Resolved before an id is issued, so `mp watch`'s refusal is the
            // call's error and the "Watching …" line is only ever printed over
            // a watch that started.
            super::open_secrets(&name, snapshot.config.secrets_backend)?;
            let imap = ImapConfig::load(account)
                .map_err(|e| DomainError::from(super::server_error(&name, &e)))?;

            let (id, handle) = self.operations.start(
                ConnectionId(ctx.connection_id),
                CancelScope::ClientScoped,
                "sync.watch",
            );
            tokio::spawn(run_watch(imap, handle));
            Ok(Outcome::query(json!({"operation_id": id.as_str()})))
        })
    }
}

/// The watch: bounded IDLE rounds until the mailbox changes, the token is shut,
/// or the session fails.
///
/// The round bound is what makes the cancellation observable: the IMAP session
/// runs on a thread of its own, so the only place this task can notice a shut
/// token is between two rounds.
async fn run_watch(imap: ImapConfig, handle: OperationHandle) {
    handle.set_running();
    let imap = Arc::new(imap);
    loop {
        if handle.token.is_cancelled() {
            return;
        }
        let imap = Arc::clone(&imap);
        let round = off_thread("the IDLE watch", move || async move {
            crate::imap_client::watch_mailbox(&imap, WATCHED_MAILBOX, Some(WATCH_ROUND.as_secs()))
                .await
        })
        .await
        .and_then(|inner| inner);
        match round {
            Ok(WATCH_TIMED_OUT) => continue,
            Ok(_) => {
                return handle.succeed(json!({"mailbox": WATCHED_MAILBOX, "changed": true}));
            }
            Err(e) => return handle.fail(DomainError::internal(format!("{e:#}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pass that joined a tick says so only when that tick takes fewer
    /// messages than it asked for, which the runtime's rule no longer lets a
    /// client's pass do (PERSO-258): `-n 150` or a full pass on a tick of
    /// 100, never `-n 2` on it or a pass that ran its own.
    #[test]
    fn a_joined_pass_is_reported_only_when_it_got_fewer() {
        assert_eq!(joined_smaller(true, 150, QUICK_TICK_LIMIT), Some(100));
        assert_eq!(
            joined_smaller(true, usize::MAX, QUICK_TICK_LIMIT),
            Some(100)
        );
        assert_eq!(joined_smaller(true, 500, 2), Some(2));
        assert_eq!(joined_smaller(true, 2, QUICK_TICK_LIMIT), None);
        assert_eq!(joined_smaller(true, QUICK_TICK_LIMIT, usize::MAX), None);
        assert_eq!(
            joined_smaller(true, QUICK_TICK_LIMIT, QUICK_TICK_LIMIT),
            None
        );
        assert_eq!(joined_smaller(false, 150, 2), None);
    }

    /// The array is the family, in method-name order, with the one
    /// client-scoped method the plan names.
    #[test]
    fn the_family_declares_two_durable_passes_and_a_client_scoped_watch() {
        let names: Vec<&str> = SYNC_METHOD_SPECS.iter().map(|spec| spec.name).collect();
        assert_eq!(names, vec!["sync.full", "sync.quick", "sync.watch"]);
        assert_eq!(SYNC_METHOD_SPECS[0].cancel_scope, CancelScope::Durable);
        assert_eq!(SYNC_METHOD_SPECS[1].cancel_scope, CancelScope::Durable);
        assert_eq!(SYNC_METHOD_SPECS[2].cancel_scope, CancelScope::ClientScoped);
    }

    /// Every phase name is distinct, which is what makes the tail label
    /// derivable from it.
    #[test]
    fn the_five_phase_names_are_distinct() {
        let mut names = [
            Phase::HeadOutbox.as_str(),
            Phase::HeadMutations.as_str(),
            Phase::Body.as_str(),
            Phase::TailOutbox.as_str(),
            Phase::TailMutations.as_str(),
        ];
        names.sort_unstable();
        let count = names.len();
        let mut unique = names.to_vec();
        unique.dedup();
        assert_eq!(unique.len(), count);
        assert!(Phase::TailOutbox.is_tail() && !Phase::HeadOutbox.is_tail());
    }

    /// PERSO-172: one kind-to-bound mapping for both transports, so a
    /// `sync.full` carrying a `limit` is unbounded on Graph as it always was
    /// on IMAP, and a quick pass keeps the bound it asked for.
    #[test]
    fn a_full_pass_is_unbounded_and_a_quick_one_keeps_its_bound() {
        assert_eq!(pass_limit(TickKind::Full, 5), usize::MAX);
        assert_eq!(pass_limit(TickKind::Full, usize::MAX), usize::MAX);
        assert_eq!(
            pass_limit(TickKind::Quick, QUICK_TICK_LIMIT),
            QUICK_TICK_LIMIT
        );
        assert_eq!(pass_limit(TickKind::Quick, 2500), 2500);
    }

    /// PERSO-306: a pass answers `{blocked, outcome}` and nothing beside them,
    /// whether it ran or another engine held the account; the arrivals of a
    /// pass reach a client as `mail.arrived`, never through its answer.
    #[test]
    fn a_pass_answers_blocked_and_outcome_and_nothing_else() {
        let keys = |answer: &Value| {
            let mut keys: Vec<String> = answer
                .as_object()
                .expect("a pass answers an object")
                .keys()
                .cloned()
                .collect();
            keys.sort();
            keys
        };
        let blocked = blocked_result();
        assert_eq!(keys(&blocked), ["blocked", "outcome"]);
        assert_eq!(blocked, json!({"blocked": true, "outcome": null}));

        let outcome = from_sync_result("alpha", &SyncResult::default(), 0, None);
        let ran = ran_result(Some(&outcome));
        assert_eq!(keys(&ran), ["blocked", "outcome"]);
        assert_eq!(ran, json!({"blocked": false, "outcome": outcome}));
    }

    /// PERSO-186: a guarded pass (`mp sync --mailbox INBOX`) of an account
    /// whose runtime is up hands its arrivals to that runtime, which queues
    /// them for the judges and the arrival runner as for a tick; a dry run
    /// and an account with no runtime hand over nothing.
    #[tokio::test]
    async fn a_guarded_pass_hands_its_arrivals_to_the_accounts_runtime() {
        use futures::future::FutureExt;

        let dir = tempfile::tempdir().unwrap();
        let quiet: crate::daemon::runtime::account::DrainHook =
            Arc::new(|_ctx| async { String::new() }.boxed());
        let hooks = crate::daemon::runtime::account::TickHooks {
            outbox: Arc::clone(&quiet),
            mutations: quiet,
            body: Arc::new(|_ctx| async { Ok(()) }.boxed()),
        };
        let cfg = AccountConfig {
            name: "alpha".to_string(),
            ..Default::default()
        };
        let runtimes = RuntimeTable::default();
        runtimes.insert(Arc::new(
            crate::daemon::runtime::account::AccountRuntime::start_at_with_hooks(
                dir.path(),
                cfg,
                1,
                hooks,
            )
            .unwrap(),
        ));
        let pass = || SyncResult {
            new_inbox_mail: vec![crate::sync::InboxArrival {
                row_id: 3,
                message_id: "<three@example.com>".to_string(),
                from: "ada@example.com".to_string(),
                subject: "Engine".to_string(),
            }],
            ..SyncResult::default()
        };
        let queued = || {
            let runtime = runtimes.get("alpha").unwrap();
            let through = *runtime.judging().borrow();
            runtime.take_arrivals(through)
        };

        hand_arrivals_to_runtime(&runtimes, "alpha", true, &mut pass());
        assert!(queued().is_empty(), "a dry run ingested nothing");
        hand_arrivals_to_runtime(&runtimes, "beta", false, &mut pass());
        assert!(queued().is_empty(), "another account's pass");

        let mut ran = pass();
        hand_arrivals_to_runtime(&runtimes, "alpha", false, &mut ran);
        assert_eq!(queued(), pass().new_inbox_mail);
        assert!(ran.new_inbox_mail.is_empty(), "handed over, not copied");
    }

    /// A new password account whose first sync found no password, in a
    /// daemon of its own: no store, no runtime, the first sync marked in
    /// flight as `spawn_first_sync_if_new` leaves it.
    struct Waiting {
        account: &'static str,
        config: Arc<ConfigStore>,
        runtimes: Arc<RuntimeTable>,
        canonical: Arc<CanonicalState>,
        _data: crate::config::test_env::DataDirOverride,
        _config: crate::config::test_env::ConfigDirOverride,
        _dir: tempfile::TempDir,
    }

    impl Waiting {
        fn new() -> (Self, FirstSyncMark) {
            let account = "zz-first-sync-password";
            let dir = tempfile::tempdir().expect("tempdir");
            // Thread-local, and the test's runtime is current-thread, so every
            // step below resolves the store path under it.
            let data = crate::config::test_env::DataDirOverride::set(dir.path());
            let config_dir = crate::config::test_env::ConfigDirOverride::new(dir.path());
            let text = format!(
                "[[accounts]]\nname = \"{account}\"\n\n[accounts.imap]\nhost = \"imap.example.com\"\n"
            );
            let document = super::super::super::config::validate_document(
                &text,
                std::path::Path::new("/c/config.toml"),
            )
            .expect("a valid document");
            let config = Arc::new(ConfigStore::new(
                std::path::PathBuf::from("/c/config.toml"),
                super::super::super::config::ConfigState::Ok,
                document,
                true,
            ));
            let runtimes = Arc::new(RuntimeTable::default());
            let canonical = Arc::new(CanonicalState::new(
                crate::daemon::state::InstanceId::new("test"),
                Vec::new(),
            ));
            assert!(runtimes.begin_first_sync(account));
            let mark = FirstSyncMark {
                runtimes: Arc::clone(&runtimes),
                account: account.to_string(),
            };
            let waiting = Self {
                account,
                config,
                runtimes,
                canonical,
                _data: data,
                _config: config_dir,
                _dir: dir,
            };
            (waiting, mark)
        }

        /// What `config.set_password` does once it stored a password.
        fn password_stored(&self) {
            super::super::super::config::spawn_first_sync_if_new(
                &self.config,
                &self.runtimes,
                &self.canonical,
                self.account,
            );
        }

        fn blocked(&self) -> bool {
            matches!(
                self.runtimes.health_of(self.account),
                crate::daemon::server::RuntimeHealth::Failed(reason) if reason == NO_PASSWORD
            )
        }
    }

    const NO_PASSWORD: &str = "No IMAP password is stored for account 'zz-first-sync-password', \
         nor an SMTP password to fall back to.";

    /// The only password arrives between the first sync's check that found
    /// none and its blocked state: the `config.set_password` that stored it
    /// finds the first sync still marked and starts nothing, so the waiting
    /// first sync reads the store once more after letting go of the mark and
    /// starts the sync itself, rather than leaving the account blocked with
    /// a password stored (PERSO-199). The test's runtime is current-thread
    /// and nothing awaits after the call, so the first sync it spawns is
    /// never polled: the mark it took is what shows it was started.
    #[tokio::test]
    async fn a_password_stored_while_the_first_sync_waits_starts_it() {
        let (waiting, mark) = Waiting::new();
        // The check has read the store and found no password; now one is
        // stored, and its `config.set_password` finds the mark held.
        waiting.password_stored();
        assert!(
            !waiting.runtimes.begin_first_sync(waiting.account),
            "the waiting first sync still holds the mark"
        );

        let still_missing = || async { false };
        wait_for_password(
            &waiting.config,
            &waiting.runtimes,
            &waiting.canonical,
            mark,
            NO_PASSWORD.to_string(),
            still_missing,
        )
        .await;

        assert!(
            waiting.runtimes.first_sync_running(waiting.account),
            "the password found on the second read starts the first sync"
        );
        assert!(waiting.blocked(), "blocked until that first sync ends");
    }

    /// With still no password on the second read, the account stays blocked
    /// and the mark is gone, so the `config.set_password` that stores one
    /// later starts the first sync.
    #[tokio::test]
    async fn a_first_sync_with_still_no_password_waits_unmarked() {
        let (waiting, mark) = Waiting::new();
        let still_missing = || async { true };
        wait_for_password(
            &waiting.config,
            &waiting.runtimes,
            &waiting.canonical,
            mark,
            NO_PASSWORD.to_string(),
            still_missing,
        )
        .await;

        assert!(waiting.blocked());
        assert!(!waiting.runtimes.first_sync_running(waiting.account));
        waiting.password_stored();
        assert!(
            waiting.runtimes.first_sync_running(waiting.account),
            "a password stored later starts the first sync"
        );
    }
}
