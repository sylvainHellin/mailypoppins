//! The canonical state, its revisions, and the bootstrap that hands it over
//! (P3a-U4).
//!
//! One [`CanonicalState`] per daemon process holds everything a client mirrors,
//! and every change to it takes the next [`Revision`]. A connection reaches it
//! twice: [`CanonicalState::subscribe`] creates its event queue, and
//! [`CanonicalState::bootstrap`] attaches that queue to the fan-out and
//! captures a [`Snapshot`] in one serialized operation.
//!
//! # The two rules, from `.agents/plans/daemon-bootstrap.md`
//!
//! **Register the subscriber before capturing the snapshot.** Every change
//! committed from the attachment onwards is then already queued, which is
//! exactly what a register-last implementation loses between the capture and the
//! start of queuing.
//!
//! **The client initialises its watermark to the captured revision and silently
//! drops every event at or below it.** That is what makes register-first safe:
//! an event for a change the snapshot already carries arrives, is recognised as
//! redundant, and is dropped rather than applied twice.
//!
//! # The reentrant gate
//!
//! The serialized section cannot be a plain `Mutex`. Anything the state calls
//! while holding it - a race hook in a test, a metric, a log sink that reads
//! state - can commit a change from the *same* thread, and a non-reentrant lock
//! held across that call deadlocks on itself. [`Gate`] therefore records the
//! thread that holds it: a reentrant entry proceeds, another thread blocks.
//! Blocked threads are let in by ticket, in the order they arrived, so a
//! thread committing in a loop cannot keep re-entering ahead of a waiter.

pub mod events;
pub mod revision;
pub mod snapshot;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::ThreadId;
use std::time::Duration;

use tokio::sync::Notify;

use mp_protocol::state::{SyncHealth, SyncHealthState};

pub use revision::{ConnectionId, InstanceId, Revision};
pub use snapshot::{
    config_seeds, seed_of, seed_with, seeds_from_config, AccountSeed, AccountState, Change,
    MailboxSeed, Snapshot,
};

use snapshot::{AccountView, DraftView, MailboxView, OutboxView};

use super::dispatch::ClientKind;

/// Test-only hook: milliseconds after the **first** `state.bootstrap` at which
/// every configured account flips to `ready`, one committed change each, in
/// `config.toml` order.
///
/// Phase 3a starts no account runtimes, so nothing would otherwise ever report
/// readiness and the "converges by event with no second bootstrap" case would be
/// untestable. The countdown starts at the bootstrap rather than at startup, so
/// a client that bootstraps cannot lose the race and no test has to sleep to win
/// it. A daemon with the hook set still starts no runtimes, although every other
/// daemon does: a runtime's own report (`blocked`, in a sandbox with no store)
/// and the health check it refreshes would otherwise land before or after the
/// hook's `ready` by the wall clock, and the hook's promise would not hold. On the [`FAIL_START_ENV`](crate::daemon::lifecycle::FAIL_START_ENV)
/// precedent: no flag exposes it and `mp --help` never moves.
pub const FAKE_READY_ENV: &str = "MAILYPOPPINS_DAEMON_FAKE_READY_AFTER_MS";

/// The delay [`FAKE_READY_ENV`] asks for, or `None` when it is unset or is not
/// a number.
pub fn fake_ready_delay() -> Option<Duration> {
    std::env::var(FAKE_READY_ENV)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(Duration::from_millis)
}

/// Test-only hook: a directory in which an operation that reaches its commit
/// point announces itself and waits for its cancellation before it decides.
///
/// `contact.rebuild` (before the contacts cache write), `calendar.rsvp` and
/// `send.invite` (before the SMTP submission) each pass through
/// [`commit_point`] there, and `sync.quick` and `sync.full` pass through
/// [`commit_point_blocking`] at their second mailbox boundary, the first one
/// with an ingested mailbox behind it (PERSO-127), recording
/// `<dir>/<method>.returned` once the worker has returned; nothing else would
/// let a test put an
/// `operation.cancel` between the work that prepares a write and the write
/// itself: on the fake servers both sides take milliseconds. With the hook
/// set, the worker creates `<dir>/<method>.held`, waits until its token is shut,
/// the test creates `<dir>/<method>.release` (which lets a test order a second
/// operation's plan before the first one's write without cancelling it), or
/// [`COMMIT_HOLD_LIMIT`] has passed, and records its verdict as
/// `<dir>/<method>.dropped` or `<dir>/<method>.committed` before it acts on
/// it, so a test reads the decision instead of sleeping to guess it. On the
/// [`FAKE_READY_ENV`] precedent: no flag exposes it, `mp --help` never moves,
/// and an unset or empty value is no hook at all.
pub const FAKE_COMMIT_HOLD_ENV: &str = "MAILYPOPPINS_DAEMON_FAKE_COMMIT_HOLD";

/// How long [`FAKE_COMMIT_HOLD_ENV`] holds a worker that is never cancelled,
/// so a test that forgot to cancel fails on its assertion rather than hanging.
pub const COMMIT_HOLD_LIMIT: Duration = Duration::from_secs(10);

/// The directory [`FAKE_COMMIT_HOLD_ENV`] names, or `None` when it is unset or
/// empty.
pub fn fake_commit_hold_dir() -> Option<std::path::PathBuf> {
    let raw = std::env::var_os(FAKE_COMMIT_HOLD_ENV)?;
    (!raw.is_empty()).then(|| std::path::PathBuf::from(raw))
}

/// Whether the operation `method` runs on may still commit: `false` once its
/// token is shut, and the worker then drops what it prepared and returns
/// without a result, because the registry has already settled it `cancelled`.
///
/// Every operation whose commit point is a write a cancel must prevent asks
/// here immediately before that write, with nothing awaited between the
/// answer and the write, so the hook in [`FAKE_COMMIT_HOLD_ENV`] observes the
/// same check production makes.
pub async fn commit_point(method: &str, token: &crate::daemon::dispatch::CancelToken) -> bool {
    let Some(dir) = fake_commit_hold_dir() else {
        return !token.is_cancelled();
    };
    commit_hold_marker(method, "held");
    let released = dir.join(format!("{method}.release"));
    let _ = tokio::time::timeout(COMMIT_HOLD_LIMIT, async {
        tokio::select! {
            () = token.cancelled() => {}
            () = async {
                while !released.exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            } => {}
        }
    })
    .await;
    let proceed = !token.is_cancelled();
    commit_hold_marker(method, if proceed { "committed" } else { "dropped" });
    proceed
}

/// [`commit_point`] for a worker that cannot await it: a sync pass runs on a
/// thread of its own and asks its [`crate::sync::Stop`] from there
/// (PERSO-127).
///
/// While the hook holds it, it blocks the calling thread, polling the token
/// and the release file, so it is only ever called from such a thread and
/// never from a tokio worker. Without the hook it is the bare token check.
pub fn commit_point_blocking(method: &str, token: &crate::daemon::dispatch::CancelToken) -> bool {
    let Some(dir) = fake_commit_hold_dir() else {
        return !token.is_cancelled();
    };
    commit_hold_marker(method, "held");
    let released = dir.join(format!("{method}.release"));
    let started = std::time::Instant::now();
    while !token.is_cancelled() && !released.exists() && started.elapsed() < COMMIT_HOLD_LIMIT {
        std::thread::sleep(Duration::from_millis(5));
    }
    let proceed = !token.is_cancelled();
    commit_hold_marker(method, if proceed { "committed" } else { "dropped" });
    proceed
}

