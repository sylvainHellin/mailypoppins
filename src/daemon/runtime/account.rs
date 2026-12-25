//! One account's runtime: the engine lock it holds, the read pool it serves
//! from, and the tick it runs (#0122, plan unit P3b-U4).
//!
//! A runtime is what makes a daemon *the* engine for an account. It takes the
//! account's `store.lock` for its whole lifetime rather than for the length of
//! one operation, opens the store behind a [`ReadPool`], and runs sync ticks
//! that drain the outbox and the mutation queue at both ends.
//!
//! ## Starting is synchronous, and a contended lock is not a failure
//!
//! [`AccountRuntime::start`] resolves [`Readiness`] before it returns, so a
//! value it handed back is never [`Readiness::Opening`]: `Opening` is what the
//! *daemon* reports for an account whose runtime it has asked for and not got
//! back yet, a fact about its table rather than a state a live runtime is in.
//! Starting takes a lock and opens SQLite, so the daemon starts each runtime on
//! `spawn_blocking`.
//!
//! A lock another process holds gives [`Readiness::Blocked`] and still a
//! successful start: the store is opened anyway and reads are served from it,
//! which is the read-only degrade `src/engine_lock.rs` documents and the reason
//! a second daemon on an account is useful rather than dead. A tick on a
//! blocked runtime enters no phase at all, the same reading `Ok(None)` gets
//! from [`crate::outbox::drain_guarded`] and
//! [`crate::sync::engine::run_sync_guarded`]: the holder does the work, and
//! refusing costs no login.
//!
//! ## The tick is [`run_tick_with_drains`] and nothing else
//!
//! Head drain, body, tail drain, the tail running on the `Err` path too
//! (#0114), and within each drain the outbox first and the mutation queue
//! second. [`TickOutcome::status`] is that function's first return value and
//! [`TickOutcome::error`] its second: a failed sync is a normal tick whose
//! error is carried rather than propagated, because the tail has already run by
//! the time it is known. [`TickOutcome::phases`] is the ordered record of the
//! five slots entered, which is the only way "the outbox goes first" can be
//! checked at all.
//!
//! A second [`AccountRuntime::tick`] issued while one is running does not start
//! a second body: it attaches to the running tick and returns its outcome with
//! `joined: true`, including its `kind` and its bound. The join lasts exactly
//! as long as the run. The one exception is a `Full` call that finds a
//! `Quick` tick running (the watcher's, the scheduler's, a `mp sync -n`): it
//! waits for that tick to end and then runs a full tick of its own, because
//! the quick tick's outcome would report a full sync that never ran, with the
//! older bodies still unfetched. A `Quick` call joins whatever runs, and a
//! `Full` one joins a `Full`.
//!
//! A client's pass (`sync.quick`, `sync.full`: a call with a cancel token,
//! [`AccountRuntime::tick_until`]) never answers with a tick that started
//! before it was asked, since that tick may have read the server before the
//! user's last move or flag landed there (PERSO-258). It waits for the tick in
//! flight to end and then runs one more, or joins the one that started after
//! it; the passes that waited on the same tick share that one follow-up,
//! except a pass bounded above the follow-up's, which waits that one out too
//! rather than take less than it asked for. The scheduler, the watcher and
//! the drainer keep joining whatever runs.
//!
//! ## A drain outside a tick (#0133)
//!
//! [`AccountRuntime::drain`] is the tick's drain without its body: the outbox
//! hook and then the mutation hook, entered as [`Phase::DrainOutbox`] and
//! [`Phase::DrainMutations`]. It is what the debounced drainer
//! ([`super::drainer`]) runs after a `settle: false` mutation, which queued an
//! op and touched no server, and which no tick would otherwise drain until a
//! manual sync or unrelated new mail.
//!
//! A tick's run and a drain take the same **turn**, an async mutex held across
//! the whole of either, so neither ever runs beside the other and the shared
//! [`TickReport`] is never written by two of them at once. A drain that finds a
//! tick running waits for it and then drains, rather than skipping: an op
//! queued after the tick's tail drain read the queue would otherwise wait for
//! the next tick. A drain is not a tick and nothing joins it; a tick that
//! arrives during one waits for its turn and then runs its own body.
//!
//! ## Why the production body calls `run_sync` and not `run_sync_guarded_at`
//!
//! The guard exists to make sure exactly one engine ingests an account, and a
//! ready runtime *is* that engine: it is holding `store.lock` while the body
//! runs. `flock` is per open file description rather than per process
//! (`src/engine_lock.rs`), so a `run_sync_guarded_at` inside the body would
//! open a second description of the same file, contend with the runtime's own
//! lock, and refuse every tick this daemon ever ran. The guarded entry point is
//! the right one for a caller that holds nothing (`mp sync`, the TUI); here the
//! lock is already held for longer than the call, which is strictly stronger.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, Result};
use futures::future::{BoxFuture, FutureExt};
use log::{debug, info, warn};
use mp_protocol::events::SyncCompleted;
use tokio::sync::watch;

use crate::config::AccountConfig;
use crate::daemon::dispatch::CancelToken;
use crate::daemon::sync_outcome::from_sync_result;
use crate::engine_lock::EngineLock;
use crate::sync::tick::run_tick_with_drains;
use crate::sync::{FreshObservation, InboxArrival, ObservationSink, Stop, SyncResult};

use super::pool::{PooledRead, ReadPool};
use super::turn::{stuck_after, Turn, TurnGuard};

/// A post-tick judge new mail waits for before anyone is told of it
/// (PERSO-186): each may move a message the tick brought in to Junk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Judge {
    /// The blocked senders ([`super::sender_runner`]).
    Senders,
    /// The mail hooks ([`super::hook_runner`]).
    Hooks,
}

/// How many of the newest UIDs per mailbox a [`TickKind::Quick`] tick
/// downloads. The TUI's quick sync uses the same number, and so does a
/// `sync.quick` whose caller named no bound (P4-U10).
pub const QUICK_TICK_LIMIT: usize = 100;

/// Whether an account's runtime can serve.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Readiness {
    /// Asked for and not resolved yet. Never observed on a live runtime; it is
    /// what the daemon reports while a `start` is in flight.
    Opening,
    /// Holding the engine lock and serving.
    Ready,
    /// Another engine holds the lock. Reads are still served; nothing writes.
    Blocked { reason: String },
}

/// How much of the account a tick covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TickKind {
    /// The newest [`QUICK_TICK_LIMIT`] UIDs per mailbox.
    Quick,
    /// Everything the mailbox lists.
    Full,
}

/// One of the five slots a tick enters, in order, or one of the two a drain
/// outside a tick enters (#0133).
///
/// A drain is two slots, not one, because "the outbox goes first and the
/// mutation queue second" is the invariant and a single symbol per drain would
/// leave it unpinned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The head drain's outbox half.
    HeadOutbox,
    /// The head drain's mutation-queue half.
    HeadMutations,
    /// The sync itself.
    Body,
    /// The tail drain's outbox half.
    TailOutbox,
    /// The tail drain's mutation-queue half.
    TailMutations,
    /// The outbox half of a drain outside a tick ([`AccountRuntime::drain`]).
    DrainOutbox,
    /// The mutation-queue half of a drain outside a tick.
    DrainMutations,
}

impl Phase {
    /// The name this slot travels under in an `operation.progress` report.
    ///
    /// The five names of a tick's slots are wire surface (P4-U10): `mp sync`
    /// labels a drain report line ` (after sync)` when the phase it came from
    /// is one of the tail's, and derives that from this string and nothing
    /// else. The two drain names never travel: a drain outside a tick is no
    /// operation and reports no progress, so they only name the slot in a log.
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::HeadOutbox => "head_outbox",
            Phase::HeadMutations => "head_mutations",
            Phase::Body => "body",
            Phase::TailOutbox => "tail_outbox",
            Phase::TailMutations => "tail_mutations",
            Phase::DrainOutbox => "drain_outbox",
            Phase::DrainMutations => "drain_mutations",
        }
    }

    /// Whether this slot belongs to the drain that runs after the body.
    pub fn is_tail(self) -> bool {
        matches!(self, Phase::TailOutbox | Phase::TailMutations)
    }
}

/// What one tick did.
#[derive(Clone, Debug)]
pub struct TickOutcome {
    /// The kind that actually ran, which for a joiner is the kind of the tick
    /// it attached to rather than the one it asked for.
    pub kind: TickKind,
    /// The most new messages per mailbox the tick downloads: its kind's own
    /// bound, or the one the call that ran it asked for
    /// ([`AccountRuntime::tick_until`]); for a joiner, that of the tick it
    /// attached to, which a caller compares with the bound it asked for.
    pub limit: usize,
    /// The slots the tick entered, in order. Empty on a blocked tick.
    pub phases: Vec<Phase>,
    /// Whether this call attached to a tick already in flight.
    pub joined: bool,
    /// Whether the runtime refused because another engine holds the lock.
    pub blocked: bool,
    /// The body-fetch budget this tick carried, `None` for unbounded.
    pub body_deadline: Option<Duration>,
    /// [`run_tick_with_drains`]' status text: the head drain's suffix followed
    /// by the tail's, each of them its outbox suffix then its mutation suffix.
    pub status: String,
    /// The body's error, rendered with `{:#}`. A failing body is reported here,
    /// never propagated: the tail has already run by the time it is known.
    pub error: Option<String>,
    /// The tick's typed outcome, ready to be committed as a
    /// [`Change::SyncCompleted`](crate::daemon::state::Change).
    ///
    /// `None` on a blocked tick, which entered no phase and has nothing to
    /// report. A joiner carries the outcome of the tick it attached to, which
    /// its caller reports as its own pass's, and never commits it: that
    /// tick's runner does, once ([`TickOutcome::joined`]).
    pub sync: Option<SyncCompleted>,
    /// How many contacts the account's index holds once the tick folded in
    /// the correspondents its pass inserted (PERSO-234), `None` when it wrote
    /// no index; the committer announces it as `contact.changed`. `None` on a
    /// joiner, since the tick's runner announces it once.
    pub contacts: Option<usize>,
    /// Whether the calendar sync that follows the mail pass moved the
    /// account's calendar cache (PERSO-200); the committer announces it as
    /// `calendar.changed`. `false` on a joiner, for the reason `contacts` is
    /// `None`, and on a runtime built with injected hooks, which syncs no
    /// calendar.
    pub calendar_changed: bool,
    /// What the calendar sync did on an account whose one server is its
    /// calendar's (PERSO-318), whose tick is that sync alone: `None` on every
    /// other account, whose tick reports its mail pass, and on a calendar
    /// sync that failed, whose error is the tick's [`TickOutcome::error`].
    /// A joiner keeps it, since it is a report and commits nothing.
    pub calendar: Option<mp_protocol::calendar::CalendarSynced>,
    /// Whether the tick's body stopped short because a caller asked it to,
    /// its runner's cancel or the cancel of a pass that joined it
    /// (PERSO-321); the same for the runner and every joiner. A stopped tick
    /// is a cancelled sync for everyone who awaited it: its outcome is not
    /// committed, and a pass awaiting it settles `cancelled`.
    pub stopped: bool,
    /// The listed rows the tick's pass changed, failed and stopped passes
    /// included; the committer hands them to the account's `list.patch`
    /// publisher. Empty on a joiner, for the reason `contacts` is `None`.
    pub listed: crate::sync::ListedChanges,
}

/// What one [`AccountRuntime::drain`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrainOutcome {
    /// Whether the drain ran at all: `false` on a blocked or retired runtime,
    /// which entered no slot.
    pub ran: bool,
    /// The two hooks' status suffixes, the outbox's then the mutation queue's.
    pub status: String,
    /// Mutations the drain rolled back. Always zero for a runtime built with
    /// injected hooks, exactly as a tick's count is.
    pub failed_mutations: u64,
    /// Whether the mutation drain found ops owed and was refused the engine
    /// turn, by a guarded pass this runtime's turn does not cover (the
    /// post-send outbox drain, a `mp sync --mailbox`). The ops are still
    /// queued, and the drainer tries again rather than counting the drain as
    /// clean.
    pub busy: bool,
    /// Whether the drain fetched a message back whose delete the server had
    /// refused, in this drain or an earlier one.
    pub restored: bool,
}

/// What a hook is told about the slot it is filling.
#[derive(Clone, Debug)]
pub struct TickContext {
    /// The account this tick belongs to.
    pub account: String,
    /// The kind of tick that is running. A drain outside a tick has no kind
    /// and says [`TickKind::Quick`], which no drain hook reads.
    pub kind: TickKind,
    /// The most new messages per mailbox the body downloads ([`tick_bound`]).
    pub limit: usize,
    /// Which of the five slots this call is.
    pub phase: Phase,
    /// The body-fetch budget the tick carries, `None` for unbounded.
    pub body_deadline: Option<Duration>,
    /// What the body asks at every fetch chunk and mailbox boundary
    /// (PERSO-127): the stop of the call that started this tick, `None` for
    /// a tick nothing can stop (the scheduler's, the watcher's) and for every
    /// drain slot.
    pub stop: Option<Stop>,
}

/// One half of a drain: it does its work and returns the status suffix it wants
/// appended to the tick's message, empty when it did nothing.
pub type DrainHook = Arc<dyn Fn(TickContext) -> BoxFuture<'static, String> + Send + Sync>;

/// The sync body. Its error is carried on the outcome rather than propagated.
pub type BodyHook = Arc<dyn Fn(TickContext) -> BoxFuture<'static, Result<()>> + Send + Sync>;

/// The three things a tick runs, injectable as one.
///
/// [`crate::sync::SyncBackend`] returns `impl Future`, so it is not object safe
/// and `Box<dyn SyncBackend>` is not a type; the seam is therefore a struct of
/// boxed async callbacks rather than a trait object.
pub struct TickHooks {
    /// The outbox drain, run at the head and again at the tail.
    pub outbox: DrainHook,
    /// The mutation-queue drain, run after the outbox at each end.
    pub mutations: DrainHook,
    /// The sync itself.
    pub body: BodyHook,
}

/// Where the production hooks leave what only they can know.
///
/// The tick's seam is [`TickHooks`], whose three callbacks return a status
/// string and a bare `Result<()>`: that is the shape
/// `tests/daemon_account_runtime.rs` pins, and widening it would rewrite a
/// contract this unit does not own. The engine's [`SyncResult`] and the
/// mutation drain's failure count therefore arrive here, in a slot the runtime
/// and its production hooks share, and [`AccountRuntime::run_tick`] empties it
/// once per tick.
#[derive(Clone, Debug, Default)]
pub(super) struct TickReport {
    /// What the body's sync returned, `None` for a tick whose body is injected
    /// or failed before the engine ran.
    sync: Arc<Mutex<Option<SyncResult>>>,
    /// Mutations rolled back across both of the tick's drains.
    failed_mutations: Arc<AtomicU64>,
    /// Set by a mutation drain that was refused the engine turn with ops owed
    /// ([`crate::pending_ops::Resume::Busy`]); read by [`AccountRuntime::drain`].
    busy: Arc<AtomicBool>,
    /// The body's pass records each row it inserts here as it inserts it
    /// (PERSO-234), and [`AccountRuntime::run_tick`] folds them into the
    /// contacts index whatever the body returned: a pass cut off at its
    /// ceiling or failing after an earlier mailbox has committed rows that
    /// the next pass resumes past, and `sync` above is only set on success.
    /// [`TickReport::reset`] leaves it alone, so nothing pushed is dropped.
    observations: ObservationSink,
    /// The mailboxes a mutation drain fetched a refused delete's message back
    /// into. [`TickReport::reset`] leaves them: whoever takes them next, a
    /// tick or a drain between two of its slices, publishes them.
    restored: Arc<Mutex<Vec<String>>>,
}

impl TickReport {
    /// Forget the previous tick's facts, so nothing leaks into this one.
    fn reset(&self) {
        *lock(&self.sync) = None;
        self.failed_mutations.store(0, Ordering::SeqCst);
        self.busy.store(false, Ordering::SeqCst);
    }

    /// Record that a mutation drain was refused its turn with ops owed.
    pub(super) fn mark_busy(&self) {
        self.busy.store(true, Ordering::SeqCst);
    }

    /// Record what a test's body "synced", as the production body hook
    /// records the engine's result.
    #[cfg(test)]
    pub(super) fn record_sync(&self, result: SyncResult) {
        *lock(&self.sync) = Some(result);
    }

    /// Everything this tick recorded, leaving the slot empty.
    fn take(&self) -> (SyncResult, u64) {
        (
            lock(&self.sync).take().unwrap_or_default(),
            self.failed_mutations.swap(0, Ordering::SeqCst),
        )
    }
}

/// One account's engine: the lock, the pool, and the tick.
pub struct AccountRuntime {
    /// The configured account name.
    account: String,
    /// The configuration it started with, which is what its mailbox
    /// catalogue resolves against (#0141): a swap that edits the account
    /// replaces the runtime.
    config: Arc<AccountConfig>,
    /// Resolved by `start` before it returned.
    readiness: Readiness,
    /// Held for the runtime's lifetime, `None` when another engine has it.
    /// Dropping the runtime releases it, and so does [`AccountRuntime::retire`],
    /// which cannot wait for every clone of the runtime to be dropped.
    engine_lock: Mutex<Option<EngineLock>>,
    /// `true` once [`AccountRuntime::retire`] has run: no tick starts after
    /// it, and the account's watcher stops at it. A dropped runtime drops the
    /// sender, which a watcher reads the same way.
    retired: watch::Sender<bool>,
    /// The reads this runtime serves, open whether or not the lock was taken.
    pool: ReadPool,
    /// What the tick runs.
    hooks: TickHooks,
    /// The account's body-fetch budget, `None` when configured as `0`.
    body_deadline: Option<Duration>,
    /// `Some` while a tick is running: its receiver resolves to that tick's
    /// outcome, which is what a joiner returns, and its stop request is what
    /// a joiner's cancel sets.
    running: Mutex<Option<RunningTick>>,
    /// The engine turn a tick's run and a drain both hold for their whole
    /// length, so neither runs beside the other (#0133), watched for a
    /// holder that never lets go (PERSO-394).
    turn: Turn,
    /// When the last tick this runtime ran finished, or when the runtime
    /// started if none has: what the scheduler measures its interval from
    /// (#0134). Set by the runner of every tick that ran a body, whatever
    /// asked for it; a joiner, a refused tick and a drain leave it alone.
    ticked: watch::Sender<tokio::time::Instant>,
    /// When the runtime started: `ticked`'s first value, kept so the
    /// scheduler can tell "no tick has finished yet" from a tick that
    /// finished before it first looked (PERSO-178).
    started: tokio::time::Instant,
    /// Whether the last tick that ran a body left a Graph folder with a
    /// backlog the next quick tick can drain ([`SyncResult::backlogged`]),
    /// which the scheduler reads to run that tick at once (PERSO-172). Set
    /// before `ticked` moves, so the scheduler woken by it reads this tick's
    /// answer.
    backlog: AtomicBool,
    /// Bumped by [`AccountRuntime::request_drain`], read by the drainer. A
    /// counter rather than a unit so a receiver created after the first
    /// request can still tell it was made.
    drain_requests: watch::Sender<u64>,
    /// The new inbox mail each tick or noted pass announced, stamped with
    /// when it was queued, until the arrival runner takes it (PERSO-186).
    /// Queued before `judging` moves, so a stamp is never later than the
    /// `judging` value that announced it.
    arrivals: Mutex<Vec<(tokio::time::Instant, InboxArrival)>>,
    /// When mail last arrived for the judges to look at (PERSO-186): moved
    /// with `ticked`, to the same instant, by every tick that ran a body, and
    /// on its own by a guarded pass that announced new inbox mail
    /// ([`AccountRuntime::note_pass`]), which is no tick and so leaves the
    /// scheduler's `ticked` alone. What the blocked senders, the mail hooks
    /// and the arrival runner wait on.
    judging: watch::Sender<tokio::time::Instant>,
    /// The `judging` value whose arrivals the blocked senders have judged.
    judged_senders: watch::Sender<tokio::time::Instant>,
    /// The `judging` value whose arrivals the mail hooks have run for.
    judged_hooks: watch::Sender<tokio::time::Instant>,
    /// Where the production hooks leave the engine's result. Empty for a
    /// runtime built with injected hooks, which report zeros.
    report: TickReport,
    /// The daemon's draft watcher, once the runtime table has handed it over:
    /// where the production hooks pass on the account's drafts mirror state
    /// after a drain or a tick that may have moved it (#0143).
    draft_watch: DraftWatchCell,
    /// The drafts mirror's reconcile on its own, without a sync (#0143), which
    /// [`AccountRuntime::reconcile_drafts`] runs under the turn. `None` for a
    /// runtime built with injected tick hooks and no drafts hook.
    drafts: Option<DraftsHook>,
    /// Whether a tick syncs the account's calendar after its mail pass
    /// (PERSO-200): set by the production constructors, off for a runtime
    /// built with injected tick hooks, whose test has no calendar to reach.
    calendar: bool,
}

/// The drafts reconcile [`AccountRuntime::reconcile_drafts`] runs: the
/// production one reads the server Drafts folder, a test's counts.
pub type DraftsHook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// The draft watcher a runtime and its production hooks share (#0143), set
/// once by [`AccountRuntime::attach_draft_watch`].
pub(super) type DraftWatchCell = Arc<std::sync::OnceLock<Arc<crate::daemon::watch::DraftWatch>>>;

/// The tick in flight, as a caller that joins it sees it.
#[derive(Clone)]
struct RunningTick {
    /// The kind that runs, which decides whether a full request joins it or
    /// waits for it to end.
    kind: TickKind,
    /// The tick's bound ([`tick_bound`]), which decides whether a client's
    /// pass that asked for more may join it.
    limit: usize,
    /// Resolves to the tick's outcome once it is over.
    outcome: watch::Receiver<Option<TickOutcome>>,
    /// Set by a joiner whose pass was cancelled while it waited (PERSO-321):
    /// the runner's body asks it at every stop point, as it asks its own
    /// stop.
    stop_asked: Arc<AtomicBool>,
}

/// Which side of the join a [`AccountRuntime::tick`] call is on, decided under
/// the lock and acted on outside it.
enum Slot {
    /// This call starts the run and publishes its outcome.
    Run(watch::Sender<Option<TickOutcome>>, Arc<AtomicBool>),
    /// This call attaches to a run already in flight.
    Join(RunningTick),
}

/// The engine turn a tick's run holds, in a slot a body in slices empties
/// and fills again between two slices ([`AccountRuntime::body_in_slices`]).
type TurnSlot<'a> = Mutex<Option<TurnGuard<'a>>>;

impl Phase {
    /// The phase in words, as the turn's watchdog names its holder.
    fn step(self) -> &'static str {
        match self {
            Phase::HeadOutbox => "the head outbox drain",
            Phase::HeadMutations => "the head mutation-queue drain",
            Phase::Body => "the sync body",
            Phase::TailOutbox => "the tail outbox drain",
            Phase::TailMutations => "the tail mutation-queue drain",
            Phase::DrainOutbox => "the outbox drain",
            Phase::DrainMutations => "the mutation-queue drain",
        }
    }
}

/// One outcome for every slice of a body in slices: what the slices did added
/// up (saved, flags, prunes, rebinds, resets, arrivals), what the store held
/// before them as the first one found it (`skipped`), and the state the last
/// one left (what it cut short, deferred, gave up on or left backlogged).
fn absorb(total: Option<SyncResult>, slice: SyncResult) -> SyncResult {
    let Some(mut total) = total else {
        return slice;
    };
    total.saved += slice.saved;
    total.flags_updated += slice.flags_updated;
    total.pruned += slice.pruned;
    total.uid_rebound += slice.uid_rebound;
    total.uidvalidity_resets += slice.uidvalidity_resets;
    total.new_inbox_mail.extend(slice.new_inbox_mail);
    total.prunes_deferred = slice.prunes_deferred;
    total.bodies_truncated = slice.bodies_truncated;
    total.non_converging = slice.non_converging;
    total.given_up = slice.given_up;
    total.backlogged = slice.backlogged;
    total
}

/// What a [`AccountRuntime::tick`] call decided under the lock: its slot, or
/// to wait for the run in flight to end before it decides again.
enum Decision {
    Take(Slot),
    /// A full request behind a quick tick, or a client's pass behind a tick
    /// bounded below its own: wait for its end, cancellable without touching
    /// it, and decide again.
    Wait(watch::Receiver<Option<TickOutcome>>),
    /// A client's pass behind a tick that started before it was asked
    /// (PERSO-258): wait for its end as a joiner would, cancel included, and
    /// decide again.
    Outlast(RunningTick),
}

/// Resolve once `cancel` is shut; never without one.
async fn cancelled(cancel: Option<&CancelToken>) {
    match cancel {
        Some(token) => token.cancelled().await,
        None => std::future::pending().await,
    }
}