/// Record `<dir>/<method>.<suffix>` when [`FAKE_COMMIT_HOLD_ENV`] is armed,
/// and do nothing otherwise.
pub fn commit_hold_marker(method: &str, suffix: &str) {
    let Some(dir) = fake_commit_hold_dir() else {
        return;
    };
    let path = dir.join(format!("{method}.{suffix}"));
    if let Err(e) = std::fs::write(&path, b"") {
        log::warn!("[daemon] commit hold marker {}: {e}", path.display());
    }
}

/// The four points inside the serialized section of [`CanonicalState::bootstrap`]
/// where another connection's change can land.
///
/// The fifth boundary of the recorded observation table, "after the response
/// frame was written", is outside `bootstrap` by construction and needs no hook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boundary {
    /// Before this connection's queue is attached to the fan-out.
    BeforeRegister,
    /// Attached, before the snapshot is captured.
    AfterRegister,
    /// Captured. The boundary a register-last implementation loses.
    AfterCapture,
    /// Queuing is running and the response is not assembled yet. Attaching
    /// *is* starting to queue here, so nothing happens between this boundary
    /// and [`Boundary::AfterCapture`]; both are kept because the recorded table
    /// names both, and a later design that buffers elsewhere would separate
    /// them again.
    AfterQueueStart,
}

/// A callback the state invokes at every [`Boundary`], for tests that force a
/// race deterministically instead of racing threads. It may commit changes, on
/// the bootstrapping thread, which is what the reentrant gate exists for.
pub type RaceHook = Arc<dyn Fn(Boundary, &CanonicalState) + Send + Sync>;

// ---------------------------------------------------------------------------
// The subscriber's end of the fan-out
// ---------------------------------------------------------------------------

/// One connection's queue of committed changes, in revision order.
///
/// Unbounded here and a hand-off rather than a backlog: the connection task
/// drains it eagerly into its [`Outbound`](events::Outbound), which is the one
/// buffer a stalled client can grow and the one the two caps bound.
#[derive(Clone, Debug)]
pub struct EventQueue {
    events: Arc<Mutex<VecDeque<(Revision, Change)>>>,
    lifecycle: Arc<Mutex<VecDeque<(Revision, events::Event)>>>,
    ready: Arc<Notify>,
    /// What the connection task last recorded of its outbound queue, which
    /// `daemon.status` reports ([`CanonicalState::connection_queues`]).
    depth: Arc<Mutex<QueueDepth>>,
    /// The RAII half of the subscription: the endpoint stays in the fan-out
    /// until the last handle of this queue drops. Never read, which is the
    /// point of an owner.
    _subscription: Arc<Subscription>,
}

/// One connection's outbound queue as its task last saw it (PERSO-221).
///
/// The [`Outbound`](events::Outbound) lives in the connection task and is
/// nobody else's to read, so the task copies these three numbers here as it
/// pushes and pops, and `daemon.status` reads the copy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueDepth {
    /// Events queued and not yet written.
    pub events: usize,
    /// What they weigh.
    pub bytes: usize,
    /// Whether the queue overflowed and waits for a bootstrap.
    pub overflowed: bool,
}

impl EventQueue {
    /// Every queued change, oldest first, leaving the queue empty.
    ///
    /// The connection loop takes [`EventQueue::drain_all`]; this and
    /// [`EventQueue::drain_lifecycle`] are the in-process contract's window
    /// onto the two queues, because a bootstrap reconstruction reduces the
    /// [`Change`]s themselves, which the wire projection no longer carries
    /// whole (an `Invalidate` names a resource and drops its counts).
    pub fn drain(&mut self) -> Vec<(Revision, Change)> {
        lock(&self.events).drain(..).collect()
    }

    /// Every queued lifecycle event, oldest first, leaving that queue empty.
    ///
    /// A second queue rather than a second [`Change`] variant: a lifecycle
    /// event is about the daemon and not about the state, it reduces to
    /// nothing, and no snapshot carries it. [`EventQueue::drain_all`] is what
    /// the connection loop takes; this is the half of it the contract pins.
    pub fn drain_lifecycle(&mut self) -> Vec<(Revision, events::Event)> {
        lock(&self.lifecycle).drain(..).collect()
    }

    /// Everything this connection is owed, as [`events::Event`]s, oldest
    /// first, leaving both queues empty.
    ///
    /// Both locks are taken before either queue is emptied, and that is the
    /// whole point of the method. Draining the two queues under two separate
    /// acquisitions lets a change committed between them (revision N) be
    /// handed over *after* a lifecycle event that was published later (N+1):
    /// the client's `StateTracker` then sees N below its watermark and drops
    /// it as a duplicate, losing a change no snapshot will bring back.
    ///
    /// The lock order is events then lifecycle, and nothing takes them the
    /// other way round: [`CanonicalState::apply`] takes the events lock and
    /// [`CanonicalState::publish`] the lifecycle one, each one at a time and
    /// each behind the gate.
    pub fn drain_all(&mut self) -> Vec<(Revision, events::Event)> {
        let mut events = lock(&self.events);
        let mut lifecycle = lock(&self.lifecycle);
        let mut items: Vec<(Revision, events::Event)> = events
            .drain(..)
            .map(|(revision, change)| (revision, events::Event::from_change(&change)))
            .chain(lifecycle.drain(..))
            .collect();
        items.sort_by_key(|(revision, _)| *revision);
        items
    }

    /// Record what this connection's outbound queue holds now, for
    /// `daemon.status`.
    pub fn record_depth(&self, depth: QueueDepth) {
        *lock(&self.depth) = depth;
    }

    /// Resolve once the queue holds something, immediately if it already does.
    ///
    /// The async companion the socket writer selects on; the in-process
    /// contract drains directly and never needs it. Registered before the
    /// check, so a push racing this call wakes it instead of being missed
    /// between the two.
    pub async fn ready(&self) {
        loop {
            let waiting = self.ready.notified();
            if !lock(&self.events).is_empty() || !lock(&self.lifecycle).is_empty() {
                return;
            }
            waiting.await;
        }
    }
}

/// The state's end of one connection's queue.
///
/// Named for the endpoint rather than for the subscriber, because
/// [`events::Subscriber`] is the *limits* a connection's outbound queue is held
/// to and the two would otherwise read as one thing.
#[derive(Debug)]
struct Endpoint {
    events: Arc<Mutex<VecDeque<(Revision, Change)>>>,
    lifecycle: Arc<Mutex<VecDeque<(Revision, events::Event)>>>,
    ready: Arc<Notify>,
    /// The connection task's record of its outbound queue.
    depth: Arc<Mutex<QueueDepth>>,
    /// False between `subscribe` and `bootstrap`: the endpoint exists, but the
    /// fan-out does not write to it yet.
    attached: bool,
    /// The kind of client on the connection, once its `initialize` settled
    /// it: what elects the reminders' presenter ([`CanonicalState::presenter`]).
    kind: Option<ClientKind>,
    /// The order of the connection's latest `bootstrap` among every
    /// connection's, `0` before its first: the most recent one of a kind is
    /// the presenter.
    bootstrapped: u64,
}