/// Take a lock whose holder may have panicked. What is behind it is one
/// `Option`, which no panic can leave half-written.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl AccountRuntime {
    /// Start the runtime for `cfg`, against the account directory the
    /// environment resolves.
    pub fn start(cfg: AccountConfig, pool_size: usize) -> Result<Self> {
        let dir = crate::config::account_dir(&cfg.name);
        crate::config::create_private_dir_all(&dir)
            .with_context(|| format!("creating the account directory {}", dir.display()))?;
        Self::start_at(&dir, cfg, pool_size)
    }

    /// The mechanism, split out so a test can point it at a tempdir, exactly as
    /// [`EngineLock::try_acquire_at`] is.
    pub fn start_at(dir: &Path, cfg: AccountConfig, pool_size: usize) -> Result<Self> {
        let report = TickReport::default();
        let draft_watch = DraftWatchCell::default();
        let hooks = production_hooks(
            Arc::new(cfg.clone()),
            report.clone(),
            Arc::clone(&draft_watch),
        );
        let drafts = drafts_hook(Arc::new(cfg.clone()), Arc::clone(&draft_watch));
        let mut runtime = Self::start_at_with_hooks(dir, cfg, pool_size, hooks)?;
        runtime.report = report;
        runtime.draft_watch = draft_watch;
        runtime.drafts = Some(drafts);
        runtime.calendar = true;
        Ok(runtime)
    }

    /// The same, with the tick's three halves replaced.
    ///
    /// The only entry point a contract test uses: a body that hangs, fails or
    /// panics if it is entered is how the phase order, the join and the blocked
    /// degrade are observable without a server.
    pub fn start_at_with_hooks(
        dir: &Path,
        cfg: AccountConfig,
        pool_size: usize,
        hooks: TickHooks,
    ) -> Result<Self> {
        let account = cfg.name.clone();
        // The lock first, so a runtime that will report `Blocked` has already
        // learned it by the time the pool is open and it can say so.
        //
        // `hold_for_runtime` rather than `try_acquire_at` because this lock is
        // held for the runtime's whole lifetime (P5-U8): every guarded call
        // inside this process - the send path's outbox drain, a `mp sync`
        // routed here with a mailbox subset - then takes a turn at the
        // process's own gate instead of opening a second description that
        // contends with this one and refuses itself.
        let held = EngineLock::hold_for_runtime(&dir.join("store.lock"), &account)?;
        let readiness = match &held {
            Some(_) => {
                debug!("[daemon] {account} took the engine lock");
                Readiness::Ready
            }
            None => {
                let reason =
                    format!("another engine holds the lock for '{account}'; serving reads only");
                info!("[daemon] {reason}");
                Readiness::Blocked { reason }
            }
        };

        // Opened on both paths: a blocked runtime still serves reads, which is
        // the whole reason it is worth having.
        let pool = ReadPool::open(&dir.join("store.sqlite3"), pool_size)?;

        let body_deadline = (cfg.imap.body_fetch_deadline_secs > 0)
            .then(|| Duration::from_secs(cfg.imap.body_fetch_deadline_secs));
        let turn = Turn::new(
            account.clone(),
            stuck_after(tick_time(TickKind::Quick, QUICK_TICK_LIMIT, body_deadline).ceiling),
        );
        let started = tokio::time::Instant::now();
        Ok(AccountRuntime {
            account,
            config: Arc::new(cfg.clone()),
            readiness,
            engine_lock: Mutex::new(held),
            retired: watch::channel(false).0,
            pool,
            hooks,
            body_deadline,
            running: Mutex::new(None),
            turn,
            ticked: watch::channel(started).0,
            started,
            backlog: AtomicBool::new(false),
            drain_requests: watch::channel(0).0,
            arrivals: Mutex::new(Vec::new()),
            judging: watch::channel(started).0,
            judged_senders: watch::channel(started).0,
            judged_hooks: watch::channel(started).0,
            report: TickReport::default(),
            draft_watch: DraftWatchCell::default(),
            drafts: None,
            calendar: false,
        })
    }

    /// Install the drafts reconcile [`AccountRuntime::reconcile_drafts`]
    /// runs, as [`AccountRuntime::start_at`] installs the production one.
    pub fn with_drafts_hook(mut self, hook: DraftsHook) -> Self {
        self.drafts = Some(hook);
        self
    }

    /// Reconcile the account's drafts with its server Drafts folder now,
    /// without a sync (#0143): what the drafts poll runs between ticks, so a
    /// draft saved in Outlook or pushed by the other machine arrives within
    /// a minute rather than at the next sync tick.
    ///
    /// Under the turn, as a drain is: it waits for a tick or a drain in
    /// flight and never runs beside one. A blocked or retired runtime, or one
    /// with no drafts hook, refuses; the answer is whether it ran.
    pub async fn reconcile_drafts(&self) -> bool {
        if self.readiness != Readiness::Ready {
            return false;
        }
        let Some(hook) = self.drafts.clone() else {
            return false;
        };
        let _turn = self.turn.take("the drafts reconcile").await;
        if *self.retired.borrow() {
            return false;
        }
        hook().await;
        true
    }

    /// The turn, for a send of a mirrored draft (#0143): held from the claim
    /// of the draft's server copy to the end of its submission, so no drain
    /// pushes the draft back and no reconcile reads its missing copy in
    /// between. It waits for a tick or a drain in flight, as a drain does.
    /// `None` on a blocked or retired runtime, which runs neither.
    pub async fn send_turn(&self) -> Option<TurnGuard<'_>> {
        if self.readiness != Readiness::Ready {
            return None;
        }
        let turn = self.turn.take("a send").await;
        if *self.retired.borrow() {
            return None;
        }
        Some(turn)
    }

    /// The account this runtime serves.
    pub fn account(&self) -> &str {
        &self.account
    }

    /// The configuration this runtime started with.
    pub fn config(&self) -> &AccountConfig {
        &self.config
    }

    /// Whether this runtime can serve, resolved at start and fixed afterwards.
    pub fn readiness(&self) -> Readiness {
        self.readiness.clone()
    }

    /// A receiver that goes `true`, or closes, once this runtime has left the
    /// table: what ends the account's watcher.
    pub fn retired(&self) -> watch::Receiver<bool> {
        self.retired.subscribe()
    }

    /// A receiver holding when the last tick finished (the runtime's start
    /// until one has), which changes as each tick that ran a body finishes and
    /// closes when the runtime is dropped: what the scheduler waits on (#0134).
    pub fn completed_ticks(&self) -> watch::Receiver<tokio::time::Instant> {
        self.ticked.subscribe()
    }

    /// A receiver holding when mail last arrived for the judges (the runtime's
    /// start until some has): moved by every tick that ran a body and by a
    /// guarded pass that announced new inbox mail, and closing when the
    /// runtime is dropped. What the blocked senders, the mail hooks and the
    /// arrival runner wait on (PERSO-186).
    pub fn judging(&self) -> watch::Receiver<tokio::time::Instant> {
        self.judging.subscribe()
    }

    /// Move `ticked` and `judging` to one instant: a body ran.
    fn ran_a_body(&self) {
        let now = tokio::time::Instant::now();
        self.ticked.send_replace(now);
        self.judging.send_replace(now);
    }

    /// When this runtime started, which [`AccountRuntime::completed_ticks`]
    /// holds until a tick finishes: what the scheduler's startup tick is
    /// measured from (PERSO-178).
    pub fn started(&self) -> tokio::time::Instant {
        self.started
    }

    /// Record that `judge` is done with the arrivals of every tick up to
    /// `through`, a value [`AccountRuntime::judging`] held. Never moves
    /// backwards.
    pub fn judged(&self, judge: Judge, through: tokio::time::Instant) {
        self.judge(judge).send_if_modified(|done| {
            let later = through > *done;
            if later {
                *done = through;
            }
            later
        });
    }

    /// A receiver holding the `judging` value whose arrivals `judge` is done
    /// with, closing when the runtime is dropped.
    pub fn judged_through(&self, judge: Judge) -> watch::Receiver<tokio::time::Instant> {
        self.judge(judge).subscribe()
    }

    fn judge(&self, judge: Judge) -> &watch::Sender<tokio::time::Instant> {
        match judge {
            Judge::Senders => &self.judged_senders,
            Judge::Hooks => &self.judged_hooks,
        }
    }

    /// Take the new mail announced up to `through`, a value
    /// [`AccountRuntime::judging`] held, oldest first; what came later stays
    /// queued.
    pub fn take_arrivals(&self, through: tokio::time::Instant) -> Vec<InboxArrival> {
        let mut queued = lock(&self.arrivals);
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut *queued)
            .into_iter()
            .partition(|(stamp, _)| *stamp <= through);
        *queued = later;
        due.into_iter().map(|(_, arrival)| arrival).collect()
    }

    /// Whether the last tick left a backlog the next quick tick drains, so
    /// the scheduler runs that tick at once instead of an interval later
    /// (PERSO-172).
    pub fn backlog_owed(&self) -> bool {
        self.backlog.load(Ordering::SeqCst)
    }

    /// Record that a pass this runtime did not run, the daemon's first sync of
    /// a new account, finished with a backlog, and wake the scheduler so it
    /// starts draining it now rather than an interval after the runtime
    /// started.
    ///
    /// That pass ran a body for this account, so it moves
    /// [`AccountRuntime::completed_ticks`] and [`AccountRuntime::judging`]
    /// exactly as a tick of the runtime's own would.
    pub fn note_backlog(&self) {
        self.backlog.store(true, Ordering::SeqCst);
        self.ran_a_body();
    }

    /// Hand the judges the new inbox mail a pass this runtime did not run
    /// announced, a guarded `mp sync --mailbox` of this account (PERSO-186):
    /// queued under a stamp, then [`AccountRuntime::judging`] moves, so the
    /// blocked senders and the hooks judge what it brought in and the arrival
    /// runner announces what survives.
    ///
    /// [`AccountRuntime::completed_ticks`] stays where it is: the pass is no
    /// tick, synced no other mailbox and drained no queue, so the scheduler
    /// may not count it as one. A pass that announced nothing wakes nobody.
    pub fn note_pass(&self, arrivals: Vec<InboxArrival>) {
        if arrivals.is_empty() {
            return;
        }
        let stamp = tokio::time::Instant::now();
        lock(&self.arrivals).extend(arrivals.into_iter().map(|arrival| (stamp, arrival)));
        self.judging.send_replace(tokio::time::Instant::now());
    }

    /// Hand the runtime the daemon's draft watcher (#0143) and pass it the
    /// account's drafts mirror state as the store holds it now, which is what
    /// gives the account's drafts their `server` member. Off the reactor,
    /// since it opens the store; a second call keeps the first watcher.
    pub fn attach_draft_watch(&self, watch: Arc<crate::daemon::watch::DraftWatch>) {
        if self.draft_watch.set(watch).is_err() {
            return;
        }
        let cfg = Arc::clone(&self.config);
        let cell = Arc::clone(&self.draft_watch);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || publish_mirror_state(&cfg, &cell));
        } else {
            publish_mirror_state(&cfg, &cell);
        }
    }

    /// Ask for a drain of the outbox and the mutation queue soon (#0133).
    ///
    /// What a `settle: false` mutation calls once its row change and owed op
    /// are committed. It only records the request and returns, so the
    /// keystroke that caused it stays network-free; the drainer spawned for
    /// this runtime runs the drain once the requests stop for
    /// [`super::drainer::DRAIN_DEBOUNCE`]. A no-op on a blocked or retired
    /// runtime, which has no engine lock to drain under.
    pub fn request_drain(&self) {
        if self.readiness != Readiness::Ready || *self.retired.borrow() {
            return;
        }
        self.drain_requests
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Whether a tick, a drain, a drafts reconcile or a send holds the
    /// account's engine turn right now, so no drain can start until it ends.
    ///
    /// What a caller settling an op asks while it waits for the older ops on
    /// its message (PERSO-241): a tick holds the turn for its whole body, and
    /// that wait spends none of its patience
    /// ([`crate::pending_ops::OlderOps::paused_while`]). A probe only: the
    /// turn is released at once when it was free.
    pub fn turn_held(&self) -> bool {
        self.turn.held()
    }

    /// What holds the account's turn, since when and for how long, once it
    /// has held it past the watchdog's threshold (PERSO-394); `None` while
    /// the turn is free or held for less. What `daemon.status` and
    /// `diagnostic.health` report as the account's `stuck_turn`.
    pub fn stuck_turn(&self) -> Option<mp_protocol::daemon::StuckTurn> {
        self.turn.stuck()
    }

    /// A receiver that changes on every [`AccountRuntime::request_drain`], and
    /// closes when the runtime is dropped: what the drainer waits on.
    ///
    /// A request made before this was called is not lost: the receiver is
    /// marked changed when any request has ever been made.
    pub fn drain_requests(&self) -> watch::Receiver<u64> {
        let mut receiver = self.drain_requests.subscribe();
        if *receiver.borrow() != 0 {
            receiver.mark_changed();
        }
        receiver
    }

    /// Take this runtime out of service ahead of its drop: refuse every tick
    /// from here on, wait up to `bound` for the one running to finish, then
    /// release the engine lock.
    ///
    /// A configuration swap that changes an account starts the replacement
    /// the moment this returns, and the replacement takes the same
    /// `store.lock`. Dropping the table's clone is not enough for that: a tick
    /// in flight holds a clone of its own across its whole run, and the lock
    /// would still be held when the replacement asks, leaving it blocked for
    /// good (readiness is fixed at start).
    ///
    /// `false` when the running tick, or a drain in flight, outlived `bound`;
    /// the lock then stays with it and comes free when its last clone drops.
    pub async fn retire(&self, bound: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + bound;
        // Under the tick's own lock, so no `tick()` can take the run slot
        // between the flag and the capture of the run in flight.
        let running = {
            let running = lock(&self.running);
            self.retired.send_replace(true);
            running.as_ref().map(|tick| tick.outcome.clone())
        };
        let overran = || {
            warn!(
                "[daemon] {}'s tick or drain was still running after {}s; its engine lock \
                 is released when it ends",
                self.account,
                bound.as_secs()
            );
            false
        };
        if let Some(mut receiver) = running {
            // A closed channel is a runner that ended without reporting, which
            // is over just the same.
            let finished =
                tokio::time::timeout_at(deadline, receiver.wait_for(Option::is_some)).await;
            if finished.is_err() {
                return overran();
            }
        }
        // A drain holds the turn without the run slot (#0133), so it is waited
        // out here. Anything that takes the turn after this sees the flag and
        // refuses, so the turn is released as soon as it is had.
        if tokio::time::timeout_at(deadline, self.turn.take("the retirement"))
            .await
            .is_err()
        {
            return overran();
        }
        drop(lock(&self.engine_lock).take());
        true
    }

    /// Check a read connection out of the pool, waiting
    /// [`READ_WAIT`](super::pool::READ_WAIT) at most for one to be free.
    pub fn read_conn(&self) -> anyhow::Result<PooledRead> {
        self.pool.get()
    }

    /// The outcome of a `kind` call bounded at `limit` that ran no body, which
    /// every refusal, failed join and cancelled wait starts from.
    fn ran_nothing(&self, kind: TickKind, limit: usize) -> TickOutcome {
        TickOutcome {
            kind,
            limit,
            phases: Vec::new(),
            joined: false,
            blocked: false,
            body_deadline: self.body_deadline,
            status: String::new(),
            error: None,
            sync: None,
            contacts: None,
            calendar_changed: false,
            calendar: None,
            stopped: false,
            listed: crate::sync::ListedChanges::default(),
        }
    }

    /// Run one tick, or attach to the one already running.
    pub async fn tick(&self, kind: TickKind) -> TickOutcome {
        self.tick_until(kind, None, None, None).await
    }

    /// [`AccountRuntime::tick`], whose body asks `stop` at every fetch chunk
    /// and mailbox boundary when this call is the one that runs it
    /// (PERSO-127).
    ///
    /// A call with a `cancel` is a client's pass, and one that finds a tick
    /// in flight does not answer with it (PERSO-258): that tick started
    /// before the pass was asked and may miss what the user just did. It
    /// waits for that tick to end, then runs a tick of its own or joins the
    /// one another call started since, which is how the passes that waited
    /// on one tick share a single follow-up. A tick that ended stopped ends
    /// the wait with its stopped outcome and no follow-up.
    ///
    /// A call that joins or waits out a tick in flight and whose `cancel`
    /// shuts while it waits stops that tick too (PERSO-321): the user asked
    /// for the sync of the account to stop, whoever started the tick, and
    /// the scheduler and the watcher tick again later anyway. The body then
    /// stops at its next stop point, as for its runner's own stop, and the
    /// outcome every caller of the tick is handed says so
    /// ([`TickOutcome::stopped`]).
    /// A tick that is stopped ends with what it ingested before the stop.
    ///
    /// `limit` bounds a quick tick this call runs at that many new messages
    /// per mailbox instead of [`QUICK_TICK_LIMIT`] (`mp sync -n`), and a full
    /// one ignores it ([`tick_bound`]). A call that joins a tick already in
    /// flight gets that tick's bound, which its outcome's `limit` reports:
    /// one tick at a time is the rule, whatever bound each caller asked for.
    /// A client's pass never takes less than it asked for that way: once it
    /// has waited out the tick that was in flight when it was asked, it
    /// joins the follow-up only when that one's bound is at least its own,
    /// and otherwise waits that one out too and decides again.
    ///
    /// A full call that finds a quick tick in flight does not join it: it
    /// waits for it to end and then runs a full tick of its own, or joins
    /// the full one another call started meanwhile. Its `cancel` while it
    /// waits ends the wait with a stopped outcome that ran nothing, and
    /// leaves the quick tick alone, since that tick is not the sync the
    /// cancel was about. The same holds for a client's pass waiting out a
    /// follow-up bounded below its own.
    pub async fn tick_until(
        &self,
        kind: TickKind,
        limit: Option<usize>,
        stop: Option<Stop>,
        cancel: Option<&CancelToken>,
    ) -> TickOutcome {
        let limit = tick_bound(kind, limit);
        if self.readiness != Readiness::Ready {
            // No phase, no hook, no login: the holder is doing the work.
            debug!("[daemon] {} refused a {kind:?} tick: blocked", self.account);
            return TickOutcome {
                blocked: true,
                ..self.ran_nothing(kind, limit)
            };
        }

        // Decided under the lock and acted on after it, so no guard is alive
        // across the join's await. A full request behind a quick tick, and a
        // client's pass behind any tick, wait for it outside the lock and
        // then decide again.
        let client = cancel.is_some();
        // Set once this call has waited out a tick: whatever runs when it
        // decides again started after it was asked, so it may join that.
        let mut waited = false;
        let slot = loop {
            let decision = {
                let mut running = lock(&self.running);
                if *self.retired.borrow() && running.is_none() {
                    // Retired: the lock is gone or about to go, and the
                    // runtime replacing this one is the engine now.
                    debug!("[daemon] {} refused a {kind:?} tick: retired", self.account);
                    return TickOutcome {
                        blocked: true,
                        ..self.ran_nothing(kind, limit)
                    };
                }
                match running.as_ref() {
                    Some(tick) if kind == TickKind::Full && tick.kind == TickKind::Quick => {
                        Decision::Wait(tick.outcome.clone())
                    }
                    Some(tick) if client && !waited => Decision::Outlast(tick.clone()),
                    Some(tick) if client && tick.limit < limit => {
                        Decision::Wait(tick.outcome.clone())
                    }
                    Some(tick) => Decision::Take(Slot::Join(tick.clone())),
                    None => {
                        let (sender, receiver) = watch::channel(None);
                        let stop_asked = Arc::new(AtomicBool::new(false));
                        *running = Some(RunningTick {
                            kind,
                            limit,
                            outcome: receiver,
                            stop_asked: Arc::clone(&stop_asked),
                        });
                        Decision::Take(Slot::Run(sender, stop_asked))
                    }
                }
            };
            let mut receiver = match decision {
                Decision::Take(slot) => break slot,
                Decision::Wait(receiver) => receiver,
                Decision::Outlast(tick) => {
                    // PERSO-258: that tick read the server before this pass
                    // was asked, so its outcome may miss what the user just
                    // did. The pass waits for it, as a joiner would, and
                    // then rides one more: the first such pass to decide
                    // again runs it, and the others join it.
                    debug!(
                        "[daemon] {}: a {kind:?} pass waits for the tick in flight, \
                         then for one that starts after it",
                        self.account
                    );
                    let Some(outcome) = self.await_tick(tick, kind, cancel).await else {
                        return self.lost_tick(kind, limit);
                    };
                    // A cancel, this pass's or another's, stopped the sync of
                    // the account (PERSO-321): no pass follows it.
                    if outcome.stopped || cancel.is_some_and(CancelToken::is_cancelled) {
                        return outcome;
                    }
                    waited = true;
                    continue;
                }
            };
            debug!(
                "[daemon] {}: a {kind:?} call waits for the tick in flight, which takes less",
                self.account
            );
            // Its own cancel ends the wait and nothing else: the tick it
            // waits out is not the sync the cancel was about.
            let ended = async {
                loop {
                    if receiver.borrow_and_update().is_some() {
                        return true;
                    }
                    if receiver.changed().await.is_err() {
                        return false;
                    }
                }
            };
            tokio::select! {
                reported = ended => {
                    if !reported {
                        warn!("[daemon] {} waited for a tick that never reported", self.account);
                        return TickOutcome {
                            error: Some(
                                "the tick this call waited for ended without an outcome"
                                    .to_string(),
                            ),
                            ..self.ran_nothing(kind, limit)
                        };
                    }
                    waited = true;
                }
                () = cancelled(cancel) => {
                    info!(
                        "[daemon] {}: a {kind:?} call waiting for the tick in flight was \
                         cancelled before it started",
                        self.account
                    );
                    return TickOutcome {
                        stopped: true,
                        ..self.ran_nothing(kind, limit)
                    };
                }
            }
        };

        let (sender, stop_asked) = match slot {
            Slot::Join(tick) => {
                return match self.await_tick(tick, kind, cancel).await {
                    Some(outcome) => outcome,
                    None => self.lost_tick(kind, limit),
                };
            }
            Slot::Run(sender, stop_asked) => (sender, stop_asked),
        };
        // The body's stop: the runner's own, and then what a joiner asked,
        // asked after the runner's because that one may wait (the commit-hold
        // hook of a test). Whether it ever said stop is what the outcome
        // reports.
        let stopped = Arc::new(AtomicBool::new(false));
        let own_stop = stop;
        let stop = {
            let stopped = Arc::clone(&stopped);
            Some(Stop::new(move |point| {
                let own = crate::sync::stops_at(own_stop.as_ref(), point);
                let halt = own || stop_asked.load(Ordering::SeqCst);
                if halt {
                    stopped.store(true, Ordering::SeqCst);
                }
                halt
            }))
        };

        let outcome = {
            // A drain in flight holds the turn; this run waits for it (#0133).
            // A body that runs in slices lets go of it between two of them.
            let turn: TurnSlot<'_> =
                Mutex::new(Some(self.turn.take(format!("a {kind:?} tick")).await));
            if *self.retired.borrow() {
                // Retired while it waited: the engine lock is about to go.
                debug!("[daemon] {} dropped a {kind:?} tick: retired", self.account);
                TickOutcome {
                    blocked: true,
                    ..self.ran_nothing(kind, limit)
                }
            } else {
                let outcome = if self.config.syncs_only_a_calendar() {
                    // No mail server to drain into or sync from (PERSO-318):
                    // the calendar half below is the whole tick.
                    self.ran_nothing(kind, limit)
                } else {
                    self.run_tick(kind, limit, stop, &turn).await
                };
                // A stopped tick owes no backlog: the user asked the syncing
                // to stop, and the scheduler's next tick comes at its
                // interval (PERSO-321). The body is over, so the stop can no
                // longer change.
                if stopped.load(Ordering::SeqCst) {
                    self.backlog.store(false, Ordering::SeqCst);
                }
                // Whatever asked for it: a manual sync, the watcher, a
                // client's startup fetch or the scheduler all push the next
                // scheduled tick back (#0134), and wake the judges (PERSO-186).
                //
                // The rule: whatever the scheduler reads once woken
                // (`backlog_owed`, `completed_ticks`) is final before this
                // call, since a scheduler on another thread may read it the
                // instant `ticked` moves.
                self.ran_a_body();
                outcome
            }
        };
        // The calendar after the turn is released: its sync reaches its own
        // server API and touches no mail queue, so a drain an interactive
        // mutation asked for does not wait behind it.
        let mut outcome = outcome;
        outcome.stopped = stopped.load(Ordering::SeqCst);
        if !outcome.blocked {
            let polled = self.sync_calendar().await;
            outcome.calendar_changed = polled.changed();
            self.report_calendar(polled, &mut outcome);
        }
        // Cleared first: the next `tick()` after this one returns must start a
        // fresh body rather than join a run that is over.
        *lock(&self.running) = None;
        let _ = sender.send(Some(outcome.clone()));
        outcome
    }

    /// Wait for the end of `tick`, which another call runs, and hand back its
    /// outcome as a joiner's; `None` when it ended without one.
    ///
    /// A `cancel` that shuts meanwhile stops that tick too (PERSO-321), at
    /// its next stop point, and the wait goes on until it has ended.
    async fn await_tick(
        &self,
        tick: RunningTick,
        kind: TickKind,
        cancel: Option<&CancelToken>,
    ) -> Option<TickOutcome> {
        let RunningTick {
            outcome: mut receiver,
            stop_asked,
            ..
        } = tick;
        debug!(
            "[daemon] {}: a {kind:?} tick joined the one in flight",
            self.account
        );
        let mut asked = false;
        // The slot is cleared before the outcome is published, so a closed
        // channel here can only mean the runner panicked.
        loop {
            let published = receiver.borrow_and_update().clone();
            if let Some(mut outcome) = published {
                outcome.joined = true;
                // The runner commits the tick's outcome and announces what it
                // wrote; a joiner reports the same tick to its caller and must
                // not announce it twice.
                outcome.contacts = None;
                outcome.calendar_changed = false;
                outcome.listed = crate::sync::ListedChanges::default();
                return Some(outcome);
            }
            let changed = tokio::select! {
                changed = receiver.changed() => changed,
                () = cancelled(cancel), if !asked => {
                    // Asked before it is logged, so the line is never read
                    // ahead of the stop it reports.
                    stop_asked.store(true, Ordering::SeqCst);
                    info!(
                        "[daemon] {}: a pass that joined the tick in flight was \
                         cancelled; stopping that tick",
                        self.account
                    );
                    asked = true;
                    continue;
                }
            };
            if changed.is_err() {
                warn!(
                    "[daemon] {} joined a tick that never reported",
                    self.account
                );
                return None;
            }
        }
    }

    /// The outcome of a call whose tick ended without one.
    fn lost_tick(&self, kind: TickKind, limit: usize) -> TickOutcome {
        TickOutcome {
            joined: true,
            error: Some("the tick this call joined ended without an outcome".to_string()),
            ..self.ran_nothing(kind, limit)
        }
    }

    /// Drain the outbox and then the mutation queue, outside any tick (#0133).
    ///
    /// The tick's drain without its body, through the same two hooks and under
    /// the same turn, so it waits for a tick in flight rather than running
    /// beside it. It runs no sync. A blocked runtime refuses at once, and a
    /// retired one refuses once it has the turn; neither enters a slot, and a
    /// queued op they leave stays queued for the next tick.
    pub async fn drain(&self) -> DrainOutcome {
        if self.readiness != Readiness::Ready {
            debug!("[daemon] {} refused a drain: blocked", self.account);
            return DrainOutcome::default();
        }
        let turn = self.turn.take("the outbox drain").await;
        if *self.retired.borrow() {
            debug!("[daemon] {} refused a drain: retired", self.account);
            return DrainOutcome::default();
        }
        self.report.reset();
        let context = |phase: Phase| TickContext {
            account: self.account.clone(),
            kind: TickKind::Quick,
            limit: QUICK_TICK_LIMIT,
            phase,
            body_deadline: self.body_deadline,
            stop: None,
        };
        // The tick's order, for the tick's reason: the outbox first.
        let outbox = (self.hooks.outbox)(context(Phase::DrainOutbox)).await;
        turn.relabel("the mutation-queue drain");
        let mutations = (self.hooks.mutations)(context(Phase::DrainMutations)).await;
        let busy = self.report.busy.swap(false, Ordering::SeqCst);
        let (_, failed_mutations) = self.report.take();
        let restored = !std::mem::take(&mut *lock(&self.report.restored)).is_empty();
        DrainOutcome {
            ran: true,
            status: format!("{outbox}{mutations}"),
            failed_mutations,
            busy,
            restored,
        }
    }

    /// Install the report the test's hooks write into, as the production
    /// constructor installs the one its hooks share.
    #[cfg(test)]
    pub(super) fn with_report(mut self, report: TickReport) -> Self {
        self.report = report;
        self
    }

    /// The tick itself: [`run_tick_with_drains`] over the installed hooks,
    /// with the body in slices when the tick's time says so
    /// ([`AccountRuntime::body_in_slices`]).
    async fn run_tick<'a>(
        &'a self,
        kind: TickKind,
        limit: usize,
        stop: Option<Stop>,
        turn: &TurnSlot<'a>,
    ) -> TickOutcome {
        self.report.reset();
        // Graph spends no body budget, so it has no slice to cut.
        let sliced = tick_time(kind, limit, self.body_deadline).until_complete
            && self.config.auth_method != crate::config::AuthMethod::Graph;
        let phases = Mutex::new(Vec::with_capacity(5));
        let context = |phase: Phase| {
            lock(&phases).push(phase);
            if let Some(turn) = lock(turn).as_ref() {
                turn.relabel(format!("{} of a {kind:?} tick", phase.step()));
            }
            TickContext {
                account: self.account.clone(),
                kind,
                limit,
                phase,
                body_deadline: self.body_deadline,
                // The body's alone: the drains finish work the user already
                // committed to (a send, a queued mutation), which a cancelled
                // sync has no business leaving half done.
                stop: (phase == Phase::Body).then(|| stop.clone()).flatten(),
            }
        };
        // The order inside a drain is the invariant: the outbox first, so a
        // Sent copy that failed to APPEND is retried before the mutation queue
        // touches the same message.
        let head = || async {
            let outbox = (self.hooks.outbox)(context(Phase::HeadOutbox)).await;
            let mutations = (self.hooks.mutations)(context(Phase::HeadMutations)).await;
            format!("{outbox}{mutations}")
        };
        let tail = || async {
            let outbox = (self.hooks.outbox)(context(Phase::TailOutbox)).await;
            let mutations = (self.hooks.mutations)(context(Phase::TailMutations)).await;
            format!("{outbox}{mutations}")
        };

        let body = || async {
            let ctx = context(Phase::Body);
            if sliced {
                self.body_in_slices(ctx, turn).await
            } else {
                (self.hooks.body)(ctx).await
            }
        };
        let (status, result) = run_tick_with_drains(head, body, tail).await;

        let entered = lock(&phases).clone();
        let error = result.err().map(|e| format!("{e:#}"));
        let (mut sync_result, failed_mutations) = self.report.take();
        // From the report's sink, not the result's: a failed body hands no
        // result over, and the rows it committed are in the sink all the same.
        let contacts = self.index_contacts(self.report.observations.take()).await;
        for mailbox in std::mem::take(&mut *lock(&self.report.restored)) {
            self.report.observations.push_reset(&mailbox);
        }
        let listed = self.report.observations.take_listed();
        // A failed body owes nothing: whatever failed (the network, the
        // ceiling, a refused token) is what an immediate retry would hit again,
        // so the regular interval paces it.
        self.backlog.store(
            error.is_none() && !sync_result.backlogged.is_empty(),
            Ordering::SeqCst,
        );
        let sync = from_sync_result(&self.account, &sync_result, failed_mutations, error.clone());
        // Before `judging` moves, so the arrival runner woken by it finds them
        // (PERSO-186).
        let stamp = tokio::time::Instant::now();
        lock(&self.arrivals).extend(
            std::mem::take(&mut sync_result.new_inbox_mail)
                .into_iter()
                .map(|arrival| (stamp, arrival)),
        );
        TickOutcome {
            kind,
            limit,
            phases: entered,
            joined: false,
            blocked: false,
            body_deadline: self.body_deadline,
            status,
            sync: Some(sync),
            error,
            contacts,
            calendar_changed: false,
            calendar: None,
            stopped: false,
            listed,
        }
    }

    /// The body of a full tick or of a quick one above the usual bound, in
    /// slices of the account's body budget: each slice is one pass of the
    /// body hook under the budget, and the turn is let go between two of
    /// them, so a send of a draft with a server copy, a drain or a drafts
    /// reconcile waiting for it runs in between rather than behind the whole
    /// download. Another slice follows while a mailbox stopped at the budget
    /// and the slice saved something, the tick was not stopped and the
    /// runtime not retired, both asked again once the turn is back; the tick
    /// still ends with every body and reports one outcome for all its slices
    /// ([`absorb`]).
    ///
    /// What the slices recorded in the report is taken out before the turn
    /// is let go, since a drain in between resets it, and put back once the
    /// last slice is over, for [`AccountRuntime::run_tick`] to read.
    async fn body_in_slices<'a>(&'a self, ctx: TickContext, turn: &TurnSlot<'a>) -> Result<()> {
        let mut total: Option<SyncResult> = None;
        let mut failed_mutations = 0;
        let mut slices = 0;
        let ended = loop {
            slices += 1;
            let ran = (self.hooks.body)(ctx.clone()).await;
            let slice = lock(&self.report.sync).take();
            let again = ran.is_ok()
                && slice
                    .as_ref()
                    .is_some_and(|slice| slice.bodies_truncated > 0 && slice.saved > 0);
            if let Some(slice) = slice {
                total = Some(absorb(total, slice));
            }
            if !again || crate::sync::stops_at(ctx.stop.as_ref(), crate::sync::StopPoint::Fetch) {
                break ran;
            }
            failed_mutations += self.report.failed_mutations.swap(0, Ordering::SeqCst);
            drop(lock(turn).take());
            let guard = self
                .turn
                .take(format!("the sync body of a {:?} tick", ctx.kind))
                .await;
            *lock(turn) = Some(guard);
            // A cancel or the daemon's shutdown may have landed while another
            // holder had the turn: the next slice would cost a login, a
            // listing and a drafts reconcile before its first stop point.
            if *self.retired.borrow()
                || crate::sync::stops_at(ctx.stop.as_ref(), crate::sync::StopPoint::Fetch)
            {
                break ran;
            }
            debug!(
                "[daemon] {}: a {:?} tick runs its body slice {} after letting go of its turn",
                self.account,
                ctx.kind,
                slices + 1
            );
        };
        *lock(&self.report.sync) = total;
        self.report
            .failed_mutations
            .fetch_add(failed_mutations, Ordering::SeqCst);
        if slices > 1 {
            info!(
                "[daemon] {}: a {:?} tick downloaded its bodies in {slices} slices",
                self.account, ctx.kind
            );
        }
        ended
    }

    /// The calendar half of the tick (PERSO-200): after the mail pass and
    /// whatever it did, since the calendar reaches its own server API, and
    /// off the reactor, since the sync holds a store across its awaits.
    /// `true` when the account's calendar cache moved.
    async fn sync_calendar(&self) -> crate::calendar_sync::Polled {
        use crate::calendar_sync::Polled;
        if !self.calendar {
            return Polled::NoBackend;
        }
        let cfg = Arc::clone(&self.config);
        off_thread("the calendar sync", move || async move {
            crate::calendar_sync::poll_account(&cfg, chrono::Utc::now()).await
        })
        .await
        .unwrap_or_else(|e| Polled::Failed {
            error: format!("{e:#}"),
            missing_scope: false,
        })
    }

    /// Fold what the calendar sync did into the tick's outcome. On an
    /// account whose one server is its calendar's (PERSO-318) it is the
    /// tick's own outcome, its failure the tick's error; on every other
    /// account the tick reports the mail pass, and a failed calendar sync is
    /// only logged, a sign-in without the calendar scope quietly, since the
    /// diagnostics already prompt for the re-login.
    fn report_calendar(&self, polled: crate::calendar_sync::Polled, outcome: &mut TickOutcome) {
        use crate::calendar_sync::Polled;
        let calendar_only = self.config.syncs_only_a_calendar();
        match polled {
            Polled::NoBackend => {}
            Polled::Synced(report) if calendar_only => {
                outcome.calendar = Some(mp_protocol::calendar::CalendarSynced {
                    calendars: report.calendars,
                    upserts: report.upserts,
                    removed: report.removed,
                    failed: report.failed,
                });
            }
            Polled::Synced(_) => {}
            Polled::Failed { error, .. } if calendar_only => outcome.error = Some(error),
            Polled::Failed {
                missing_scope: true,
                error,
            } => debug!("[calendar] {}: not syncing: {error}", self.account),
            Polled::Failed { error, .. } => {
                warn!(
                    "[calendar] {}: the calendar sync failed: {error}",
                    self.account
                )
            }
        }
    }

    /// Fold the correspondents a tick's pass inserted into the account's
    /// contact index, through the hook the guarded pass and the first sync
    /// use, and answer how many contacts the index then holds.
    ///
    /// The tick is how a running daemon syncs, and until PERSO-234 it was the
    /// one pass that dropped its observations, so a correspondent first seen
    /// in a scheduled or a watcher tick stayed unsearchable until a rebuild.
    async fn index_contacts(&self, observations: Vec<FreshObservation>) -> Option<usize> {
        crate::contacts::hooks::bump_after_sync_off_reactor(&self.config, observations).await
    }
}

impl std::fmt::Debug for AccountRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountRuntime")
            .field("account", &self.account)
            .field("readiness", &self.readiness)
            .field("pool", &self.pool)
            .field("body_deadline", &self.body_deadline)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// The production hooks
// ---------------------------------------------------------------------------

/// The real drains and the real sync, which is what [`AccountRuntime::start`]
/// and [`AccountRuntime::start_at`] install.
fn production_hooks(
    cfg: Arc<AccountConfig>,
    report: TickReport,
    watch: DraftWatchCell,
) -> TickHooks {
    TickHooks {
        outbox: outbox_hook(Arc::clone(&cfg)),
        mutations: mutations_hook(Arc::clone(&cfg), report.clone(), Arc::clone(&watch)),
        body: body_hook(cfg, report, watch),
    }
}

/// The account's drafts mirror state as its store holds it (#0143): whether
/// it mirrors, each draft's `draft_sync` row, and the drafts whose push was
/// parked `failed`. An account with no store yet mirrors nothing so far.
pub(crate) fn mirror_state(cfg: &AccountConfig) -> Result<crate::daemon::watch::MirrorState> {
    let mut state = crate::daemon::watch::MirrorState {
        enabled: crate::draft_mirror::mirror_enabled(cfg),
        ..Default::default()
    };
    let path = crate::config::store_path(&cfg.name);
    if !state.enabled || !path.exists() {
        return Ok(state);
    }
    let store = crate::store::pool::read_store(&path)?;
    state.rows = crate::store::draft_sync::load(&store, &cfg.name)?
        .into_iter()
        .map(|row| (row.draft_id, (row.synced_hash, row.synced_at)))
        .collect();
    state.failed = crate::pending_ops::failed_draft_pushes(&store, &cfg.name)?
        .into_iter()
        .collect();
    Ok(state)
}

/// Read the account's drafts mirror state and pass it to the draft watcher,
/// when the runtime has one. Logged and skipped on failure: the watcher then
/// keeps the state it had, and the next drain tries again.
fn publish_mirror_state(cfg: &AccountConfig, cell: &DraftWatchCell) {
    let Some(watch) = cell.get() else {
        return;
    };
    match mirror_state(cfg) {
        Ok(state) => watch.set_mirror(&cfg.name, state),
        Err(e) => warn!(
            "[drafts] reading the mirror state of {} failed: {e:#}",
            cfg.name
        ),
    }
}

/// The outbox drain (#0037 item 5): a Sent copy that could not be appended when
/// the message was sent is retried on the tick.
///
/// Silent by design, so it adds nothing to the status text: it only finishes
/// work the user already saw succeed. A clean account costs one `COUNT`.
fn outbox_hook(cfg: Arc<AccountConfig>) -> DrainHook {
    Arc::new(move |ctx: TickContext| {
        let cfg = Arc::clone(&cfg);
        async move {
            if let Err(e) = off_thread("the outbox drain", move || async move {
                crate::send::resume_outbox(&cfg).await;
            })
            .await
            {
                warn!(
                    "[outbox] draining {} at {:?} failed: {e:#}",
                    ctx.account, ctx.phase
                );
            }
            String::new()
        }
        .boxed()
    })
}