/// One connection's place in the fan-out, owned by its [`EventQueue`].
///
/// Dropping the last handle of that queue removes the endpoint, so a
/// connection that ends any way at all - a clean close, a framing error, a
/// panic in its task - stops accumulating events without anyone remembering to
/// say so. [`Weak`] rather than [`Arc`]: a state that is already gone has no
/// map to clean up, and the queue must not keep the whole state alive.
#[derive(Debug)]
struct Subscription {
    conn: ConnectionId,
    inner: Weak<Mutex<Inner>>,
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            lock(&inner).subscribers.remove(&self.conn);
        }
    }
}

// ---------------------------------------------------------------------------
// The state
// ---------------------------------------------------------------------------

/// Everything the daemon holds and every client mirrors.
pub struct CanonicalState {
    instance: InstanceId,
    gate: Gate,
    /// Behind an [`Arc`] so a subscription guard can hold a [`Weak`] to it and
    /// unregister its endpoint when the connection's queue drops.
    inner: Arc<Mutex<Inner>>,
    hook: Mutex<Option<RaceHook>>,
    operations: Mutex<Option<Arc<crate::daemon::operations::OperationRegistry>>>,
    holds: Mutex<Option<Arc<crate::daemon::hold::HoldScheduler>>>,
    diagnostics: Mutex<Option<Arc<crate::daemon::diagnostics::Diagnostics>>>,
    /// The reminder task, woken by every `calendar.changed` this state
    /// publishes (PERSO-255).
    reminders: Mutex<Option<Arc<crate::daemon::reminders::Reminders>>>,
    /// When each account's last tick finished and its error, `None` for a
    /// clean one. Not part of the state a change reduces into, for the reason
    /// [`CanonicalState::last_sync`] gives; the snapshot projects the outcome
    /// into `sync_health` at capture.
    last_sync: Mutex<BTreeMap<String, LastSync>>,
    /// The `list.patch` publisher of each account (D3b), started by its
    /// first job.
    list_patches: crate::daemon::list_patch::Publishers,
}

/// One account's entry in the `last_sync` ledger: when its last tick finished,
/// that tick's error, `None` for a clean one, and the messages the sync has
/// given up on as the last tick that ran left them (PERSO-334), which a failed
/// tick leaves alone.
#[derive(Debug, Clone)]
struct LastSync {
    at: chrono::DateTime<chrono::Local>,
    error: Option<String>,
    given_up: Vec<mp_protocol::events::GivenUpMessage>,
}

#[derive(Debug)]
struct Inner {
    revision: u64,
    accounts: Vec<AccountView>,
    mailboxes: BTreeMap<String, Vec<MailboxView>>,
    drafts: BTreeMap<String, Vec<DraftView>>,
    outbox: BTreeMap<String, OutboxView>,
    subscribers: BTreeMap<ConnectionId, Endpoint>,
    /// How many bootstraps attached a connection, which orders them for
    /// [`CanonicalState::presenter`].
    bootstraps: u64,
}

impl CanonicalState {
    /// A state seeded from the configured accounts, at [`Revision`] 1.
    ///
    /// One, not zero: the protocol reserves `0` as the client's pre-bootstrap
    /// sentinel, so no bootstrap may ever report it.
    pub fn new(instance_id: InstanceId, accounts: Vec<AccountSeed>) -> Self {
        let mut inner = Inner {
            revision: 1,
            accounts: Vec::new(),
            mailboxes: BTreeMap::new(),
            drafts: BTreeMap::new(),
            outbox: BTreeMap::new(),
            subscribers: BTreeMap::new(),
            bootstraps: 0,
        };
        for seed in accounts {
            inner.mailboxes.insert(
                seed.name.clone(),
                seed.mailboxes
                    .into_iter()
                    .map(|seed| MailboxView {
                        seed,
                        total: 0,
                        unread: 0,
                        badge: 0,
                    })
                    .collect(),
            );
            inner.drafts.insert(seed.name.clone(), Vec::new());
            inner
                .outbox
                .insert(seed.name.clone(), OutboxView::default());
            inner.accounts.push(AccountView {
                name: seed.name,
                state: AccountState::Opening,
            });
        }
        CanonicalState {
            instance: instance_id,
            gate: Gate::default(),
            inner: Arc::new(Mutex::new(inner)),
            hook: Mutex::new(None),
            operations: Mutex::new(None),
            holds: Mutex::new(None),
            diagnostics: Mutex::new(None),
            reminders: Mutex::new(None),
            last_sync: Mutex::new(BTreeMap::new()),
            list_patches: crate::daemon::list_patch::Publishers::default(),
        }
    }

    /// The `list.patch` publishers of the accounts.
    pub(crate) fn list_patches(&self) -> &crate::daemon::list_patch::Publishers {
        &self.list_patches
    }

    /// Point the snapshot's `operations` array at the daemon's registry.
    ///
    /// Not a constructor parameter: the registry is the daemon's, not the
    /// state's, and every in-process caller of [`CanonicalState::new`] builds a
    /// state that has none.
    pub fn attach_operations(&self, registry: Arc<crate::daemon::operations::OperationRegistry>) {
        *lock(&self.operations) = Some(registry);
    }

    /// Point the snapshot's `holds` array at the daemon's hold scheduler
    /// (P6-U4).
    ///
    /// The second projection of something that is not canonical state, for the
    /// reason the first one is: a client that connects while an undo-send
    /// window is running has to be able to render the countdown and press `u`,
    /// and the only other way to learn about it is a `send.hold_status` it has
    /// no reason to make.
    pub fn attach_holds(&self, scheduler: Arc<crate::daemon::hold::HoldScheduler>) {
        *lock(&self.holds) = Some(scheduler);
    }

    /// Point the snapshot's `diagnostics` array at the daemon's health checks
    /// (P6-U8).
    ///
    /// The third projection of something that is not canonical state, and the
    /// reason is the same as the first two: a window that opens its activity
    /// overlay a second after starting has to find the daemon's current
    /// complaints in it, and the events that announce a flip only ever carry
    /// the flips that happened after this client connected.
    pub fn attach_diagnostics(&self, diagnostics: Arc<crate::daemon::diagnostics::Diagnostics>) {
        *lock(&self.diagnostics) = Some(diagnostics);
    }

    /// Wake the reminder task at every `calendar.changed` (PERSO-255): a
    /// change to the calendar cache is what moves a reminder's due minute,
    /// and every writer of the cache already announces it here.
    pub fn attach_reminders(&self, reminders: Arc<crate::daemon::reminders::Reminders>) {
        *lock(&self.reminders) = Some(reminders);
    }

    /// When `account`'s last tick finished and how it went, `None` until one
    /// has (P6-U8).
    ///
    /// Beside the state rather than in it: a `sync.completed` is a command
    /// outcome, no snapshot carries the tick itself, and a client that
    /// bootstraps between two ticks learns about neither. The one fact a
    /// health report and a bootstrap's `sync_health` need is kept here, where
    /// the change already passes through, and read out as a projection
    /// rather than reduced into the state a revision describes.
    pub fn last_sync(
        &self,
        account: &str,
    ) -> Option<(chrono::DateTime<chrono::Local>, &'static str)> {
        lock(&self.last_sync)
            .get(account)
            .map(|last| (last.at, if last.error.is_some() { "failed" } else { "ok" }))
    }

    /// The `(total, unread)` counts the state holds for one mailbox, `None`
    /// for a mailbox it does not have (#0133).
    ///
    /// What a publisher compares a fresh store count against, so it commits a
    /// `MailboxCounts` only for a mailbox whose counts actually moved, and
    /// compares against what every client was last told rather than against a
    /// private memory another publisher could have overtaken.
    pub fn mailbox_counts(&self, account: &str, mailbox: &str) -> Option<(u64, u64)> {
        lock(&self.inner)
            .mailboxes
            .get(account)?
            .iter()
            .find(|view| view.seed.slug == mailbox)
            .map(|view| (view.total, view.unread))
    }

    /// The store keys of the mailboxes the state lists for one account, in
    /// sidebar order; empty for an account it does not list. What the
    /// `list.patch` publisher resets when it cannot read the store that
    /// would name them (D3i).
    pub fn mailbox_slugs(&self, account: &str) -> Vec<String> {
        lock(&self.inner)
            .mailboxes
            .get(account)
            .map(|views| views.iter().map(|view| view.seed.slug.clone()).collect())
            .unwrap_or_default()
    }

    /// The `(queued, failed)` outbox counts the state holds for one account,
    /// `None` for an account it does not list: what a publisher compares the
    /// store's counts against, as [`CanonicalState::mailbox_counts`] is for
    /// a mailbox (PERSO-330).
    pub fn outbox_counts(&self, account: &str) -> Option<(u64, u64)> {
        lock(&self.inner)
            .outbox
            .get(account)
            .map(|view| (view.queued, view.failed))
    }

    /// The daemon process this state belongs to.
    pub fn instance_id(&self) -> InstanceId {
        self.instance.clone()
    }

    /// The last revision committed.
    pub fn revision(&self) -> Revision {
        Revision(lock(&self.inner).revision)
    }

    /// Every account, in the order they were seeded, which is `config.toml`'s.
    pub fn account_names(&self) -> Vec<String> {
        lock(&self.inner)
            .accounts
            .iter()
            .map(|account| account.name.clone())
            .collect()
    }

    /// Commit one change and return the revision it committed at.
    ///
    /// Serialized against every other commit and against the capture, so a
    /// snapshot never shows half of a change.
    ///
    /// A `Change::SyncCompleted` notes its verdict in the `last_sync` ledger
    /// only for an account the state still has: a first pass with no runtime,
    /// or a tick that outlasted the retire bound, can finish after the reload
    /// that removed its account, and its entry would otherwise outlive the
    /// account [`CanonicalState::reseed`] dropped it with (PERSO-220). The
    /// gate keeps a reseed out between the check and the insert, so the two
    /// locks are taken one after the other rather than nested.
    pub fn apply(&self, change: Change) -> Revision {
        let _gate = self.gate.enter();
        if let Change::SyncCompleted(outcome) = &change {
            let configured = lock(&self.inner)
                .accounts
                .iter()
                .any(|view| view.name == outcome.account);
            if configured {
                let mut ledger = lock(&self.last_sync);
                let given_up = match (&outcome.error, ledger.get(&outcome.account)) {
                    (None, _) => outcome.given_up.clone(),
                    (Some(_), Some(last)) => last.given_up.clone(),
                    (Some(_), None) => Vec::new(),
                };
                ledger.insert(
                    outcome.account.clone(),
                    LastSync {
                        at: chrono::Local::now(),
                        error: outcome.error.clone(),
                        given_up,
                    },
                );
            }
        }
        let mut inner = lock(&self.inner);
        inner.revision += 1;
        let revision = Revision(inner.revision);
        inner.reduce(&change);
        for subscriber in inner.subscribers.values().filter(|s| s.attached) {
            lock(&subscriber.events).push_back((revision, change.clone()));
            subscriber.ready.notify_waiters();
        }
        revision
    }

    /// Stamp one lifecycle event with the next revision and queue it for every
    /// bootstrapped connection.
    ///
    /// The revision comes from the same counter and the same gate a committed
    /// change takes one from, so an operation event and a state change are
    /// comparable on one client's watermark. Nothing is reduced: a lifecycle
    /// event is about the daemon rather than about the state, and no snapshot
    /// brings it back.
    ///
    /// The one door an [`events::Event`] built outside
    /// [`events::Event::from_change`] enters by, so a debug build checks its
    /// kind against the protocol's `DOMAIN_KINDS` here; the changes
    /// [`CanonicalState::apply`] commits are checked once per variant by a
    /// unit test in `events.rs`.
    pub fn publish(&self, event: events::Event) -> Revision {
        debug_assert!(
            event.kind_is_classified(),
            "mp_protocol::events::DOMAIN_KINDS classifies {} the other way",
            event.kind()
        );
        let calendar_moved = event.kind() == mp_protocol::events::KIND_CALENDAR_CHANGED;
        let revision = {
            let _gate = self.gate.enter();
            let mut inner = lock(&self.inner);
            inner.revision += 1;
            let revision = Revision(inner.revision);
            for subscriber in inner.subscribers.values().filter(|s| s.attached) {
                lock(&subscriber.lifecycle).push_back((revision, event.clone()));
                subscriber.ready.notify_waiters();
            }
            revision
        };
        if calendar_moved {
            if let Some(reminders) = lock(&self.reminders).as_ref() {
                reminders.poke();
            }
        }
        revision
    }

    /// Replace the set of accounts the state holds, keeping what is known
    /// about the ones that stay (P3b-U8).
    ///
    /// A configuration swap adds and removes accounts, and a change naming an
    /// account the state does not have is dropped by [`Inner::reduce`]: an
    /// added account must therefore exist here before its runtime reports
    /// readiness, and a removed one must be gone before the swap is over. It
    /// commits nothing and takes no revision, because it is not a change a
    /// client applies: the `state.remove` of a departed account and the
    /// `account.state_changed` of a new one are published around it, and
    /// `config.changed` closes the swap.
    ///
    /// A removed account's entry in the `last_sync` ledger goes with it, so an
    /// account added back later reports no pass until it has made one
    /// (PERSO-220).
    pub fn reseed(&self, accounts: Vec<AccountSeed>) {
        let _gate = self.gate.enter();
        let names: Vec<String> = accounts.iter().map(|seed| seed.name.clone()).collect();
        lock(&self.last_sync).retain(|name, _| names.contains(name));
        let mut inner = lock(&self.inner);
        inner.accounts.retain(|view| names.contains(&view.name));
        inner.mailboxes.retain(|name, _| names.contains(name));
        inner.drafts.retain(|name, _| names.contains(name));
        inner.outbox.retain(|name, _| names.contains(name));
        for seed in accounts {
            let kept = inner.accounts.iter().any(|view| view.name == seed.name);
            // An account that stayed keeps its state and its counts, but not
            // its mailboxes: a reload that changed this account's mailbox
            // mapping must show the new sidebar, so the seeds are always the
            // new ones and only the counts are carried across, per slug. A
            // swap that touched another account leaves this one's numbers
            // alone because every slug survives.
            let previous = inner.mailboxes.remove(&seed.name).unwrap_or_default();
            let mailboxes = carry_counts(&previous, seed.mailboxes);
            inner.mailboxes.insert(seed.name.clone(), mailboxes);
            if kept {
                continue;
            }
            inner.drafts.insert(seed.name.clone(), Vec::new());
            inner
                .outbox
                .insert(seed.name.clone(), OutboxView::default());
            inner.accounts.push(AccountView {
                name: seed.name,
                state: AccountState::Opening,
            });
        }
        // The order a client reads is the order `config.toml` writes.
        inner
            .accounts
            .sort_by_key(|view| names.iter().position(|name| name == &view.name));
    }