/// The mutation-queue drain (#0039): archive, delete, move and flag toggles
/// enqueued locally are retired under the engine lock this runtime holds.
///
/// A drained op is silent; a failed one has already been rolled back, so the
/// suffix points at the log rather than repeating the per-op error. The wording
/// is the TUI's, so the same tick reads the same way in both clients.
fn mutations_hook(cfg: Arc<AccountConfig>, report: TickReport, watch: DraftWatchCell) -> DrainHook {
    Arc::new(move |ctx: TickContext| {
        let cfg = Arc::clone(&cfg);
        let report = report.clone();
        let watch = Arc::clone(&watch);
        async move {
            let drained = off_thread("the mutation-queue drain", move || async move {
                let drained = crate::pending_ops::resume_account_or_busy(&cfg).await;
                // A push or a delete of a draft moves the mirror state the
                // watcher shows (#0143).
                if matches!(drained, Ok(crate::pending_ops::Resume::Drained(_))) {
                    publish_mirror_state(&cfg, &watch);
                }
                drained
            })
            .await
            .and_then(|inner| inner);
            match drained {
                Ok(crate::pending_ops::Resume::Busy) => {
                    // Ops are owed and another pass holds the turn. A tick
                    // ignores this (its next run drains them); the debounced
                    // drainer retries (#0133).
                    debug!(
                        "[pending_ops] {} was refused the engine turn at {:?}; ops stay queued",
                        ctx.account, ctx.phase
                    );
                    report.mark_busy();
                    String::new()
                }
                Ok(crate::pending_ops::Resume::Drained(drained)) => {
                    lock(&report.restored).extend(drained.restored);
                    if drained.failed == 0 {
                        return String::new();
                    }
                    // Added rather than stored: a tick drains twice, and the
                    // outcome reports what the whole tick rolled back.
                    report
                        .failed_mutations
                        .fetch_add(drained.failed as u64, Ordering::SeqCst);
                    format!(
                        "; {} mutation(s) failed and were rolled back (see the log)",
                        drained.failed
                    )
                }
                Ok(_) => String::new(),
                Err(e) => {
                    warn!(
                        "[pending_ops] draining {} at the {:?} phase failed: {e:#}",
                        ctx.account, ctx.phase
                    );
                    String::new()
                }
            }
        }
        .boxed()
    })
}

/// The sync itself, against the account's real IMAP server or Graph mailbox.
///
/// The backend is built inside the hook rather than at start: it needs
/// [`crate::config::ImapConfig::load`], which reads the keyring, or the Graph
/// token cache, and an account
/// whose credentials are missing must still be a runtime that serves reads and
/// drains queues. A failed load is the body's `Err`, which the tail drain runs
/// after and the outcome carries.
fn body_hook(cfg: Arc<AccountConfig>, report: TickReport, watch: DraftWatchCell) -> BodyHook {
    // Whether this runtime has listed the server's folders yet: the first tick
    // lists, and so does every full one (#0141).
    let listed = Arc::new(AtomicBool::new(false));
    Arc::new(move |ctx: TickContext| {
        let cfg = Arc::clone(&cfg);
        let report = report.clone();
        let listed = Arc::clone(&listed);
        let watch = Arc::clone(&watch);
        async move {
            let observations = report.observations.clone();
            let result = off_thread("the sync body", move || async move {
                let synced = sync_once(&cfg, &ctx, &listed, &observations).await;
                // The drafts mirror's reconcile (#0143), after the sync and
                // whatever it did: the Drafts folder is read on its own, so a
                // failed sync of the mail folders does not hold it back, and
                // a failed reconcile is logged rather than failing the tick.
                // A refused login is the exception, since the reconcile needs
                // the same login, over IMAP or Graph alike.
                if !login_was_refused(&synced) {
                    if let Err(e) = crate::draft_mirror::reconcile_account(&cfg).await {
                        warn!(
                            "[drafts] reconciling the drafts of {} failed: {e:#}",
                            cfg.name
                        );
                    }
                    publish_mirror_state(&cfg, &watch);
                    // The notes folder likewise (PERSO-373), which publishes
                    // `note.changed` itself when the merge changed the list.
                    if let Err(e) = crate::notes_sync::sync_account(&cfg).await {
                        warn!("[notes] syncing the notes of {} failed: {e:#}", cfg.name);
                    }
                }
                synced
            })
            .await
            .and_then(|inner| inner)?;
            *lock(&report.sync) = Some(result);
            Ok(())
        }
        .boxed()
    })
}

/// The drafts reconcile on its own (#0143): the body hook's reconcile without
/// the sync before it, off the reactor for the same reason.
fn drafts_hook(cfg: Arc<AccountConfig>, watch: DraftWatchCell) -> DraftsHook {
    Arc::new(move || {
        let cfg = Arc::clone(&cfg);
        let watch = Arc::clone(&watch);
        async move {
            let ran = off_thread("the drafts reconcile", move || async move {
                if let Err(e) = crate::draft_mirror::reconcile_account(&cfg).await {
                    warn!(
                        "[drafts] reconciling the drafts of {} failed: {e:#}",
                        cfg.name
                    );
                }
                publish_mirror_state(&cfg, &watch);
            })
            .await;
            if let Err(e) = ran {
                warn!("[drafts] {e:#}");
            }
        }
        .boxed()
    })
}

/// The runtime the production hooks `block_on`, built on first use and kept for
/// the process lifetime.
///
/// One shared multi-thread runtime rather than one per call, for the reason
/// `src/tui/runtime.rs` records (#0095): building and tearing a runtime down
/// per background action costs a worker thread per core every time.
static HOOK_RUNTIME: std::sync::LazyLock<tokio::runtime::Runtime> =
    std::sync::LazyLock::new(|| {
        tokio::runtime::Runtime::new().expect("building the daemon tick's runtime")
    });

/// Drive a future that is not `Send` on a thread of its own, and await its
/// result here.
///
/// Every production hook needs this. The store paths hold a `&Store` across
/// their awaits and `rusqlite::Connection` is not `Sync`, so the futures
/// [`crate::send::resume_outbox`], [`crate::pending_ops::resume_account`] and
/// [`crate::sync::engine::run_sync`] return are not `Send` and cannot be a
/// [`BoxFuture`]. `block_on` is called from a plain thread, never from a tokio
/// worker, so it cannot nest one runtime inside another.
pub(crate) async fn off_thread<T, Fut>(
    label: &'static str,
    make: impl FnOnce() -> Fut + Send + 'static,
) -> Result<T>
where
    Fut: std::future::Future<Output = T>,
    T: Send + 'static,
{
    let (done, wait) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = done.send(HOOK_RUNTIME.block_on(make()));
    });
    wait.await
        .with_context(|| format!("{label} ended without reporting an outcome"))
}

/// How many new messages per mailbox a tick of `kind` downloads, on either
/// transport, when its caller asked for `asked`: the asked bound on a quick
/// tick, else [`QUICK_TICK_LIMIT`]; no bound on a full one, whatever was
/// asked.
pub fn tick_bound(kind: TickKind, asked: Option<usize>) -> usize {
    match kind {
        TickKind::Quick => asked.unwrap_or(QUICK_TICK_LIMIT),
        TickKind::Full => usize::MAX,
    }
}

/// Bring the account's folder list up to date before a tick picks its
/// targets (#0141): the server is listed on the runtime's first tick and on
/// every full one, so a folder created since appears within a full-sync
/// interval, and a quick tick costs no `LIST`.
///
/// A failed listing is logged and the tick syncs what the stored listing
/// holds: the folders the account had a tick ago, or its configured
/// mailboxes when it was never listed, since the mail it can reach is still
/// worth fetching. A login the server refused is the one failure that is the
/// tick's error (PERSO-296): no folder can be fetched without that login.
async fn refresh_catalogue(cfg: &AccountConfig, kind: TickKind, listed: &AtomicBool) -> Result<()> {
    if kind == TickKind::Quick && listed.load(Ordering::SeqCst) {
        return Ok(());
    }
    match crate::catalogue::discover::refresh(cfg).await {
        Ok(_) => listed.store(true, Ordering::SeqCst),
        Err(e) if crate::login_gate::login_rejected(&e).is_some() => return Err(e),
        Err(e) => warn!(
            "[catalogue] listing the folders of {} failed; this tick syncs the ones it knew: {e:#}",
            cfg.name
        ),
    }
    Ok(())
}

/// Read the server's counts of the `status-only` folders after a tick, which
/// is what their sidebar rows show. Logged and skipped on failure, like the
/// listing.
async fn refresh_status_counts(cfg: &AccountConfig) {
    if let Err(e) = crate::catalogue::discover::refresh_counts(cfg).await {
        warn!(
            "[catalogue] counting the folders of {} failed: {e:#}",
            cfg.name
        );
    }
}

/// One sync pass over every folder of the catalogue a tick syncs.
async fn sync_once(
    cfg: &AccountConfig,
    ctx: &TickContext,
    listed: &AtomicBool,
    observations: &ObservationSink,
) -> Result<SyncResult> {
    refresh_catalogue(cfg, ctx.kind, listed).await?;
    let targets = crate::catalogue::Catalogue::load(cfg).targets();
    let mut result = if cfg.auth_method == crate::config::AuthMethod::Graph {
        sync_once_graph(cfg, ctx, &targets, observations).await
    } else {
        sync_once_imap(cfg, ctx, &targets, observations).await
    };
    if let Ok(pass) = &mut result {
        crate::sync::retain_given_up_of(&mut pass.given_up, &targets);
    }
    if !login_was_refused(&result) {
        refresh_status_counts(cfg).await;
    }
    result
}

/// Whether a pass ended on a login the server refused, after which nothing
/// else of the tick can reach the server either (PERSO-296).
fn login_was_refused<T>(result: &Result<T>) -> bool {
    result
        .as_ref()
        .is_err_and(|e| crate::login_gate::login_rejected(e).is_some())
}

/// The IMAP body of a tick: the engine over the account's targets.
async fn sync_once_imap(
    cfg: &AccountConfig,
    ctx: &TickContext,
    targets: &[crate::sync::SyncTarget],
    observations: &ObservationSink,
) -> Result<SyncResult> {
    use crate::config::ImapConfig;
    use crate::store::{BlobStore, Store};
    use crate::sync::engine::{run_sync, SyncRun};

    let imap_config = ImapConfig::load(cfg)?;

    // The writer connection, and it is not one of the pool's: a sync
    // transaction must never occupy a read slot
    // (docs/baselines/decisions/read-pool.md).
    let store = Store::open(crate::config::store_path(&cfg.name))?;
    let blobs = BlobStore::for_account(&cfg.name);
    let budget = tick_time(ctx.kind, ctx.limit, ctx.body_deadline).body_budget;
    let mut backend = crate::imap_client::ImapBackend::new(&imap_config).with_body_budget(budget);
    let mut span = crate::timing::TimingSpan::with_context("daemon_tick", cfg.name.clone());

    // Unguarded on purpose: this runtime is holding `store.lock` already. See
    // the module docs.
    let result = run_sync(
        &mut backend,
        &SyncRun {
            store: &store,
            blobs: &blobs,
            account: &cfg.name,
            targets,
            limit: ctx.limit,
            dry_run: false,
            stop: ctx.stop.as_ref(),
            observations,
        },
        &mut span,
    )
    .await?;
    Ok(result)
}

/// The Graph body of a tick: the sync engine over the Graph backend
/// (`graph::sync_mailboxes`, PERSO-213), the same pass `mp sync --mailbox`
/// runs, over every configured mailbox.
///
/// A quick tick is bounded at [`QUICK_TICK_LIMIT`] new messages per mailbox,
/// which is also what lets it walk `/messages/delta` from the stored token
/// (#0042); a full tick relists every folder and re-mints the token. Throttling
/// is the backend's: a 429 or 503 sub-response's `Retry-After` paces the next
/// batch, and a pass the throttle runs out of budget defers its prune to the
/// next tick.
///
/// The body-fetch deadline (#0113) is not spent as a body budget here, as the
/// IMAP backend spends it; it sizes a quick pass's ceiling instead
/// ([`tick_time`]): a quick pass that outlives it is cut off and
/// reported as the tick's error, so a request that never returns cannot hold
/// the run slot and starve every later tick. Cutting it off is safe at any
/// await point, because every store write in the pass (a batch's ingest, a
/// flag update, a repair, a cursor, a prune) is a synchronous transaction
/// between two awaits; the next tick picks up from what the store holds, and
/// since the engine ingests a batch of 20 before it downloads the next, a cut
/// costs at most the batch in flight.
///
/// A full tick has no ceiling, so a full sync of a large folder is never cut
/// off as an error; the Graph client's connect and idle-read timeouts bound
/// each request, which is what frees the slot on a dead connection, and the
/// tick's stop is asked between two batches.
///
/// The pass opens its own writer connection, unguarded, like the IMAP engine
/// above: this runtime already holds the account's engine lock.
async fn sync_once_graph(
    cfg: &AccountConfig,
    ctx: &TickContext,
    targets: &[crate::sync::SyncTarget],
    observations: &ObservationSink,
) -> Result<SyncResult> {
    let graph = crate::config::GraphConfig::load(cfg)?;
    within_ceiling(
        tick_time(ctx.kind, ctx.limit, ctx.body_deadline).ceiling,
        crate::graph::sync_mailboxes(
            &graph,
            &cfg.name,
            targets,
            ctx.limit,
            false,
            ctx.stop.as_ref(),
            observations,
        ),
    )
    .await
}

/// How many body-fetch deadlines a quick Graph tick may last: ten minutes at
/// the default thirty seconds, far more than its [`QUICK_TICK_LIMIT`] messages
/// per mailbox need, while a pass stuck on a dead connection still frees the
/// run slot.
const GRAPH_TICK_CEILING_FACTOR: u32 = 20;

/// What bounds a tick's time, decided in one place ([`tick_time`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TickTime {
    /// What the IMAP backend may spend downloading bodies, all mailboxes
    /// together, before it stops between two batches (#0113).
    body_budget: Option<Duration>,
    /// The longest a Graph pass may run before it is cut off as an error.
    ceiling: Option<Duration>,
    /// Whether the IMAP body runs in slices of `body_budget`, letting go of
    /// the turn between two of them, until no mailbox stopped at it
    /// ([`AccountRuntime::body_in_slices`]).
    until_complete: bool,
}

/// What bounds a tick of `kind` whose bound is `limit` new messages per
/// mailbox, on an account whose body-fetch deadline is `body_deadline`
/// (`None` when configured `0`, unbounded).
///
/// - A quick tick with the usual bound, the scheduler's, the watcher's and a
///   client's quick sync, spends the deadline as its IMAP body budget, and a
///   Graph one is cut off at [`GRAPH_TICK_CEILING_FACTOR`] deadlines.
/// - A quick tick with a larger bound (`mp sync -n 150`) is a user asking for
///   that many messages, and a full tick is the pass the user asks for to
///   fetch every body, and the only one that can, since an IMAP quick window
///   is the newest UIDs and the older bodies a cut full pass left would wait
///   below it for the next full sync while the full pass reported itself
///   done. Both must finish however large the mailbox: no Graph ceiling, and
///   an IMAP body in slices of the deadline until it is complete, so the
///   turn a send or a drain waits for comes free between two slices rather
///   than after the whole download. They are stopped with their cancel
///   (PERSO-321).
///
/// The HTTP client's own connect and idle-read timeouts still bound each
/// Graph request when there is no ceiling.
fn tick_time(kind: TickKind, limit: usize, body_deadline: Option<Duration>) -> TickTime {
    match kind {
        TickKind::Quick if limit <= QUICK_TICK_LIMIT => TickTime {
            body_budget: body_deadline,
            // Saturating: the config accepts any deadline, and one past
            // `u64::MAX / 20` seconds would overflow; below that it is exact.
            ceiling: body_deadline
                .map(|deadline| deadline.saturating_mul(GRAPH_TICK_CEILING_FACTOR)),
            until_complete: false,
        },
        TickKind::Quick | TickKind::Full => TickTime {
            body_budget: body_deadline,
            ceiling: None,
            until_complete: body_deadline.is_some(),
        },
    }
}