    /// Replace one account's mailbox hierarchy, carrying the counts of every
    /// slug that stays (#0141).
    ///
    /// What a tick that listed a new or a vanished server folder calls before
    /// it publishes: a count change naming a mailbox the state does not hold
    /// would describe a row no client can find. Answers the slugs it added or
    /// whose row changed (a label, a policy) and the ones it dropped, which the
    /// caller announces; an account the state does not hold is left alone.
    pub fn reseed_account(&self, seed: AccountSeed) -> (Vec<String>, Vec<String>) {
        let _gate = self.gate.enter();
        let mut inner = lock(&self.inner);
        let Some(previous) = inner.mailboxes.get(&seed.name) else {
            return (Vec::new(), Vec::new());
        };
        let unchanged = previous.len() == seed.mailboxes.len()
            && previous
                .iter()
                .zip(&seed.mailboxes)
                .all(|(view, fresh)| view.seed == *fresh);
        if unchanged {
            return (Vec::new(), Vec::new());
        }
        let touched: Vec<String> = seed
            .mailboxes
            .iter()
            .filter(|fresh| !previous.iter().any(|view| view.seed == **fresh))
            .map(|fresh| fresh.slug.clone())
            .collect();
        let removed: Vec<String> = previous
            .iter()
            .filter(|view| {
                !seed
                    .mailboxes
                    .iter()
                    .any(|fresh| fresh.slug == view.seed.slug)
            })
            .map(|view| view.seed.slug.clone())
            .collect();
        let mailboxes = carry_counts(previous, seed.mailboxes);
        inner.mailboxes.insert(seed.name, mailboxes);
        (touched, removed)
    }

    /// Create this connection's queue endpoint, which nothing writes to until
    /// [`CanonicalState::bootstrap`] attaches it.
    ///
    /// The returned queue *owns* the subscription: dropping it (or its last
    /// clone) removes the endpoint again, so no caller has to pair this with an
    /// unsubscribe and no teardown path can forget to.
    pub fn subscribe(&self, conn: ConnectionId) -> EventQueue {
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let lifecycle = Arc::new(Mutex::new(VecDeque::new()));
        let ready = Arc::new(Notify::new());
        let depth = Arc::new(Mutex::new(QueueDepth::default()));
        lock(&self.inner).subscribers.insert(
            conn,
            Endpoint {
                events: Arc::clone(&events),
                lifecycle: Arc::clone(&lifecycle),
                ready: Arc::clone(&ready),
                depth: Arc::clone(&depth),
                attached: false,
                kind: None,
                bootstrapped: 0,
            },
        );
        EventQueue {
            events,
            lifecycle,
            ready,
            depth,
            _subscription: Arc::new(Subscription {
                conn,
                inner: Arc::downgrade(&self.inner),
            }),
        }
    }

    /// Record the kind of client on `conn`, which its `initialize` settled.
    /// A connection that never subscribed has no endpoint and records nothing.
    pub fn set_client_kind(&self, conn: ConnectionId, kind: ClientKind) {
        if let Some(subscriber) = lock(&self.inner).subscribers.get_mut(&conn) {
            subscriber.kind = Some(kind);
        }
    }

    /// The one connection that raises a reminder's system notification
    /// (PERSO-255), with its kind's wire name: the most recently bootstrapped
    /// desktop app, else the most recently bootstrapped TUI, else none. Every
    /// client shows the reminder in its own window; only the presenter
    /// notifies, so two TUIs, or a desktop app and a TUI, open together raise
    /// one notification.
    pub fn presenter(&self) -> Option<(ConnectionId, &'static str)> {
        let inner = lock(&self.inner);
        let latest = |kind: ClientKind| {
            inner
                .subscribers
                .iter()
                .filter(|(_, subscriber)| subscriber.attached && subscriber.kind == Some(kind))
                .max_by_key(|(_, subscriber)| subscriber.bootstrapped)
                .map(|(conn, _)| *conn)
        };
        if let Some(conn) = latest(ClientKind::Gui) {
            Some((conn, mp_protocol::reminder::PRESENTER_GUI))
        } else {
            latest(ClientKind::Tui).map(|conn| (conn, mp_protocol::reminder::PRESENTER_TUI))
        }
    }

    /// Every bootstrapped connection's outbound queue, in connection order:
    /// the `connections` of `daemon.status` (PERSO-221).
    ///
    /// A connection that never bootstrapped is fed nothing and is left out,
    /// which is also what keeps the `mp daemon status` asking from listing
    /// itself.
    pub fn connection_queues(&self) -> Vec<mp_protocol::daemon::ConnectionQueue> {
        lock(&self.inner)
            .subscribers
            .iter()
            .filter(|(_, subscriber)| subscriber.attached)
            .map(|(conn, subscriber)| {
                let depth = *lock(&subscriber.depth);
                mp_protocol::daemon::ConnectionQueue {
                    connection: conn.0,
                    client: subscriber
                        .kind
                        .map_or("unknown", ClientKind::as_str)
                        .to_string(),
                    events: depth.events as u64,
                    bytes: depth.bytes as u64,
                    overflowed: depth.overflowed,
                }
            })
            .collect()
    }

    /// How many connections the fan-out writes to, attached or not.
    ///
    /// The observable half of the RAII subscription: a departed client's
    /// endpoint is gone from here, which is what "its events do not accumulate
    /// forever" means in a test.
    pub fn subscriber_count(&self) -> usize {
        lock(&self.inner).subscribers.len()
    }

    /// Attach `conn`'s queue to the fan-out and capture the state, as one
    /// serialized operation.
    ///
    /// A `conn` that never subscribed has no queue to attach and registers
    /// nothing, which makes this a plain "what does the state hold right now".
    pub fn bootstrap(&self, conn: ConnectionId) -> (Snapshot, Revision, InstanceId) {
        let _gate = self.gate.enter();

        self.fire(Boundary::BeforeRegister);
        {
            let mut inner = lock(&self.inner);
            inner.bootstraps += 1;
            let order = inner.bootstraps;
            if let Some(subscriber) = inner.subscribers.get_mut(&conn) {
                subscriber.attached = true;
                subscriber.bootstrapped = order;
            }
        }
        self.fire(Boundary::AfterRegister);

        let (mut snapshot, revision) = {
            let inner = lock(&self.inner);
            (inner.capture(), Revision(inner.revision))
        };
        // The registry is not part of the state a client mirrors, so its
        // projection is taken here rather than reduced into `Inner`.
        snapshot.operations = lock(&self.operations)
            .as_ref()
            .map(|registry| {
                registry
                    .live()
                    .iter()
                    .map(crate::daemon::operations::OperationStatus::to_wire)
                    .collect()
            })
            .unwrap_or_default();
        // The same for the holds, and the very object `send.hold_status`
        // answers, so one renderer serves both.
        snapshot.holds = lock(&self.holds)
            .as_ref()
            .map(|scheduler| scheduler.listing(None).holds)
            .unwrap_or_default();
        // Evaluated rather than published: a bootstrap is a read, and a read
        // that announced a flip would tell this connection about a check it is
        // being handed in the same frame.
        snapshot.diagnostics = lock(&self.diagnostics)
            .as_ref()
            .map(|diagnostics| diagnostics.not_ok())
            .unwrap_or_default();
        // The last completed pass of each account, read under the gate that
        // `apply` notes a `Change::SyncCompleted` under, so the health agrees
        // with the captured revision. A projection rather than a reduction:
        // a completed sync still reduces nothing into the state, and a client
        // keeps the field current from `sync.completed` events, not from a
        // revisioned change to it.
        snapshot.sync_health = lock(&self.last_sync)
            .iter()
            .map(|(account, last)| {
                let health = SyncHealth {
                    state: if last.error.is_some() {
                        SyncHealthState::Failed
                    } else {
                        SyncHealthState::Ok
                    },
                    reason: last.error.clone(),
                    at: Some(last.at.to_rfc3339()),
                    given_up: last.given_up.clone(),
                };
                (account.clone(), health)
            })
            .collect();
        self.fire(Boundary::AfterCapture);
        self.fire(Boundary::AfterQueueStart);

        (snapshot, revision, self.instance.clone())
    }

    /// Install the callback every [`Boundary`] invokes. Replaces any earlier
    /// one; `None` is not expressible, because only a test installs one at all.
    pub fn set_race_hook(&self, hook: RaceHook) {
        *lock(&self.hook) = Some(hook);
    }

    /// Invoke the race hook, holding no lock but the gate: the hook may commit
    /// changes, and it does so on this thread.
    fn fire(&self, at: Boundary) {
        let hook = lock(&self.hook).clone();
        if let Some(hook) = hook {
            hook(at, self);
        }
    }
}

impl Inner {
    /// Apply one change to the state itself.
    ///
    /// A change naming an account or a mailbox this daemon does not have is
    /// dropped: the fan-out is the daemon's own, so that is a daemon bug, and
    /// inventing the account would hide it behind a snapshot a client cannot
    /// reconcile with `account.list`.
    fn reduce(&mut self, change: &Change) {
        let account = change.account().to_string();
        match change {
            Change::AccountReady { .. } => self.set_state(&account, AccountState::Ready),
            Change::AccountBlocked { .. } => self.set_state(&account, AccountState::Blocked),
            Change::MailboxCounts {
                mailbox,
                total,
                unread,
                badge,
                ..
            } => {
                if let Some(view) = self
                    .mailboxes
                    .get_mut(&account)
                    .and_then(|list| list.iter_mut().find(|view| &view.seed.slug == mailbox))
                {
                    view.total = *total;
                    view.unread = *unread;
                    view.badge = *badge;
                }
            }
            Change::DraftUpsert {
                id,
                path,
                to,
                subject,
                status,
                valid,
                ready,
                server,
                ..
            } => self.upsert_draft(
                &account,
                DraftView {
                    id: id.clone(),
                    path: path.clone(),
                    to: to.clone(),
                    subject: subject.clone(),
                    status: status.clone(),
                    valid: *valid,
                    ready: *ready,
                    server: server.clone(),
                },
            ),
            // A file that would not parse is still a row, with nothing read
            // out of it: `"invalid"` is not an `EmailStatus`, and that is the
            // point.
            Change::DraftInvalid { id, path, .. } => self.upsert_draft(
                &account,
                DraftView {
                    id: id.clone(),
                    path: path.clone(),
                    to: None,
                    subject: String::new(),
                    status: "invalid".to_string(),
                    valid: false,
                    ready: false,
                    server: None,
                },
            ),
            Change::DraftRemoved { id, .. } => {
                if let Some(list) = self.drafts.get_mut(&account) {
                    list.retain(|entry| &entry.id != id);
                }
            }
            Change::OutboxCounts { queued, failed, .. } => {
                if let Some(outbox) = self.outbox.get_mut(&account) {
                    outbox.queued = *queued;
                    outbox.failed = *failed;
                }
            }
            // A command outcome reduces to nothing: no snapshot carries the
            // tick itself, so a client that bootstraps between two ticks learns
            // about neither, which is what a command outcome is. It still takes
            // a revision and still fans out, and [`CanonicalState::apply`]
            // notes its verdict in the `last_sync` ledger a health report and
            // a bootstrap's `sync_health` projection read, which is beside the
            // state rather than in it for exactly this reason.
            Change::SyncCompleted(_) => {}
            // A command outcome too, and it notes nothing in the ledger: a
            // drain ran no sync, so it has no sync verdict to record.
            Change::MutationsRolledBack(_) => {}
        }
    }

    /// Replace one draft row of `account`, appending it when the account has
    /// none under that id.
    fn upsert_draft(&mut self, account: &str, draft: DraftView) {
        if let Some(list) = self.drafts.get_mut(account) {
            match list.iter().position(|entry| entry.id == draft.id) {
                Some(at) => list[at] = draft,
                None => list.push(draft),
            }
        }
    }

    fn set_state(&mut self, account: &str, state: AccountState) {
        if let Some(view) = self.accounts.iter_mut().find(|view| view.name == account) {
            view.state = state;
        }
    }

    /// A whole-state capture. Cloned rather than shared, because the snapshot
    /// outlives the lock and must not move afterwards.
    fn capture(&self) -> Snapshot {
        Snapshot {
            accounts: self.accounts.clone(),
            mailboxes: self.mailboxes.clone(),
            drafts: self.drafts.clone(),
            outbox: self.outbox.clone(),
            operations: Vec::new(),
            holds: Vec::new(),
            diagnostics: Vec::new(),
            sync_health: BTreeMap::new(),
        }
    }
}

impl std::fmt::Debug for CanonicalState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CanonicalState")
            .field("instance", &self.instance)
            .field("revision", &lock(&self.inner).revision)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// The reentrant gate
// ---------------------------------------------------------------------------

/// A mutual exclusion that a thread already holding may enter again, handed
/// over in the order its entrants arrived.
///
/// First come, first served, by ticket: a thread that leaves and at once
/// enters again queues behind every thread already waiting. Without the
/// tickets the gate barges, because the leaving thread still runs while a
/// waiter it woke has yet to be scheduled, so a run of commits (the test-only
/// event burst is one) re-enters ahead of a `state.bootstrap` for as long as
/// it lasts, and on a loaded machine the bootstrap waited out the whole run.
#[derive(Debug, Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct GateState {
    owner: Option<ThreadId>,
    depth: usize,
    /// The ticket the next new entrant takes.
    next: u64,
    /// The ticket allowed in once the gate is free.
    serving: u64,
}

impl Gate {
    fn enter(&self) -> GateGuard<'_> {
        let me = std::thread::current().id();
        let mut state = lock(&self.state);
        if state.owner == Some(me) {
            state.depth += 1;
            return GateGuard { gate: self };
        }
        let ticket = state.next;
        state.next = state.next.wrapping_add(1);
        while state.owner.is_some() || state.serving != ticket {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        state.owner = Some(me);
        state.depth = 1;
        GateGuard { gate: self }
    }
}