/// Run `pass`, giving up on it once `ceiling` has passed.
async fn within_ceiling<F>(ceiling: Option<Duration>, pass: F) -> Result<SyncResult>
where
    F: std::future::Future<Output = Result<SyncResult>>,
{
    let Some(ceiling) = ceiling else {
        return pass.await;
    };
    match tokio::time::timeout(ceiling, pass).await {
        Ok(result) => result,
        Err(_) => Err(anyhow::anyhow!(
            "the Graph sync pass ran past its {}s ceiling and was cut off; \
             the next tick resumes from what it stored",
            ceiling.as_secs()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The drafts mirror state a drain publishes borrows the runtime's read
    /// pool: it opens no store of its own.
    #[test]
    fn the_mirror_state_read_borrows_the_runtimes_pool() {
        crate::store::counters::arm();
        let _data = crate::config::test_env::TestDataDir::new();
        let mut cfg = config("alpha", 0);
        cfg.drafts.mirror = true;
        let path = crate::config::store_path(&cfg.name);
        crate::config::create_private_dir_all(path.parent().unwrap()).unwrap();
        let _pool = crate::store::pool::ReadPool::open(&path, 2).unwrap();

        let (opens, _) = crate::store::counters::on_this_thread();
        let state = mirror_state(&cfg).expect("the mirror state reads");
        let (opens_after, _) = crate::store::counters::on_this_thread();
        assert!(state.enabled);
        assert_eq!(
            opens_after - opens,
            0,
            "the mirror state read opened a store"
        );
    }

    /// A runtime built with hooks that record nothing, for the cases that only
    /// need a started runtime.
    fn quiet_hooks() -> TickHooks {
        let quiet: DrainHook = Arc::new(|_ctx| async { String::new() }.boxed());
        TickHooks {
            outbox: Arc::clone(&quiet),
            mutations: quiet,
            body: Arc::new(|_ctx| async { Ok(()) }.boxed()),
        }
    }

    /// A pass outside the tick (`mp sync --mailbox`, PERSO-186) hands its
    /// arrivals to the judges through the judging record, under a stamp no
    /// later than the value it moves, and leaves the completed-tick record,
    /// the scheduler's, alone; a pass with no arrivals moves neither.
    #[tokio::test]
    async fn a_noted_pass_moves_the_judging_record_and_not_the_tick_record() {
        let dir = tempfile::tempdir().unwrap();
        let runtime =
            AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 0), 1, quiet_hooks())
                .unwrap();
        let ticked = *runtime.completed_ticks().borrow();
        let judging = *runtime.judging().borrow();
        tokio::time::sleep(Duration::from_millis(5)).await;

        runtime.note_pass(Vec::new());
        assert_eq!(*runtime.judging().borrow(), judging, "nothing to judge");
        assert_eq!(*runtime.completed_ticks().borrow(), ticked);

        let arrival = InboxArrival {
            row_id: 7,
            message_id: "<seven@example.com>".to_string(),
            from: "ada@example.com".to_string(),
            subject: "Engine".to_string(),
        };
        runtime.note_pass(vec![arrival.clone()]);
        assert_eq!(*runtime.completed_ticks().borrow(), ticked, "not a tick");
        let through = *runtime.judging().borrow();
        assert!(through > judging, "the judges are woken");
        assert_eq!(runtime.take_arrivals(through), vec![arrival]);
        assert!(runtime.take_arrivals(through).is_empty(), "taken once");

        runtime.tick(TickKind::Quick).await;
        assert_eq!(
            *runtime.judging().borrow(),
            *runtime.completed_ticks().borrow(),
            "a tick moves both, to one instant"
        );
    }

    fn config(name: &str, deadline_secs: u64) -> AccountConfig {
        AccountConfig {
            name: name.to_string(),
            imap: crate::config::ImapSettings {
                body_fetch_deadline_secs: deadline_secs,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn tick_context(kind: TickKind) -> TickContext {
        TickContext {
            account: "evoqs".to_string(),
            kind,
            limit: tick_bound(kind, None),
            phase: Phase::Body,
            body_deadline: Some(Duration::from_secs(30)),
            stop: None,
        }
    }

    fn graph_config() -> AccountConfig {
        let mut cfg = AccountConfig {
            name: "evoqs".to_string(),
            auth_method: crate::config::AuthMethod::Graph,
            ..Default::default()
        };
        let mapping = |server: &str| crate::config::MailboxMapping {
            server: server.to_string(),
        };
        cfg.mailboxes.inbox = Some(mapping("Inbox"));
        cfg.mailboxes.sent = Some(mapping("Sent Items"));
        cfg.mailboxes.extra = Some(vec![mapping("Junk Email")]);
        cfg
    }

    /// A Graph account's tick body takes the Graph backend rather than
    /// refusing (the gap #0134 left): with no `[accounts.oauth2]` it fails on
    /// the Graph configuration, before any IMAP load and before any network.
    #[tokio::test]
    async fn a_graph_tick_body_runs_the_graph_backend() {
        for kind in [TickKind::Quick, TickKind::Full] {
            let sink = ObservationSink::default();
            let err = sync_once(
                &graph_config(),
                &tick_context(kind),
                &AtomicBool::new(true),
                &sink,
            )
            .await
            .expect_err("no oauth2 settings, so the Graph config cannot load");
            let text = format!("{err:#}");
            assert!(
                text.contains("Graph auth_method requires [accounts.oauth2]"),
                "{text}"
            );
            assert!(!text.contains("no Graph backend"), "{text}");
        }
    }

    /// A quick Graph pass that never returns (a request on a dead
    /// connection) is cut off at its ceiling, twenty body-fetch deadlines,
    /// and reported as an error; a pass that finishes in time is returned
    /// untouched, and an unbounded deadline imposes no ceiling.
    #[tokio::test]
    async fn a_graph_pass_that_hangs_is_cut_off_at_its_ceiling() {
        let ceiling = |deadline| tick_time(TickKind::Quick, QUICK_TICK_LIMIT, deadline).ceiling;
        assert_eq!(
            ceiling(Some(Duration::from_secs(30))),
            Some(Duration::from_secs(600))
        );
        assert_eq!(ceiling(None), None);

        let started = tokio::time::Instant::now();
        let err = within_ceiling(
            Some(Duration::from_millis(50)),
            std::future::pending::<Result<SyncResult>>(),
        )
        .await
        .expect_err("a hung pass is cut off");
        assert!(format!("{err:#}").contains("cut off"), "{err:#}");
        assert!(started.elapsed() >= Duration::from_millis(50));

        let done = within_ceiling(Some(Duration::from_secs(600)), async {
            Ok(SyncResult {
                saved: 3,
                ..Default::default()
            })
        })
        .await
        .expect("a pass in time is returned");
        assert_eq!(done.saved, 3);

        let unbounded = within_ceiling(None, async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(SyncResult::default())
        })
        .await;
        assert!(unbounded.is_ok(), "no ceiling, no cut-off");
    }

    /// The config accepts any body-fetch deadline, so twenty of a huge one
    /// saturate rather than overflow, and a pass under that ceiling runs to
    /// its end like one under no ceiling.
    #[tokio::test]
    async fn a_quick_tick_with_a_huge_deadline_does_not_overflow() {
        let huge = Some(Duration::from_secs(1_000_000_000_000_000_000));
        let ceiling = tick_time(TickKind::Quick, QUICK_TICK_LIMIT, huge).ceiling;
        assert_eq!(ceiling, Some(Duration::MAX));
        let done = within_ceiling(ceiling, async {
            Ok(SyncResult {
                saved: 1,
                ..Default::default()
            })
        })
        .await
        .expect("a pass under a saturated ceiling is returned");
        assert_eq!(done.saved, 1);
    }

    /// A quick tick with the usual bound spends the body-fetch deadline once
    /// and has a Graph ceiling; one with a larger bound (`mp sync -n 150`)
    /// and a full one have no ceiling and spend the deadline slice after
    /// slice until they are complete, and with no deadline nothing slices.
    #[test]
    fn a_ticks_time_follows_its_kind_and_its_bound() {
        let deadline = Some(Duration::from_secs(30));
        assert_eq!(
            tick_time(TickKind::Quick, 2, deadline),
            TickTime {
                body_budget: deadline,
                ceiling: Some(Duration::from_secs(600)),
                until_complete: false,
            }
        );
        let whole = TickTime {
            body_budget: deadline,
            ceiling: None,
            until_complete: true,
        };
        assert_eq!(
            tick_time(TickKind::Quick, QUICK_TICK_LIMIT + 1, deadline),
            whole
        );
        assert_eq!(tick_time(TickKind::Full, usize::MAX, deadline), whole);
        assert_eq!(
            tick_time(TickKind::Full, usize::MAX, None),
            TickTime {
                body_budget: None,
                ceiling: None,
                until_complete: false,
            }
        );
    }

    /// A full Graph tick has no ceiling: a pass that outlasts twenty
    /// body-fetch deadlines still runs to completion, because cutting it off
    /// would discard every message it downloaded before ingesting.
    #[tokio::test]
    async fn a_full_graph_pass_is_not_cut_off() {
        let deadline = Some(Duration::from_millis(1));
        let ceiling = |deadline| tick_time(TickKind::Full, usize::MAX, deadline).ceiling;
        assert_eq!(ceiling(deadline), None);
        assert_eq!(ceiling(None), None);

        let done = within_ceiling(ceiling(deadline), async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(SyncResult {
                saved: 7,
                ..Default::default()
            })
        })
        .await
        .expect("a full pass runs to completion");
        assert_eq!(done.saved, 7);
    }

    /// A tick whose body hit the ceiling frees the run slot: the next tick
    /// runs its body rather than joining a pass that never ends.
    #[tokio::test]
    async fn a_tick_cut_off_at_its_ceiling_lets_the_next_tick_run() {
        let dir = tempfile::tempdir().expect("tempdir");
        let entered = Arc::new(AtomicU64::new(0));
        let mut hooks = quiet_hooks();
        hooks.body = {
            let entered = Arc::clone(&entered);
            Arc::new(move |_ctx: TickContext| {
                entered.fetch_add(1, Ordering::SeqCst);
                async move {
                    within_ceiling(
                        Some(Duration::from_millis(50)),
                        std::future::pending::<Result<SyncResult>>(),
                    )
                    .await
                    .map(|_| ())
                }
                .boxed()
            })
        };
        let runtime = AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 1), 1, hooks)
            .expect("a free lock");

        for expected in 1..=2 {
            let outcome = runtime.tick(TickKind::Quick).await;
            assert!(!outcome.joined, "tick {expected} ran its own body");
            assert!(
                outcome
                    .error
                    .as_deref()
                    .unwrap_or_default()
                    .contains("cut off"),
                "{:?}",
                outcome.error
            );
            assert_eq!(outcome.phases.len(), 5, "the tail still ran");
            assert_eq!(entered.load(Ordering::SeqCst), expected);
        }
        assert_eq!(runtime.readiness(), Readiness::Ready);
    }

    /// Both transports tick over every configured mailbox when the server was
    /// never listed, with the quick bound on a quick tick and none on a full
    /// one.
    #[test]
    fn a_tick_covers_every_configured_mailbox_with_its_kinds_bound() {
        let targets = crate::catalogue::Catalogue::resolve(&graph_config(), &[]).targets();
        let servers: Vec<&str> = targets.iter().map(|t| t.server_name.as_str()).collect();
        assert_eq!(servers, vec!["Inbox", "Sent Items", "Junk Email"]);
        assert_eq!(tick_bound(TickKind::Quick, None), QUICK_TICK_LIMIT);
        assert_eq!(tick_bound(TickKind::Full, None), usize::MAX);
        // `mp sync -n 2` bounds the quick tick it runs, and never a full one.
        assert_eq!(tick_bound(TickKind::Quick, Some(2)), 2);
        assert_eq!(tick_bound(TickKind::Full, Some(2)), usize::MAX);
    }

    /// The five slots, in the only order #0114 allows, and the status text is
    /// the four suffixes concatenated.
    #[tokio::test]
    async fn a_tick_enters_the_five_slots_in_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime =
            AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 9), 1, quiet_hooks())
                .expect("a free lock");

        assert_eq!(runtime.readiness(), Readiness::Ready);
        let outcome = runtime.tick(TickKind::Quick).await;
        assert_eq!(
            outcome.phases,
            vec![
                Phase::HeadOutbox,
                Phase::HeadMutations,
                Phase::Body,
                Phase::TailOutbox,
                Phase::TailMutations,
            ]
        );
        assert_eq!(outcome.body_deadline, Some(Duration::from_secs(9)));
        assert_eq!(outcome.status, "");
        assert_eq!(outcome.error, None);
        assert!(!outcome.blocked && !outcome.joined);
    }

    /// PERSO-321: a joiner whose cancel shuts while it waits stops the tick it
    /// joined, run by a caller with no stop of its own (the watcher, the
    /// scheduler). The body stops at its next stop point, every caller of the
    /// tick is told it stopped, a joiner that was not cancelled included, and
    /// the stopped tick owes no backlog; the next tick runs to its end.
    #[tokio::test]
    async fn a_cancelled_joiner_stops_the_tick_it_joined_for_every_caller() {
        use crate::sync::StopPoint;
        let dir = tempfile::tempdir().expect("tempdir");
        let report = TickReport::default();
        let entered = Arc::new(tokio::sync::Notify::new());
        let mut hooks = quiet_hooks();
        hooks.body = {
            let report = report.clone();
            let entered = Arc::clone(&entered);
            Arc::new(move |ctx: TickContext| {
                let report = report.clone();
                let entered = Arc::clone(&entered);
                async move {
                    entered.notify_one();
                    // A body that asks its stop between batches, for at most
                    // a second, and reports a backlog it did not drain.
                    for _ in 0..200 {
                        if crate::sync::stops_at(ctx.stop.as_ref(), StopPoint::Chunk) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    *lock(&report.sync) = Some(SyncResult {
                        backlogged: vec!["Inbox".to_string()],
                        ..Default::default()
                    });
                    Ok(())
                }
                .boxed()
            })
        };
        let runtime = Arc::new(
            AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 0), 1, hooks)
                .expect("a free lock")
                .with_report(report),
        );

        let runner = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move { runtime.tick(TickKind::Quick).await }
        });
        entered.notified().await;
        let bystander = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move { runtime.tick(TickKind::Quick).await }
        });
        let cancel = CancelToken::new();
        // Quick: a full request waits behind a quick tick rather than
        // joining it (`a_full_request_waits_out_a_quick_tick_...`).
        let joiner = {
            let runtime = Arc::clone(&runtime);
            let cancel = cancel.clone();
            tokio::spawn(async move {
                runtime
                    .tick_until(TickKind::Quick, None, None, Some(&cancel))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = std::time::Instant::now();
        cancel.cancel();

        let ran = runner.await.expect("the runner");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "the body stopped at its next stop point, not at its end"
        );
        assert!(ran.stopped && !ran.joined, "{ran:?}");
        assert!(ran.sync.is_some(), "the runner still carries what it did");
        let joined = joiner.await.expect("the joiner");
        assert!(joined.stopped && joined.joined, "{joined:?}");
        let watched = bystander.await.expect("the other joiner");
        assert!(watched.stopped && watched.joined, "{watched:?}");
        assert!(!runtime.backlog_owed(), "a stopped tick owes no backlog");

        let next = runtime.tick(TickKind::Quick).await;
        assert!(!next.stopped, "a stop belongs to the tick it was asked of");
        assert!(runtime.backlog_owed());
    }

    /// A body hook that records the kind of every tick it runs and holds each
    /// one until `release` is notified, notifying `entered` once inside.
    fn held_hooks(
        seen: &Arc<Mutex<Vec<TickKind>>>,
        entered: &Arc<tokio::sync::Notify>,
        release: &Arc<tokio::sync::Notify>,
    ) -> TickHooks {
        let mut hooks = quiet_hooks();
        hooks.body = {
            let (seen, entered, release) =
                (Arc::clone(seen), Arc::clone(entered), Arc::clone(release));
            Arc::new(move |ctx: TickContext| {
                lock(&seen).push(ctx.kind);
                let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
                async move {
                    entered.notify_one();
                    release.notified().await;
                    Ok(())
                }
                .boxed()
            })
        };
        hooks
    }

    /// A full request that finds a quick tick in flight (the watcher's, the
    /// scheduler's) waits for it to end and then runs a full tick of its own:
    /// taking the quick tick's outcome would report a full sync that never
    /// ran, with the older bodies still unfetched.
    #[tokio::test]
    async fn a_full_request_waits_out_a_quick_tick_and_then_runs_its_own() {
        let dir = tempfile::tempdir().expect("tempdir");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let runtime = Arc::new(
            AccountRuntime::start_at_with_hooks(
                dir.path(),
                config("alpha", 0),
                1,
                held_hooks(&seen, &entered, &release),
            )
            .expect("a free lock"),
        );

        let quick = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move { runtime.tick(TickKind::Quick).await }
        });
        entered.notified().await;
        let full = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move { runtime.tick(TickKind::Full).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !full.is_finished(),
            "the full request waits for the quick tick"
        );
        release.notify_one();
        let quick = quick.await.expect("the quick tick");
        assert_eq!(quick.kind, TickKind::Quick);
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .unwrap_or_else(|_| panic!("no full body ran after the quick tick: {:?}", lock(&seen)));
        release.notify_one();
        let full = full.await.expect("the full tick");
        assert_eq!(full.kind, TickKind::Full, "{full:?}");
        assert!(!full.joined, "it ran a body of its own");
        assert_eq!(*lock(&seen), [TickKind::Quick, TickKind::Full]);
    }

    /// A quick tick and a full one that find a full tick in flight (the
    /// scheduler's, the watcher's) join it: it covers whatever either asked
    /// for. Two client passes that find it wait for it instead and share one
    /// full tick that starts after it (PERSO-258).
    #[tokio::test]
    async fn ticks_join_a_full_tick_in_flight_and_client_passes_share_one_after_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let runtime = Arc::new(
            AccountRuntime::start_at_with_hooks(
                dir.path(),
                config("alpha", 0),
                1,
                held_hooks(&seen, &entered, &release),
            )
            .expect("a free lock"),
        );

        let full = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move { runtime.tick(TickKind::Full).await }
        });
        entered.notified().await;
        let joiners: Vec<_> = [TickKind::Quick, TickKind::Full]
            .into_iter()
            .map(|kind| {
                let runtime = Arc::clone(&runtime);
                tokio::spawn(async move { runtime.tick(kind).await })
            })
            .collect();
        let passes: Vec<_> = (0..2)
            .map(|_| {
                let runtime = Arc::clone(&runtime);
                tokio::spawn(async move {
                    let cancel = CancelToken::new();
                    runtime
                        .tick_until(TickKind::Full, None, None, Some(&cancel))
                        .await
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        release.notify_one();
        assert!(!full.await.expect("the full tick").joined);
        for joiner in joiners {
            let joined = joiner.await.expect("a joiner");
            assert!(joined.joined && joined.kind == TickKind::Full, "{joined:?}");
        }

        // The follow-up may already be in: the passes decide again the
        // instant the full tick reports, as the ticks that joined it return.
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .unwrap_or_else(|_| panic!("no follow-up ran: {:?}", lock(&seen)));
        tokio::time::sleep(Duration::from_millis(50)).await;
        release.notify_one();
        let mut ran = 0;
        for pass in passes {
            let pass = pass.await.expect("a client pass");
            assert!(pass.kind == TickKind::Full && !pass.stopped, "{pass:?}");
            ran += usize::from(!pass.joined);
        }
        assert_eq!(ran, 1, "one pass ran the follow-up and the other joined it");
        assert_eq!(
            *lock(&seen),
            [TickKind::Full, TickKind::Full],
            "one body ran for the ticks and one more for both passes"
        );
    }

    /// D3e: the listed rows a tick's pass recorded travel in the runner's
    /// outcome, for its commit to publish, and a tick that joined it carries
    /// none, so the one pass is published once.
    #[tokio::test]
    async fn a_tick_carries_its_listed_rows_and_a_joiner_carries_none() {
        use crate::sync::{Listed, ListedChange};
        let dir = tempfile::tempdir().expect("tempdir");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let report = TickReport::default();
        let mut hooks = held_hooks(&seen, &entered, &release);
        let held = Arc::clone(&hooks.body);
        hooks.body = {
            let report = report.clone();
            Arc::new(move |ctx: TickContext| {
                report.observations.push_listed(Listed {
                    id: 7,
                    message_id: "<seven@x>".to_string(),
                    mailbox: "inbox".to_string(),
                    change: ListedChange::Inserted,
                    thread: None,
                });
                held(ctx)
            })
        };
        let runtime = Arc::new(
            AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 0), 1, hooks)
                .expect("a free lock")
                .with_report(report),
        );

        let full = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move { runtime.tick(TickKind::Full).await }
        });
        entered.notified().await;
        let joiner = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move { runtime.tick(TickKind::Quick).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        release.notify_one();
        let full = full.await.expect("the full tick");
        assert!(!full.joined);
        let ids: Vec<i64> = full.listed.rows.iter().map(|listed| listed.id).collect();
        assert_eq!(ids, vec![7], "the runner carries its pass's rows");
        let joined = joiner.await.expect("a joiner");
        assert!(joined.joined, "{joined:?}");
        assert!(
            joined.listed.is_empty(),
            "a joiner carries none: {:?}",
            joined.listed
        );
    }

    /// A full request cancelled while it waits behind a quick tick ends
    /// stopped at once, having run nothing, and leaves the quick tick it only
    /// waited behind to run to its end: that tick is not the sync the cancel
    /// was about.
    #[tokio::test]
    async fn a_full_request_cancelled_while_it_waits_leaves_the_quick_tick_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let runtime = Arc::new(
            AccountRuntime::start_at_with_hooks(
                dir.path(),
                config("alpha", 0),
                1,
                held_hooks(&seen, &entered, &release),
            )
            .expect("a free lock"),
        );

        let quick = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move { runtime.tick(TickKind::Quick).await }
        });
        entered.notified().await;
        let cancel = CancelToken::new();
        let full = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            let cancel = cancel.clone();
            async move {
                runtime
                    .tick_until(TickKind::Full, None, None, Some(&cancel))
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel.cancel();
        let full = tokio::time::timeout(Duration::from_millis(500), full)
            .await
            .expect("the cancel ends the wait at once")
            .expect("the full request");
        assert!(full.stopped && full.phases.is_empty(), "{full:?}");
        assert!(full.sync.is_none(), "it ran nothing to report");

        release.notify_one();
        let quick = quick.await.expect("the quick tick");
        assert!(!quick.stopped, "the quick tick ran to its end: {quick:?}");
        assert_eq!(*lock(&seen), [TickKind::Quick]);
    }

    /// PERSO-258: a client's pass that arrives while a tick is in flight
    /// answers with a pass that started after it was asked, so a change the
    /// user made after that tick started (a move, a flag) is in what it
    /// returns. The body here reads the server's state when it starts.
    #[tokio::test]
    async fn a_client_pass_during_a_tick_answers_with_a_pass_that_started_after_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = TickReport::default();
        let changes = Arc::new(AtomicU64::new(0));
        let bodies = Arc::new(AtomicU64::new(0));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let mut hooks = quiet_hooks();
        hooks.body = {
            let report = report.clone();
            let (changes, bodies) = (Arc::clone(&changes), Arc::clone(&bodies));
            let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
            Arc::new(move |_ctx: TickContext| {
                bodies.fetch_add(1, Ordering::SeqCst);
                let saved = changes.load(Ordering::SeqCst) as usize;
                let report = report.clone();
                let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
                async move {
                    entered.notify_one();
                    release.notified().await;
                    *lock(&report.sync) = Some(SyncResult {
                        saved,
                        ..Default::default()
                    });
                    Ok(())
                }
                .boxed()
            })
        };
        let runtime = Arc::new(
            AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 0), 1, hooks)
                .expect("a free lock")
                .with_report(report),
        );

        let scheduled = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move { runtime.tick(TickKind::Quick).await }
        });
        entered.notified().await;
        // The user's change lands after the scheduler's tick read the server.
        changes.fetch_add(1, Ordering::SeqCst);
        let cancel = CancelToken::new();
        let asked = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move {
                runtime
                    .tick_until(TickKind::Quick, None, None, Some(&cancel))
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let releaser = tokio::spawn({
            let release = Arc::clone(&release);
            async move {
                loop {
                    release.notify_one();
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        });

        let scheduled = scheduled.await.expect("the scheduler's tick");
        assert_eq!(scheduled.sync.map(|sync| sync.saved), Some(0));
        let asked = tokio::time::timeout(Duration::from_secs(2), asked)
            .await
            .expect("the client's pass ends")
            .expect("the client's pass");
        releaser.abort();
        assert_eq!(
            asked.sync.as_ref().map(|sync| sync.saved),
            Some(1),
            "the client's pass reflects the change made after the tick started: {asked:?}"
        );
        assert!(!asked.stopped && !asked.joined, "{asked:?}");
        assert_eq!(bodies.load(Ordering::SeqCst), 2, "one more body ran");
    }

    /// PERSO-258 with PERSO-321: two client passes that waited on one tick
    /// ride one follow-up, and a cancel of either while it runs stops it for
    /// both, whichever of the two runs it; the tick they waited on was not
    /// stopped.
    #[tokio::test]
    async fn a_cancel_of_a_pass_riding_the_follow_up_stops_it_for_every_pass_on_it() {
        use crate::sync::StopPoint;
        let dir = tempfile::tempdir().expect("tempdir");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let mut hooks = quiet_hooks();
        hooks.body = {
            let (seen, entered, release) = (
                Arc::clone(&seen),
                Arc::clone(&entered),
                Arc::clone(&release),
            );
            Arc::new(move |ctx: TickContext| {
                lock(&seen).push(ctx.kind);
                let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
                async move {
                    entered.notify_one();
                    // Held until released, asking its stop between batches
                    // for at most a second.
                    let held = async {
                        for _ in 0..200 {
                            if crate::sync::stops_at(ctx.stop.as_ref(), StopPoint::Chunk) {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                    };
                    tokio::select! {
                        () = held => {}
                        () = release.notified() => {}
                    }
                    Ok(())
                }
                .boxed()
            })
        };
        let runtime = Arc::new(
            AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 0), 1, hooks)
                .expect("a free lock"),
        );

        let scheduled = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move { runtime.tick(TickKind::Quick).await }
        });
        entered.notified().await;
        // Each pass's own stop is its token, as `pass_stop` builds it.
        let pass = |cancel: CancelToken| {
            let runtime = Arc::clone(&runtime);
            tokio::spawn(async move {
                let stop = {
                    let cancel = cancel.clone();
                    Stop::new(move |_point| cancel.is_cancelled())
                };
                runtime
                    .tick_until(TickKind::Quick, None, Some(stop), Some(&cancel))
                    .await
            })
        };
        let (cancel_a, cancel_b) = (CancelToken::new(), CancelToken::new());
        let first = pass(cancel_a);
        let second = pass(cancel_b.clone());
        tokio::time::sleep(Duration::from_millis(50)).await;
        release.notify_one();
        let scheduled = scheduled.await.expect("the scheduler's tick");
        assert!(!scheduled.stopped, "{scheduled:?}");
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .unwrap_or_else(|_| panic!("no follow-up ran: {:?}", lock(&seen)));
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = std::time::Instant::now();
        cancel_b.cancel();

        let first = first.await.expect("the first pass");
        let second = second.await.expect("the second pass");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "the follow-up stopped at its next stop point, not at its end"
        );
        assert!(first.stopped && second.stopped, "{first:?} {second:?}");
        assert!(
            first.joined != second.joined,
            "one ran the follow-up and the other joined it: {first:?} {second:?}"
        );
        assert_eq!(*lock(&seen), [TickKind::Quick, TickKind::Quick]);
    }

    /// PERSO-258: two client passes bounded at 2 and 150 that wait out one
    /// tick never leave the 150 one with less than it asked for, whichever
    /// decides first after the tick: it runs its own pass at 150, or the 2
    /// one joins it, or it waits out the 2 one's pass and then runs its own.
    /// Before the wait it would have joined the tick's 100; riding a pass
    /// of 2 would leave it with less than that. Both spawn orders run, since
    /// which pass decides first is the scheduler's choice.
    #[tokio::test]
    async fn a_client_pass_never_rides_a_pass_bounded_below_its_own() {
        for order in [[2, 150], [150, 2]] {
            let dir = tempfile::tempdir().expect("tempdir");
            let limits = Arc::new(Mutex::new(Vec::new()));
            let entered = Arc::new(tokio::sync::Notify::new());
            let release = Arc::new(tokio::sync::Notify::new());
            let mut hooks = quiet_hooks();
            hooks.body = {
                let (limits, entered, release) = (
                    Arc::clone(&limits),
                    Arc::clone(&entered),
                    Arc::clone(&release),
                );
                Arc::new(move |ctx: TickContext| {
                    lock(&limits).push(ctx.limit);
                    let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
                    async move {
                        entered.notify_one();
                        release.notified().await;
                        Ok(())
                    }
                    .boxed()
                })
            };
            let runtime = Arc::new(
                AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 0), 1, hooks)
                    .expect("a free lock"),
            );

            let scheduled = tokio::spawn({
                let runtime = Arc::clone(&runtime);
                async move { runtime.tick(TickKind::Quick).await }
            });
            entered.notified().await;
            let passes: Vec<_> = order
                .into_iter()
                .map(|limit| {
                    let runtime = Arc::clone(&runtime);
                    tokio::spawn(async move {
                        let cancel = CancelToken::new();
                        let outcome = runtime
                            .tick_until(TickKind::Quick, Some(limit), None, Some(&cancel))
                            .await;
                        (limit, outcome)
                    })
                })
                .collect();
            tokio::time::sleep(Duration::from_millis(50)).await;
            let releaser = tokio::spawn({
                let release = Arc::clone(&release);
                async move {
                    loop {
                        release.notify_one();
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
            });
            let scheduled = scheduled.await.expect("the scheduler's tick");
            assert_eq!(scheduled.limit, QUICK_TICK_LIMIT);
            for pass in passes {
                let (asked, outcome) = tokio::time::timeout(Duration::from_secs(2), pass)
                    .await
                    .expect("the client's pass ends")
                    .expect("the client's pass");
                assert!(!outcome.stopped, "{outcome:?}");
                assert!(
                    outcome.limit >= asked,
                    "order {order:?}: the pass bounded at {asked} rode a pass bounded at {}, \
                     bodies {:?}",
                    outcome.limit,
                    lock(&limits)
                );
            }
            releaser.abort();
            let limits = lock(&limits).clone();
            assert_eq!(
                limits[0], QUICK_TICK_LIMIT,
                "the scheduler's tick: {limits:?}"
            );
            assert!(
                limits[1..] == [150] || limits[1..] == [2, 150],
                "order {order:?}: one pass of 150 after the tick, after one of 2 if that one \
                 decided first: {limits:?}"
            );
        }
    }

    /// A body hook that answers its `n`th call with `results[n]` (the last one
    /// once they run out) and holds each call until `release` is notified,
    /// logging "slice" into `order` and notifying `entered` once inside.
    fn sliced_hooks(
        report: &TickReport,
        results: Vec<(usize, usize, usize)>,
        order: &Arc<Mutex<Vec<&'static str>>>,
        entered: &Arc<tokio::sync::Notify>,
        release: &Arc<tokio::sync::Notify>,
    ) -> TickHooks {
        let mut hooks = quiet_hooks();
        let calls = Arc::new(AtomicU64::new(0));
        hooks.body = {
            let (report, order) = (report.clone(), Arc::clone(order));
            let (entered, release) = (Arc::clone(entered), Arc::clone(release));
            Arc::new(move |ctx: TickContext| {
                let call = calls.fetch_add(1, Ordering::SeqCst) as usize;
                let (saved, skipped, truncated) = results[call.min(results.len() - 1)];
                let (report, order) = (report.clone(), Arc::clone(&order));
                let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
                async move {
                    assert_eq!(
                        tick_time(ctx.kind, ctx.limit, ctx.body_deadline).body_budget,
                        Some(Duration::from_secs(9)),
                        "every slice spends the account's budget"
                    );
                    lock(&order).push("slice");
                    entered.notify_one();
                    release.notified().await;
                    report.record_sync(SyncResult {
                        saved,
                        skipped,
                        bodies_truncated: truncated,
                        ..Default::default()
                    });
                    Ok(())
                }
                .boxed()
            })
        };
        hooks
    }

    /// A full tick downloads in slices of the account's body budget and lets
    /// go of the turn between two of them, so a send of a draft with a server
    /// copy waiting for the turn gets it before the full sync ends, and the
    /// full sync still ends with every body: it slices again until no
    /// mailbox stopped at the budget, and reports one outcome for them all.
    #[tokio::test]
    async fn a_full_tick_lets_a_send_in_between_its_slices_and_ends_complete() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = TickReport::default();
        let order = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let hooks = sliced_hooks(
            &report,
            vec![(20, 5, 1), (7, 25, 0), (0, 0, 1)],
            &order,
            &entered,
            &release,
        );
        let runtime = Arc::new(
            AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 9), 1, hooks)
                .expect("a free lock")
                .with_report(report),
        );

        let full = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move { runtime.tick(TickKind::Full).await }
        });
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .expect("the first slice runs");
        let send = tokio::spawn({
            let (runtime, order) = (Arc::clone(&runtime), Arc::clone(&order));
            async move {
                let _turn = runtime.send_turn().await.expect("a ready runtime");
                lock(&order).push("send");
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!send.is_finished(), "a slice holds the turn");
        release.notify_one();
        tokio::time::timeout(Duration::from_secs(2), send)
            .await
            .expect("the send gets the turn between two slices")
            .expect("the send");
        assert!(!full.is_finished(), "before the full sync ends");
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .unwrap_or_else(|_| panic!("no second slice ran: {:?}", lock(&order)));
        release.notify_one();
        let full = full.await.expect("the full tick");
        assert_eq!(*lock(&order), ["slice", "send", "slice"]);
        let sync = full.sync.expect("the full tick's outcome");
        assert_eq!(sync.bodies_truncated, 0, "every body is in: {sync:?}");
        assert_eq!(sync.saved, 27, "what every slice saved");
        assert_eq!(sync.skipped, 5, "what the store held before the sync");
        assert_eq!(
            full.phases
                .iter()
                .filter(|&&phase| phase == Phase::Body)
                .count(),
            1,
            "one body phase: {:?}",
            full.phases
        );

        // A quick tick runs one slice, whatever it left.
        release.notify_one();
        let quick = runtime.tick(TickKind::Quick).await;
        assert_eq!(quick.sync.expect("an outcome").bodies_truncated, 1);
        assert_eq!(lock(&order).len(), 4, "one more slice");
    }

    /// A stop asked while a send holds the turn between two slices (a cancel,
    /// the daemon's shutdown) ends the full tick as soon as it has the turn
    /// back: no second slice, which would cost a login, a listing and a
    /// drafts reconcile, and the first slice's results are kept.
    #[tokio::test]
    async fn a_stop_asked_between_two_slices_ends_the_tick_without_another() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = TickReport::default();
        let order = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let hooks = sliced_hooks(
            &report,
            vec![(20, 5, 1), (7, 25, 0)],
            &order,
            &entered,
            &release,
        );
        let runtime = Arc::new(
            AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 9), 1, hooks)
                .expect("a free lock")
                .with_report(report),
        );
        let asked = Arc::new(AtomicBool::new(false));
        let stop = {
            let asked = Arc::clone(&asked);
            Stop::new(move |_| asked.load(Ordering::SeqCst))
        };

        let full = tokio::spawn({
            let runtime = Arc::clone(&runtime);
            async move {
                runtime
                    .tick_until(TickKind::Full, None, Some(stop), None)
                    .await
            }
        });
        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .expect("the first slice runs");
        let (holding, let_go) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        let send = tokio::spawn({
            let (runtime, holding, let_go) = (
                Arc::clone(&runtime),
                Arc::clone(&holding),
                Arc::clone(&let_go),
            );
            async move {
                let _turn = runtime.send_turn().await.expect("a ready runtime");
                holding.notify_one();
                let_go.notified().await;
            }
        });
        release.notify_one();
        tokio::time::timeout(Duration::from_secs(2), holding.notified())
            .await
            .expect("the send takes the turn between the slices");
        asked.store(true, Ordering::SeqCst);
        let_go.notify_one();
        send.await.expect("the send");

        let full = tokio::time::timeout(Duration::from_secs(2), full)
            .await
            .unwrap_or_else(|_| panic!("a second slice ran: {:?}", lock(&order)))
            .expect("the full tick");
        assert_eq!(*lock(&order), ["slice"], "one slice ran");
        assert!(full.stopped, "the tick ends stopped: {full:?}");
        assert_eq!(full.sync.expect("the first slice's outcome").saved, 20);
    }

    /// A quick tick with a bound above the usual one (`mp sync -n 150`) is a
    /// user asking for that many messages: it slices as a full tick does,
    /// until no mailbox stopped at the budget.
    #[tokio::test]
    async fn a_quick_tick_above_the_usual_bound_slices_until_complete() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = TickReport::default();
        let order = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let hooks = sliced_hooks(
            &report,
            vec![(20, 5, 1), (7, 25, 0)],
            &order,
            &entered,
            &release,
        );
        let runtime = AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 9), 1, hooks)
            .expect("a free lock")
            .with_report(report);
        let releaser = tokio::spawn({
            let release = Arc::clone(&release);
            async move {
                for _ in 0..8 {
                    release.notify_one();
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        });
        let large = tokio::time::timeout(
            Duration::from_secs(2),
            runtime.tick_until(TickKind::Quick, Some(QUICK_TICK_LIMIT + 50), None, None),
        )
        .await
        .expect("the tick ends");
        releaser.abort();
        assert_eq!(lock(&order).len(), 2, "two slices: {:?}", lock(&order));
        assert_eq!(large.sync.expect("an outcome").bodies_truncated, 0);
    }

    /// A slice that saved nothing ends the full tick even when a mailbox
    /// stopped at the budget: another slice would only meet the same wall.
    #[tokio::test]
    async fn a_full_tick_stops_slicing_once_a_slice_saved_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = TickReport::default();
        let order = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let hooks = sliced_hooks(
            &report,
            vec![(3, 0, 1), (0, 3, 1)],
            &order,
            &entered,
            &release,
        );
        let runtime = AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 9), 1, hooks)
            .expect("a free lock")
            .with_report(report);
        let releaser = tokio::spawn({
            let release = Arc::clone(&release);
            async move {
                for _ in 0..8 {
                    release.notify_one();
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        });
        let full = tokio::time::timeout(Duration::from_secs(2), runtime.tick(TickKind::Full))
            .await
            .expect("the full tick ends");
        releaser.abort();
        assert_eq!(lock(&order).len(), 2, "two slices: {:?}", lock(&order));
        assert_eq!(full.sync.expect("an outcome").bodies_truncated, 1);
    }

    /// A body that fails is reported on the outcome, and the tail still ran.
    #[tokio::test]
    async fn a_failing_body_is_carried_and_the_tail_still_runs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut hooks = quiet_hooks();
        hooks.body = Arc::new(|_ctx| async { Err(anyhow::anyhow!("login refused")) }.boxed());
        let runtime = AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 0), 1, hooks)
            .expect("a free lock");

        let outcome = runtime.tick(TickKind::Full).await;
        assert_eq!(outcome.error.as_deref(), Some("login refused"));
        assert_eq!(outcome.phases.len(), 5);
        assert_eq!(outcome.body_deadline, None, "0 seconds is unbounded");
    }

    /// PERSO-172: a tick whose pass left a backlog says so until a tick drains
    /// it, a failed body owes nothing whatever it reported, and the first
    /// sync's backlog is noted from outside and moves the tick record.
    #[tokio::test]
    async fn a_tick_that_left_a_backlog_owes_the_next_one_until_it_is_drained() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = TickReport::default();
        // What each tick's pass reports: a backlog or none, and whether the
        // body then failed.
        let script = Arc::new(Mutex::new(vec![
            (true, false),
            (true, false),
            (false, false),
            (true, true),
        ]));
        let mut hooks = quiet_hooks();
        hooks.body = {
            let report = report.clone();
            let script = Arc::clone(&script);
            Arc::new(move |_ctx: TickContext| {
                let (backlog, fails) = lock(&script).remove(0);
                *lock(&report.sync) = Some(SyncResult {
                    backlogged: if backlog {
                        vec!["Inbox".to_string()]
                    } else {
                        Vec::new()
                    },
                    ..Default::default()
                });
                async move {
                    if fails {
                        Err(anyhow::anyhow!("throttled"))
                    } else {
                        Ok(())
                    }
                }
                .boxed()
            })
        };
        let runtime = AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 0), 1, hooks)
            .expect("a free lock")
            .with_report(report);

        assert!(!runtime.backlog_owed(), "a fresh runtime owes nothing");
        for owed in [true, true, false, false] {
            runtime.tick(TickKind::Quick).await;
            assert_eq!(runtime.backlog_owed(), owed);
        }

        let before = *runtime.completed_ticks().borrow();
        runtime.note_backlog();
        assert!(runtime.backlog_owed());
        assert!(
            *runtime.completed_ticks().borrow() > before,
            "the first sync ran a body, so the scheduler is woken by it"
        );
    }

    /// A runtime whose lock is held elsewhere refuses the tick and still reads.
    #[tokio::test]
    async fn a_blocked_runtime_refuses_the_tick_and_serves_reads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let holder = EngineLock::try_acquire_at(&dir.path().join("store.lock"), "alpha")
            .expect("the lock file is creatable")
            .expect("a free lock");

        let mut hooks = quiet_hooks();
        hooks.body = Arc::new(|_ctx| async { panic!("a blocked runtime runs no engine") }.boxed());
        let runtime =
            AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 30), 1, hooks)
                .expect("a contended lock is a successful start");

        assert!(matches!(runtime.readiness(), Readiness::Blocked { .. }));
        let outcome = runtime.tick(TickKind::Quick).await;
        assert!(outcome.blocked);
        assert!(outcome.phases.is_empty());
        assert_eq!(outcome.error, None);

        let read = runtime.read_conn().expect("a pooled read connection");
        let one: i64 = read
            .query_row("SELECT 1", [], |row| row.get(0))
            .expect("a blocked runtime still reads");
        assert_eq!(one, 1);
        drop(holder);
    }

    /// A drain outside a tick enters the two drain slots, outbox first, runs no
    /// body, and reports what its mutation drain rolled back.
    #[tokio::test]
    async fn a_drain_enters_its_two_slots_and_reports_its_rollbacks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = TickReport::default();
        let entered = Arc::new(Mutex::new(Vec::new()));
        let record = |entered: &Arc<Mutex<Vec<Phase>>>| -> DrainHook {
            let entered = Arc::clone(entered);
            Arc::new(move |ctx| {
                lock(&entered).push(ctx.phase);
                async { String::new() }.boxed()
            })
        };
        let rolled_back = {
            let entered = Arc::clone(&entered);
            let report = report.clone();
            Arc::new(move |ctx: TickContext| {
                lock(&entered).push(ctx.phase);
                // What the production mutation hook does with a rollback.
                report.failed_mutations.fetch_add(2, Ordering::SeqCst);
                async { "; 2 mutation(s) failed".to_string() }.boxed()
            }) as DrainHook
        };
        let hooks = TickHooks {
            outbox: record(&entered),
            mutations: rolled_back,
            body: Arc::new(|_ctx| async { panic!("a drain runs no sync") }.boxed()),
        };
        let mut runtime =
            AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 0), 1, hooks)
                .expect("a free lock");
        runtime.report = report;

        let outcome = runtime.drain().await;
        assert_eq!(
            outcome,
            DrainOutcome {
                ran: true,
                status: "; 2 mutation(s) failed".to_string(),
                failed_mutations: 2,
                busy: false,
                restored: false,
            }
        );
        assert_eq!(
            *lock(&entered),
            vec![Phase::DrainOutbox, Phase::DrainMutations]
        );
        // The count is the drain's alone: the next one starts from zero.
        assert_eq!(runtime.drain().await.failed_mutations, 2);
    }

    /// The global config accepts any body-fetch deadline and the IMAP clamp
    /// runs later, so the watchdog's threshold must not overflow on one far
    /// above anything a pass waits for: the runtime starts and its turn
    /// stays unwatched for at least the floor.
    #[test]
    fn a_runtime_with_a_huge_body_deadline_starts() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime = AccountRuntime::start_at_with_hooks(
            dir.path(),
            config("alpha", 1_000_000_000_000_000_000),
            1,
            quiet_hooks(),
        )
        .expect("a free lock");
        assert!(runtime.stuck_turn().is_none());
    }

    /// Dropping the runtime frees the lock for the next engine.
    #[test]
    fn dropping_a_runtime_releases_its_engine_lock() {
        let dir = tempfile::tempdir().expect("tempdir");
        let runtime =
            AccountRuntime::start_at_with_hooks(dir.path(), config("alpha", 30), 1, quiet_hooks())
                .expect("a free lock");
        let path = dir.path().join("store.lock");
        assert!(EngineLock::try_acquire_at(&path, "alpha")
            .expect("readable")
            .is_none());
        // This process is the account's engine while the runtime lives, so a
        // guarded *pass* here takes a turn at the process's own gate rather
        // than a second description of the same file (P5-U8), and one at a
        // time.
        let turn = EngineLock::take_turn_at(&path, "alpha")
            .expect("readable")
            .expect("the engine's own pass gets a turn");
        assert!(EngineLock::take_turn_at(&path, "alpha")
            .expect("readable")
            .is_none());
        drop(turn);
        drop(runtime);
        assert!(EngineLock::try_acquire_at(&path, "alpha")
            .expect("readable")
            .is_some());
    }

    /// PERSO-234: the correspondents a tick's pass inserted are in the contact
    /// index once the tick returns, without a rebuild, and the index is the one
    /// a rebuild of the store would produce.
    ///
    /// The tick is how a running daemon syncs (the scheduler, the watcher, a
    /// `mp sync` routed to the runtime), and it used to drop the pass's
    /// observations: only the guarded pass and the first sync merged them, so
    /// a meeting accept from someone the user had never written to stayed
    /// unsearchable until `mp contacts rebuild`. The body ingests through the
    /// real ingest API and records what the engine records, an observation
    /// in the report's sink for every row it inserted; the second tick
    /// ingests the same two messages again, inserts nothing, and must not
    /// count them twice.
    async fn a_tick_indexes_what_it_inserted(body_fails: bool) {
        use crate::contacts::hooks::fixture::{email, ingest, meeting_reply_and_own_forward};
        use crate::contacts::{build_index_for_account, load_cache, save_cache, search};
        use crate::sync::FreshObservation;
        use crate::types::MailboxRole;

        let _data = crate::config::test_env::TestDataDir::new();
        let mut cfg = config("alpha", 0);
        cfg.default_from = "Sylvain Hellin <me@example.com>".into();
        let dir = crate::config::account_dir(&cfg.name);
        crate::config::create_private_dir_all(&dir).expect("the account directory");
        let zoe = email(
            "Zoe <zoe@example.com>",
            &cfg.default_from,
            None,
            "Seed",
            "Fri, 02 Jan 2026 09:00:00 +0000",
            "<seed@example.com>",
        );
        ingest(&cfg, "inbox", 1, &zoe);
        save_cache(&dir, &build_index_for_account(&cfg).expect("rebuilt")).expect("cached");

        let report = TickReport::default();
        let mut hooks = quiet_hooks();
        hooks.body = {
            let report = report.clone();
            let cfg = cfg.clone();
            Arc::new(move |_ctx: TickContext| {
                let result = SyncResult {
                    fresh_observations: report.observations.clone(),
                    ..SyncResult::default()
                };
                for (uid, (mailbox, message)) in (10..).zip(meeting_reply_and_own_forward(&cfg)) {
                    let outcome = ingest(&cfg, mailbox, uid, &message);
                    if outcome.inserted {
                        result
                            .fresh_observations
                            .push(FreshObservation::of(&MailboxRole::from(mailbox), &message));
                    }
                }
                // A failed pass never hands its result over: the rows it
                // committed reach the runtime through the sink alone.
                if body_fails {
                    return async { Err(anyhow::anyhow!("cut off at its ceiling")) }.boxed();
                }
                *lock(&report.sync) = Some(result);
                async { Ok(()) }.boxed()
            })
        };
        let runtime = AccountRuntime::start_at_with_hooks(&dir, cfg.clone(), 1, hooks)
            .expect("a free lock")
            .with_report(report);

        let facts = |index: &crate::contacts::ContactIndex| {
            let mut facts: Vec<_> = index
                .contacts
                .values()
                .map(|c| {
                    let seen = (c.first_seen.clone(), c.last_seen.clone());
                    (
                        c.address.clone(),
                        c.tier_tuple(),
                        c.display_name.clone(),
                        seen,
                    )
                })
                .collect();
            facts.sort();
            facts
        };
        for tick in 1..=2 {
            let outcome = runtime.tick(TickKind::Quick).await;
            assert_eq!(outcome.error.is_some(), body_fails, "tick {tick}");
            let cached = load_cache(&dir).expect("readable").expect("cached");
            assert_eq!(
                outcome.contacts,
                (tick == 1).then_some(cached.contacts.len()),
                "tick {tick}: only a tick that wrote the index announces it"
            );
            let hits = search(&cached, "hochmuth", 20);
            assert_eq!(hits.len(), 1, "tick {tick}: searchable without a rebuild");
            assert_eq!(
                hits[0].contact.address,
                "markus.hochmuth@obermeyer-group.com"
            );
            assert_eq!(hits[0].contact.tier_tuple(), (1, 0, 1), "tick {tick}");
            let rebuilt = build_index_for_account(&cfg).expect("rebuilt");
            assert_eq!(facts(&cached), facts(&rebuilt), "tick {tick}");
        }
    }

    #[tokio::test]
    async fn a_tick_indexes_the_correspondents_its_pass_inserted() {
        a_tick_indexes_what_it_inserted(false).await;
    }

    /// A pass that fails after committing rows (a quick Graph pass cut off at
    /// its ceiling, a cursor write that fails after an earlier mailbox) hands
    /// no result over, and the next pass resumes past those rows, so they are
    /// never inserted again: their correspondents must reach the index from
    /// the failed tick or never.
    #[tokio::test]
    async fn a_tick_whose_body_fails_still_indexes_what_it_inserted() {
        a_tick_indexes_what_it_inserted(true).await;
    }
}