/// Leaves the gate when it drops, releasing it only at the outermost entry.
struct GateGuard<'a> {
    gate: &'a Gate,
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        let mut state = lock(&self.gate.state);
        state.depth = state.depth.saturating_sub(1);
        if state.depth == 0 {
            state.owner = None;
            state.serving = state.serving.wrapping_add(1);
            self.gate.changed.notify_all();
        }
    }
}

/// Lock, recovering from a poisoned mutex.
///
/// A panic in a race hook or in a connection task must not wedge the daemon's
/// whole state: the data behind these locks is always left consistent, because
/// every section between a lock and its release is a handful of infallible
/// field writes.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The views of `fresh`, each keeping the counts its slug had in `previous`:
/// a swap that changed an account's mailboxes must show the new hierarchy,
/// and a slug that survives keeps its numbers.
fn carry_counts(previous: &[MailboxView], fresh: Vec<MailboxSeed>) -> Vec<MailboxView> {
    fresh
        .into_iter()
        .map(|seed| {
            let carried = previous.iter().find(|view| view.seed.slug == seed.slug);
            MailboxView {
                seed,
                total: carried.map_or(0, |view| view.total),
                unread: carried.map_or(0, |view| view.unread),
                badge: carried.map_or(0, |view| view.badge),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> CanonicalState {
        CanonicalState::new(
            InstanceId::new("test"),
            vec![AccountSeed {
                name: "alpha".to_string(),
                mailboxes: vec![MailboxSeed {
                    role: "inbox".to_string(),
                    slug: "inbox".to_string(),
                    label: "Inbox".to_string(),
                    ..Default::default()
                }],
            }],
        )
    }

    /// A fresh state is at 1, so the protocol's `0` sentinel never travels.
    #[test]
    fn a_fresh_state_starts_above_the_sentinel() {
        let state = state();
        assert_eq!(state.revision(), Revision(1));
        assert_eq!(
            state.apply(Change::AccountReady {
                account: "alpha".to_string()
            }),
            Revision(2)
        );
    }

    /// A change naming an account this daemon does not have is dropped rather
    /// than inventing one the rest of the daemon has never heard of.
    #[test]
    fn a_change_for_an_unknown_account_is_dropped() {
        let state = state();
        state.apply(Change::AccountReady {
            account: "nobody".to_string(),
        });
        let json = state.bootstrap(ConnectionId(1)).0.to_json();
        assert_eq!(json["accounts"].as_array().expect("accounts").len(), 1);
        assert_eq!(json["accounts"][0]["state"], serde_json::json!("opening"));
    }

    /// The gate lets the same thread back in, which is what a hook that
    /// commits a change from inside `bootstrap` needs.
    #[test]
    fn the_gate_is_reentrant_on_one_thread() {
        let gate = Gate::default();
        let outer = gate.enter();
        let inner = gate.enter();
        drop(inner);
        drop(outer);
    }

    /// A thread that leaves the gate and enters it again queues behind a
    /// thread already waiting, so a run of commits cannot starve a bootstrap.
    /// Deterministic: the waiter is known to hold its ticket before the holder
    /// leaves, because the test waits for the ticket counter to move.
    #[test]
    fn the_gate_admits_a_waiter_before_a_holder_that_re_enters() {
        let gate = Arc::new(Gate::default());
        let order = Arc::new(Mutex::new(Vec::new()));
        let held = gate.enter();
        let waiter = {
            let gate = Arc::clone(&gate);
            let order = Arc::clone(&order);
            std::thread::spawn(move || {
                let _inside = gate.enter();
                lock(&order).push("waiter");
            })
        };
        while lock(&gate.state).next < 2 {
            std::thread::yield_now();
        }
        drop(held);
        {
            let _again = gate.enter();
            lock(&order).push("holder");
        }
        waiter.join().expect("the waiter finishes");
        assert_eq!(*lock(&order), vec!["waiter", "holder"]);
    }

    /// The merged drain is revision-ordered *across* calls, which is what one
    /// lock per queue could not promise: a change committed while the domain
    /// queue had already been emptied used to be handed over behind a
    /// lifecycle event published after it, and the client dropped it as a
    /// duplicate.
    #[test]
    fn the_merged_drain_is_revision_ordered_across_calls() {
        const ROUNDS: u64 = 200;

        let state = Arc::new(state());
        let conn = ConnectionId(1);
        let mut queue = state.subscribe(conn);
        state.bootstrap(conn);

        let producer = Arc::clone(&state);
        let handle = std::thread::spawn(move || {
            for round in 0..ROUNDS {
                producer.apply(Change::MailboxCounts {
                    account: "alpha".to_string(),
                    mailbox: "inbox".to_string(),
                    total: round,
                    unread: 0,
                    badge: round,
                });
                producer.publish(events::Event::Lifecycle {
                    kind: "operation.progress",
                    payload: serde_json::json!({ "round": round }),
                });
            }
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut seen: Vec<Revision> = Vec::new();
        while seen.len() < (2 * ROUNDS) as usize {
            for (revision, _) in queue.drain_all() {
                if let Some(last) = seen.last() {
                    assert!(
                        revision > *last,
                        "revision {revision:?} was handed over after {last:?}"
                    );
                }
                seen.push(revision);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "only {} of {} items were drained",
                seen.len(),
                2 * ROUNDS
            );
            std::thread::yield_now();
        }
        handle.join().expect("the producer thread finished");
        assert!(
            queue.drain_all().is_empty(),
            "the drain leaves both queues empty"
        );
    }

    /// One drain of two queues filled in a known interleaving, without a
    /// thread: the merge is by revision and not by queue.
    #[test]
    fn one_merged_drain_interleaves_the_two_queues() {
        let state = state();
        let conn = ConnectionId(1);
        let mut queue = state.subscribe(conn);
        state.bootstrap(conn);

        state.apply(Change::AccountReady {
            account: "alpha".to_string(),
        });
        state.publish(events::Event::Lifecycle {
            kind: "daemon.shutting_down",
            payload: serde_json::json!({"in_seconds": 5}),
        });
        state.apply(Change::MailboxCounts {
            account: "alpha".to_string(),
            mailbox: "inbox".to_string(),
            total: 3,
            unread: 1,
            badge: 3,
        });

        let drained = queue.drain_all();
        let revisions: Vec<u64> = drained.iter().map(|(rev, _)| rev.get()).collect();
        assert_eq!(revisions, vec![2, 3, 4]);
        assert!(
            !drained[0].1.is_lifecycle()
                && drained[1].1.is_lifecycle()
                && !drained[2].1.is_lifecycle(),
            "the lifecycle event sits between the two changes it was published between"
        );
    }

    /// The subscription is the queue's: dropping it unregisters the endpoint,
    /// so no teardown path has to remember to.
    #[test]
    fn dropping_the_queue_unsubscribes_the_connection() {
        let state = state();
        assert_eq!(state.subscriber_count(), 0);

        let queue = state.subscribe(ConnectionId(1));
        state.bootstrap(ConnectionId(1));
        assert_eq!(state.subscriber_count(), 1);

        // A clone keeps it alive: the endpoint goes when the *last* handle does.
        let clone = queue.clone();
        drop(queue);
        assert_eq!(state.subscriber_count(), 1, "a clone still holds it");
        drop(clone);
        assert_eq!(state.subscriber_count(), 0);

        // And the fan-out no longer writes to it, which is what the removal is
        // for: a departed client's events must not accumulate.
        state.apply(Change::AccountReady {
            account: "alpha".to_string(),
        });
        assert_eq!(state.subscriber_count(), 0);
    }

    /// A `config.reload` that changed an account's mailbox mapping must show
    /// the new sidebar, even though the account itself stayed (#0122 review).
    /// The counts follow the slug: `inbox` kept its numbers, the added
    /// `archive` starts at zero, and the departed `sent` is gone rather than
    /// lingering with the totals it had.
    #[test]
    fn reseeding_a_kept_account_replaces_its_mailboxes_and_carries_the_counts() {
        let mailbox = |slug: &str| MailboxSeed {
            role: slug.to_string(),
            slug: slug.to_string(),
            label: slug.to_string(),
            ..Default::default()
        };
        let state = CanonicalState::new(
            InstanceId::new("test"),
            vec![AccountSeed {
                name: "alpha".to_string(),
                mailboxes: vec![mailbox("inbox"), mailbox("sent")],
            }],
        );
        state.apply(Change::MailboxCounts {
            account: "alpha".to_string(),
            mailbox: "inbox".to_string(),
            total: 12,
            unread: 3,
            badge: 12,
        });
        state.apply(Change::MailboxCounts {
            account: "alpha".to_string(),
            mailbox: "sent".to_string(),
            total: 5,
            unread: 0,
            badge: 5,
        });

        state.reseed(vec![AccountSeed {
            name: "alpha".to_string(),
            mailboxes: vec![mailbox("inbox"), mailbox("archive")],
        }]);

        let json = state.bootstrap(ConnectionId(1)).0.to_json();
        let listed = json["mailboxes"]["alpha"]
            .as_array()
            .expect("alpha's mailboxes")
            .clone();
        let slugs: Vec<&str> = listed
            .iter()
            .map(|mailbox| mailbox["slug"].as_str().expect("a slug"))
            .collect();
        assert_eq!(
            slugs,
            vec!["inbox", "archive"],
            "a kept account's mailboxes are the reload's, not the ones it started with"
        );
        assert_eq!(listed[0]["total"], serde_json::json!(12));
        assert_eq!(listed[0]["unread"], serde_json::json!(3));
        assert_eq!(
            listed[1]["total"],
            serde_json::json!(0),
            "a mailbox the reload added has no counts until its account reports some"
        );
    }

    /// An account a `config.reload` removed and a later one added back has
    /// not synced yet: its old last pass is gone from `sync_health` and from
    /// what `diagnostic.health` reads, rather than reported as current
    /// (PERSO-220).
    #[test]
    fn an_account_removed_and_added_back_has_no_last_sync() {
        let state = state();
        state.apply(Change::SyncCompleted(
            crate::daemon::sync_outcome::from_sync_result(
                "alpha",
                &crate::sync::SyncResult::default(),
                0,
                Some("connection refused".to_string()),
            ),
        ));
        assert!(state.last_sync("alpha").is_some());

        let seed = AccountSeed {
            name: "alpha".to_string(),
            mailboxes: Vec::new(),
        };
        state.reseed(Vec::new());
        state.reseed(vec![seed]);

        assert_eq!(
            state.last_sync("alpha"),
            None,
            "the pass before the removal is not this account's last one"
        );
        let json = state.bootstrap(ConnectionId(1)).0.to_json();
        assert_eq!(
            json["sync_health"].get("alpha"),
            None,
            "and no bootstrap reports it: {}",
            json["sync_health"]
        );
    }

    /// PERSO-334: a bootstrap's `sync_health` lists the messages given up on
    /// as the last tick that ran left them: a failed tick keeps the list, the
    /// next tick that runs replaces it, and an empty list is no key at all.
    #[test]
    fn a_bootstrap_lists_the_messages_given_up_on_as_the_last_tick_that_ran_left_them() {
        let state = state();
        let given_up = vec![mp_protocol::events::GivenUpMessage {
            mailbox: "inbox".to_string(),
            uid: Some(3),
            kind: mp_protocol::events::GivenUpKind::Refused,
            reason: "the server answered NO: Some messages could not be FETCHed".to_string(),
            retry_at: Some("2026-11-21T10:00:00+01:00".to_string()),
        }];
        let tick = |given_up: &[mp_protocol::events::GivenUpMessage], error: Option<&str>| {
            Change::SyncCompleted(crate::daemon::sync_outcome::from_sync_result(
                "alpha",
                &crate::sync::SyncResult {
                    given_up: given_up.to_vec(),
                    ..crate::sync::SyncResult::default()
                },
                0,
                error.map(str::to_string),
            ))
        };
        let listed = |state: &CanonicalState| {
            state.bootstrap(ConnectionId(1)).0.to_json()["accounts"][0]["sync_health"]
                .get("given_up")
                .cloned()
        };

        state.apply(tick(&given_up, None));
        let json = listed(&state).expect("listed");
        assert_eq!(json[0]["uid"], 3);
        assert_eq!(json[0]["kind"], "refused");
        state.apply(tick(&[], Some("connection refused")));
        assert_eq!(listed(&state), Some(json), "a failed tick keeps the list");
        state.apply(tick(&[], None));
        assert_eq!(listed(&state), None, "the next tick that ran emptied it");
    }

    /// A sync that finishes after the reload removed its account, a first
    /// pass with no runtime or a tick that outlasted the retire bound, notes
    /// nothing in the `last_sync` ledger: the removed account stays without a
    /// last pass, so one added back later does not report it (PERSO-220).
    #[test]
    fn a_sync_completed_for_a_removed_account_notes_no_last_sync() {
        let state = state();
        state.reseed(Vec::new());

        state.apply(Change::SyncCompleted(
            crate::daemon::sync_outcome::from_sync_result(
                "alpha",
                &crate::sync::SyncResult::default(),
                0,
                None,
            ),
        ));

        assert_eq!(
            state.last_sync("alpha"),
            None,
            "a pass that ended after the removal is not recorded"
        );
        let json = state.bootstrap(ConnectionId(1)).0.to_json();
        assert_eq!(
            json["sync_health"].get("alpha"),
            None,
            "and no bootstrap reports it: {}",
            json["sync_health"]
        );
    }

    /// An unset variable is no hook at all, and a value that is not a number
    /// is not a hook either rather than a zero-millisecond one.
    #[test]
    fn the_fake_ready_delay_is_absent_unless_it_is_a_number() {
        assert_eq!(FAKE_READY_ENV, "MAILYPOPPINS_DAEMON_FAKE_READY_AFTER_MS");
        assert!(fake_ready_delay().is_none());
    }

    /// Without the hook the commit point is the bare token check: an open
    /// token commits and a shut one does not, with no hold in between.
    #[tokio::test]
    async fn the_commit_point_without_its_hook_is_the_token() {
        assert_eq!(FAKE_COMMIT_HOLD_ENV, "MAILYPOPPINS_DAEMON_FAKE_COMMIT_HOLD");
        assert!(fake_commit_hold_dir().is_none());
        let token = crate::daemon::dispatch::CancelToken::new();
        assert!(commit_point("test.operation", &token).await);
        assert!(commit_point_blocking("test.operation", &token));
        token.cancel();
        assert!(!commit_point("test.operation", &token).await);
        assert!(!commit_point_blocking("test.operation", &token));
    }
}
