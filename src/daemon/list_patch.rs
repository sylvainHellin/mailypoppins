//! `list.patch`: the rows one user action changed in one mailbox, published
//! after the store committed them (D3b).
//!
//! A write path does not read its patch: once its row change committed and
//! its old `state.remove` and `state.invalidate` events are out, it hands a
//! [`Job`] naming the rows it touched to its account's publisher with
//! [`enqueue`] and answers. The publisher, one thread per account taking the
//! jobs in the order they came, reads each job's rows as the store holds them
//! at that moment, on its own connection and in one snapshot, and publishes
//! one [`ListPatch`] per mailbox the job touched. Two consequences hold the
//! design up:
//!
//! - a write answers as fast as it did before patches existed, and a patch
//!   costs one indexed read per row plus one per copy of a moved message,
//!   with the mailbox's `total` read from [`crate::store::mailbox_totals`]
//!   rather than counted;
//! - every patch of an account carries the store's state at its publication,
//!   read after the patch published before it, so a later patch never carries
//!   an older state than an earlier one, whatever order two writers committed
//!   and handed over their jobs in.
//!
//! An `insert` or `update` carries the row as `message.list_window` would
//! answer it ([`window::dated_row_by_id`]); a `remove` carries the `id` and the
//! `ord` the row had, which a move keeps and the publisher reads from the
//! moved row, and which a delete's write path read before its commit. A row
//! a job names is an `update` (a flag change) or an `insert` (a move,
//! wherever it now is) in the mailbox that holds it now, and a
//! `remove` from the mailbox a move or a delete took it out of when it is no
//! longer there; a job publishes nothing for a mailbox a later call took the
//! row out of, since that call's job publishes it. A move, a delete or a
//! block also sends an `update` of every other copy of the message in each
//! mailbox it touched, whose `key` the copy arriving or leaving changed.
//!
//! Past [`LIST_PATCH_MAX_OPS`] rows the patch is one `reset` and no row is
//! read; past [`LIST_PATCH_MAX_BYTES`] of serialised ops it is one `reset` too.
//!
//! A window read between a change's commit and the publish of its patch
//! already holds the change, and the patch still comes above the window's
//! `as_of` (D3g). Each write path therefore takes an [`Unpublished`] with
//! [`begin`] before it commits and hands it over with its jobs; the
//! publisher drops it once the patches are out. A window read takes a
//! [`Mark`] before its `as_of` and asks it after its store read whether a
//! change of the account was begun and not yet published meanwhile, which
//! the answer reports as `unsettled`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, Weak};

use anyhow::Result;
use mp_protocol::listing::{
    ConversationPatch, ConversationPatchOp, ListFlags, ListPatch, ListPatchOp, ListRow,
    LIST_PATCH_MAX_BYTES, LIST_PATCH_MAX_OPS,
};
use rusqlite::OptionalExtension;

use crate::selector::{Selector, Twins};
use crate::store::mailbox_totals;
use crate::store::read::DatedRow;
use crate::store::window::{self, key_of_row};
use crate::store::Store;

use super::notes::NoteMarks;
use super::state::events::Event;
use super::state::CanonicalState;

/// A listed row as a window and a patch send it: one row type for both.
pub fn list_row(account: &str, dated: &DatedRow, twins: &Twins, marks: &NoteMarks) -> ListRow {
    let (row, _) = dated;
    let flags = row.flags();
    let (date, id) = key_of_row(dated);
    ListRow {
        date_display: row.date_display.clone().unwrap_or_default(),
        flags: ListFlags {
            seen: flags.seen,
            answered: flags.answered,
            forwarded: flags.forwarded,
            flagged: flags.flagged,
        },
        from: row.from.clone().unwrap_or_default(),
        has_attachments: row.has_attachments,
        id: row.id,
        is_invite: row.is_invite,
        key: Selector::for_listed(account, row, twins).listed_key(),
        note: marks.of_message(account, row),
        ord: [date, id],
        subject: row.subject.clone().unwrap_or_default(),
        to: row.to.clone().unwrap_or_default(),
    }
}

/// The `ord` a row has, `[date_sort, id]`, from its stored row.
pub fn ord_of(dated: &DatedRow) -> [i64; 2] {
    let (date, id) = key_of_row(dated);
    [date, id]
}

/// What a write did to the rows a [`Job`] names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobKind {
    /// A read or flag change, the server's flags a sync applied, or a sync's
    /// rewrite of a row it already held: the rows stay where they are.
    Update,
    /// Rows that joined the mailbox they are in: new mail a sync ingested, a
    /// row a fetch or a refused delete put back.
    Insert,
    /// A delete, or a sync's prune of a row the server no longer lists.
    Delete,
    /// A move or an archive into `destination`, a block's move into Junk, or
    /// a refused move's rollback into the mailbox the row came from.
    Move {
        /// The mailbox the rows went to.
        destination: String,
    },
    /// A write that changed rows it does not name, in each of `mailboxes`:
    /// they get a `reset`.
    Reset {
        /// The mailboxes whose listing changed.
        mailboxes: Vec<String>,
    },
    /// A refused op's rollback, which undid rows and mailboxes no caller
    /// above the queue names: every mailbox the account holds a total for
    /// gets a `reset`.
    ResetAll,
    /// Rows an ingest moved into another conversation (a stored reply to
    /// the message, another copy of it), each naming the key it left in
    /// [`Touched::thread`]: their flat rows are unchanged, so only the
    /// `conversation.patch` publishes them (D3h).
    Rethread,
    /// Messages whose conversation row changed though no stored row did, by
    /// `Message-ID` as the store or the notes file holds it (with or without
    /// its brackets): a note on the message, a reply or forward draft of it
    /// (D3j). No flat row changes, so only the `conversation.patch` of each
    /// conversation holding one publishes them; the job names no row.
    Marked {
        /// The messages' `Message-ID`s.
        message_ids: Vec<String>,
    },
}

/// One row a user action committed a change to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Touched {
    /// The row id, which a move keeps.
    pub id: i64,
    /// The row's `Message-ID`, for its twin probe.
    pub message_id: String,
    /// The mailbox the row was in before the action.
    pub mailbox: String,
    /// The `ord` the row had before the action, for the `remove` of a row
    /// the publisher no longer finds; `None` when the caller did not read it
    /// (every action but a delete: a moved or flagged row keeps its `ord`).
    pub ord: Option<[i64; 2]>,
    /// The conversation key (`thread_id`, else `Message-ID`) the row had
    /// before the action, for the `conversation.patch` of a conversation
    /// the row left: read by a delete, a prune and a re-thread; `None`
    /// elsewhere, where the row keeps its key and the publisher reads it.
    pub thread: Option<String>,
}

/// The rows one user action changed, handed to the account's publisher once
/// the change committed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    /// The store the change committed in.
    pub store: PathBuf,
    /// The account.
    pub account: String,
    /// What the action did.
    pub kind: JobKind,
    /// The rows it changed.
    pub rows: Vec<Touched>,
    /// The notes file whose marks a sent row carries.
    pub notes: PathBuf,
}

/// The `list.patch` publishers of a daemon, one thread per account, started
/// by the account's first job and ended when the [`CanonicalState`] they
/// publish on is dropped.
#[derive(Default)]
pub struct Publishers {
    workers: Mutex<HashMap<String, Worker>>,
    /// Each account's count of changes begun and of changes published.
    changes: Mutex<HashMap<String, Arc<Changes>>>,
    /// The daemon's listener of the listed changes written outside a sync
    /// pass ([`listen`]), held here so it lives as long as the state.
    listener: std::sync::OnceLock<Arc<crate::sync::listeners::Listener>>,
    /// Whether a test has the next publisher fail to start.
    #[cfg(test)]
    refuse_start: std::sync::atomic::AtomicBool,
}

/// How many changes of one account were begun ([`begin`]) and how many of
/// them are done: published, or dropped with nothing to publish. Both only
/// grow, and `done` never passes `begun`.
#[derive(Default)]
struct Changes {
    begun: AtomicU64,
    done: AtomicU64,
}

/// One change of an account from before its commit until its patches are
/// published: counted begun by [`begin`] and done when dropped, which the
/// publisher does after publishing the jobs it came with, and a write path
/// that hands nothing over does when it returns.
#[must_use = "an Unpublished travels with the jobs of its change"]
pub struct Unpublished(Arc<Changes>);

impl Drop for Unpublished {
    fn drop(&mut self) {
        self.0.done.fetch_add(1, Ordering::SeqCst);
    }
}

impl std::fmt::Debug for Unpublished {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Unpublished")
    }
}

/// Count a change of `account` begun, before the write path commits it.
pub fn begin(canonical: &CanonicalState, account: &str) -> Unpublished {
    let changes = canonical.list_patches().changes_of(account);
    changes.begun.fetch_add(1, Ordering::SeqCst);
    Unpublished(changes)
}

/// What a window read of one account needs to say whether it may hold a
/// change whose patch is still to come: the count of changes done, taken
/// before the read's `as_of`.
pub struct Mark {
    changes: Arc<Changes>,
    done: u64,
}

impl Mark {
    /// Take the mark of `account`, before the read's `as_of`.
    pub fn before(canonical: &CanonicalState, account: &str) -> Mark {
        let changes = canonical.list_patches().changes_of(account);
        let done = changes.done.load(Ordering::SeqCst);
        Mark { changes, done }
    }

    /// Whether a change was begun and not published between the mark and
    /// now, asked after the read's last store read: a change the read holds
    /// whose patch comes above its `as_of` is always one. A change begun
    /// before the mark and published after it counts too, which costs the
    /// client one read more and is never wrong.
    pub fn unsettled(&self) -> bool {
        self.changes.begun.load(Ordering::SeqCst) > self.done
    }
}

/// One account's publisher: its job queue and the gate a test holds it at.
struct Worker {
    tasks: mpsc::Sender<Task>,
    gate: Arc<Gate>,
}

enum Task {
    /// Jobs read in one snapshot and published as one patch per mailbox,
    /// with the changes they publish, dropped once the patches are out.
    Jobs(Vec<Job>, Option<Unpublished>),
    /// Answered once every task queued before it is done.
    #[cfg(test)]
    Flush(mpsc::Sender<()>),
}

/// Holds a publisher before its next task while a test keeps it shut.
#[derive(Default)]
struct Gate {
    shut: Mutex<bool>,
    opened: std::sync::Condvar,
}

impl Gate {
    fn wait_open(&self) {
        let mut shut = lock(&self.shut);
        while *shut {
            shut = self
                .opened
                .wait(shut)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Publishers {
    /// The counts of `account`'s changes, made at the first ask.
    fn changes_of(&self, account: &str) -> Arc<Changes> {
        let mut changes = lock(&self.changes);
        match changes.get(account) {
            Some(counts) => Arc::clone(counts),
            None => Arc::clone(changes.entry(account.to_string()).or_default()),
        }
    }

    /// Queue `task` on `account`'s publisher, starting it when it has none
    /// or the one it had is gone.
    fn send(&self, state: Weak<CanonicalState>, account: &str, task: Task) {
        let mut workers = lock(&self.workers);
        let task = match workers.get(account) {
            Some(worker) => match worker.tasks.send(task) {
                Ok(()) => return,
                Err(mpsc::SendError(task)) => task,
            },
            None => task,
        };
        let gate = workers
            .remove(account)
            .map_or_else(Arc::default, |worker| worker.gate);
        let (tasks, queue) = mpsc::channel();
        let worker_gate = Arc::clone(&gate);
        let fallback = Weak::clone(&state);
        let start = || {
            std::thread::Builder::new()
                .name(format!("list-patch-{account}"))
                .spawn(move || run(&state, &queue, &worker_gate))
        };
        #[cfg(test)]
        let spawned = if self.refuse_start.load(Ordering::SeqCst) {
            Err(std::io::Error::other("refused by the test"))
        } else {
            start()
        };
        #[cfg(not(test))]
        let spawned = start();
        if let Err(e) = spawned {
            log::warn!("[list.patch] could not start the publisher of {account}: {e}");
            unstarted(&fallback, task);
            return;
        }
        // A fresh channel whose receiver lives in the thread just started.
        let _ = tasks.send(task);
        workers.insert(account.to_string(), Worker { tasks, gate });
    }

    /// Shut `account`'s publisher before its next task until the guard is
    /// dropped.
    #[cfg(test)]
    pub(crate) fn hold(&self, account: &str) -> Hold {
        let mut workers = lock(&self.workers);
        let gate = match workers.get(account) {
            Some(worker) => Arc::clone(&worker.gate),
            None => {
                let gate = Arc::<Gate>::default();
                // A worker whose channel is closed: the first send starts
                // the thread and keeps this gate.
                let (tasks, _) = mpsc::channel();
                workers.insert(
                    account.to_string(),
                    Worker {
                        tasks,
                        gate: Arc::clone(&gate),
                    },
                );
                gate
            }
        };
        *lock(&gate.shut) = true;
        Hold(gate)
    }
}

/// A shut publisher, opened on drop.
#[cfg(test)]
pub(crate) struct Hold(Arc<Gate>);

#[cfg(test)]
impl Drop for Hold {
    fn drop(&mut self) {
        *lock(&self.0.shut) = false;
        self.0.opened.notify_all();
    }
}

/// Hand `job` to its account's publisher, which reads and publishes its
/// patches after every job handed over before it, then drops `change`, the
/// [`Unpublished`] its write path took before the commit. Called once the
/// change committed; never waits for the read.
pub fn enqueue(canonical: &Arc<CanonicalState>, job: Job, change: Unpublished) {
    enqueue_batch(canonical, vec![job], change);
}

/// Hand `jobs`, the writes of one batch that committed together (a sync
/// pass, a drain), to their account's publisher, which reads them in one
/// snapshot and publishes one patch per mailbox for the whole batch, so a
/// pass that lands many rows never publishes one event per row, then drops
/// `change`. Every job names the same account.
pub fn enqueue_batch(canonical: &Arc<CanonicalState>, jobs: Vec<Job>, change: Unpublished) {
    send_jobs(canonical, jobs, Some(change));
}

/// Queue `jobs` and `change` on their account's publisher; with no job left
/// to publish, `change` is dropped here, done.
fn send_jobs(canonical: &Arc<CanonicalState>, mut jobs: Vec<Job>, change: Option<Unpublished>) {
    jobs.retain(|job| !job.is_empty());
    let Some(account) = jobs.first().map(|job| job.account.clone()) else {
        return;
    };
    canonical.list_patches().send(
        Arc::downgrade(canonical),
        &account,
        Task::Jobs(jobs, change),
    );
}

/// Hand the listed changes a sync pass of `account` committed to the
/// account's publisher, as one batch: its new rows as inserts, the rows it
/// rewrote in place (the server's flags, a rebound UID) as updates, its
/// prunes as removes, and a `reset` of each mailbox where it changed rows it
/// does not name. `change` is the pass's, taken before it ran.
pub fn enqueue_listed(
    canonical: &Arc<CanonicalState>,
    account: &str,
    changes: crate::sync::ListedChanges,
    change: Unpublished,
) {
    if changes.is_empty() {
        return;
    }
    let jobs = listed_jobs(
        crate::config::store_path(account),
        super::notes::path(),
        account,
        changes,
    );
    enqueue_batch(canonical, jobs, change);
}

/// Publish the listed changes committed by a write outside a sync pass in
/// any account store under the data directory `root`
/// (`<root>/accounts/<account>/store.sqlite3`): the Sent copy a send files,
/// the answered or forwarded flag it sets on the source, the Graph attachment
/// repair and inline backfill, which their writers begin through
/// [`crate::sync::listeners::begin`] before they commit and record after, and
/// the resets of a folder rename and a store rebuild (D3i). Installed once,
/// when the daemon state is built; the listener lives as long as `canonical`
/// and holds it weakly.
pub fn listen(canonical: &Arc<CanonicalState>, root: &std::path::Path) {
    let listener: Arc<crate::sync::listeners::Listener> = Arc::new(WriteListener {
        state: Arc::downgrade(canonical),
        notes: root.join(super::notes::NOTES_FILE),
    });
    if canonical
        .list_patches()
        .listener
        .set(Arc::clone(&listener))
        .is_ok()
    {
        crate::sync::listeners::listen(root, &listener);
    }
}

/// The daemon's listener of the listed changes written outside a sync pass.
struct WriteListener {
    state: Weak<CanonicalState>,
    /// The notes file whose marks a published row carries.
    notes: PathBuf,
}

impl crate::sync::listeners::Listen for WriteListener {
    /// Count the change begun (D3g) before its writer commits, so a window
    /// read between the commit and the publish answers `unsettled`; the
    /// recorder hands the committed changes to the account's publisher with
    /// that count, and a recorder dropped unused counts it done.
    fn begin(self: Arc<Self>, store: &std::path::Path) -> crate::sync::listeners::Recorder {
        let started = self.state.upgrade().and_then(|canonical| {
            let account = account_of_store(store)?;
            let change = begin(&canonical, &account);
            Some((account, change))
        });
        let Some((account, change)) = started else {
            return Box::new(|_, _| {});
        };
        Box::new(move |store, changes| {
            let Some(canonical) = self.state.upgrade() else {
                return;
            };
            let jobs = listed_jobs(store.to_path_buf(), self.notes.clone(), &account, changes);
            enqueue_batch(&canonical, jobs, change);
        })
    }
}

/// The account whose store lies at `store`: the name of the account
/// directory `<root>/accounts/<account>/` that holds it.
fn account_of_store(store: &std::path::Path) -> Option<String> {
    let dir = store.parent()?;
    (dir.parent()?.file_name()? == "accounts")
        .then(|| dir.file_name()?.to_str().map(str::to_string))
        .flatten()
}

/// Hand `account`'s publisher a `reset` of every mailbox of the account, once
/// a drain or a settle rolled back ops the server refused: the undo restores
/// rows the optimistic write had already patched away, in mailboxes the
/// refusal does not report above the queue. A drain's or a sync's rollback
/// travels without an [`Unpublished`], since a client reads its windows again
/// on a `reset` whatever they already held; a refused settle hands over its
/// own op's `change`, which this reset publishes.
pub fn enqueue_rolled_back(
    canonical: &Arc<CanonicalState>,
    account: &str,
    change: Option<Unpublished>,
) {
    send_jobs(
        canonical,
        vec![Job {
            store: crate::config::store_path(account),
            account: account.to_string(),
            kind: JobKind::ResetAll,
            rows: Vec::new(),
            notes: super::notes::path(),
        }],
        change,
    );
}

/// The jobs of a sync pass's listed `changes` on the store at `store`: a
/// [`JobKind::Reset`] of the mailboxes it changed without naming rows, then
/// one job per run of consecutive changes of one kind.
pub fn listed_jobs(
    store: PathBuf,
    notes: PathBuf,
    account: &str,
    changes: crate::sync::ListedChanges,
) -> Vec<Job> {
    let job = |kind: JobKind, rows: Vec<Touched>| Job {
        store: store.clone(),
        account: account.to_string(),
        kind,
        rows,
        notes: notes.clone(),
    };
    let mut jobs = vec![job(
        JobKind::Reset {
            mailboxes: changes.resets,
        },
        Vec::new(),
    )];
    jobs.push(job(
        JobKind::Marked {
            message_ids: changes.marked,
        },
        Vec::new(),
    ));
    // Consecutive changes of one kind travel as one job, which keeps the
    // pass's commit order between kinds.
    for listed in changes.rows {
        let (kind, ord) = match listed.change {
            crate::sync::ListedChange::Inserted => (JobKind::Insert, None),
            crate::sync::ListedChange::Updated => (JobKind::Update, None),
            crate::sync::ListedChange::Removed { ord } => (JobKind::Delete, Some(ord)),
            crate::sync::ListedChange::Rethreaded => (JobKind::Rethread, None),
        };
        let touched = Touched {
            id: listed.id,
            message_id: listed.message_id,
            mailbox: listed.mailbox,
            ord,
            thread: listed.thread,
        };
        match jobs.last_mut() {
            Some(last) if last.kind == kind => last.rows.push(touched),
            _ => jobs.push(job(kind, vec![touched])),
        }
    }
    jobs
}

impl Job {
    /// The job of a block's move of `departed` into `destination`, its
    /// Junk, on the store at `store`: `sender.block`'s, the blocked-senders
    /// scan's and the moves owed since the store opened.
    pub fn moved_to(
        store: PathBuf,
        account: &str,
        destination: &str,
        departed: &[crate::store::write::MutatedRow],
    ) -> Job {
        Job {
            store,
            account: account.to_string(),
            kind: JobKind::Move {
                destination: destination.to_string(),
            },
            rows: departed
                .iter()
                .map(|gone| Touched {
                    id: gone.id,
                    message_id: gone.message_id.clone(),
                    mailbox: gone.mailbox.clone(),
                    ord: None,
                    thread: None,
                })
                .collect(),
            notes: super::notes::path(),
        }
    }

    /// The jobs of the one row an ingest outside a sync pass landed in
    /// `mailbox` on the store at `store` (a fetch's, a refused delete's
    /// restore): an insert when the ingest made the row, an update when it
    /// rewrote one the store held, then a [`JobKind::Rethread`] of the
    /// stored rows it moved into the row's conversation.
    pub fn ingested(
        store: PathBuf,
        account: &str,
        mailbox: &str,
        outcome: &crate::ingest::IngestOutcome,
    ) -> Vec<Job> {
        listed_jobs(
            store,
            super::notes::path(),
            account,
            crate::sync::ListedChanges {
                rows: outcome.listed(mailbox),
                resets: Vec::new(),
                marked: Vec::new(),
            },
        )
    }

    /// Whether the job names no row and no mailbox to reset.
    fn is_empty(&self) -> bool {
        match &self.kind {
            JobKind::Reset { mailboxes } => mailboxes.is_empty(),
            JobKind::Marked { message_ids } => message_ids.is_empty(),
            JobKind::ResetAll => false,
            _ => self.rows.is_empty(),
        }
    }
}

/// Wait until `account`'s publisher has published every job handed over
/// before this call.
#[cfg(test)]
pub(crate) fn flush(canonical: &Arc<CanonicalState>, account: &str) {
    let (done, finished) = mpsc::channel();
    canonical
        .list_patches()
        .send(Arc::downgrade(canonical), account, Task::Flush(done));
    finished
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the publisher reaches the flush");
}

/// A publisher's loop: each task in the order it was queued, until the state
/// it publishes on is gone.
fn run(state: &Weak<CanonicalState>, tasks: &mpsc::Receiver<Task>, gate: &Gate) {
    while let Ok(task) = tasks.recv() {
        gate.wait_open();
        match task {
            // `_change` is dropped, done, at the end of this arm: after the
            // patches are published, or once there is none to publish.
            Task::Jobs(jobs, _change) => {
                let Some(canonical) = state.upgrade() else {
                    return;
                };
                let Some(job) = jobs.first() else {
                    continue;
                };
                let store = match crate::store::pool::read_store(&job.store) {
                    Ok(store) => store,
                    Err(e) => {
                        log::warn!(
                            "[list.patch] could not open the store of {}: {e:#}",
                            job.account
                        );
                        for patch in &unread_resets(&canonical, &jobs) {
                            publish(&canonical, patch);
                        }
                        for patch in &unread_conversation_resets(&canonical, &jobs) {
                            publish_conversations(&canonical, patch);
                        }
                        continue;
                    }
                };
                // The action has committed, and a client that misses a patch
                // still hears the old events; the flat patches do not wait on
                // the conversations, nor fail with them.
                let patches = read_jobs(&store, &jobs).unwrap_or_else(|e| {
                    log::warn!(
                        "[list.patch] could not read the patches of {}: {e:#}",
                        job.account
                    );
                    unread_resets(&canonical, &jobs)
                });
                for patch in &patches {
                    publish(&canonical, patch);
                }
                let patches = read_conversations(&store, &jobs).unwrap_or_else(|e| {
                    log::warn!(
                        "[conversation.patch] could not read the patches of {}: {e:#}",
                        job.account
                    );
                    unread_conversation_resets(&canonical, &jobs)
                });
                for patch in &patches {
                    publish_conversations(&canonical, patch);
                }
            }
            #[cfg(test)]
            Task::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

/// A task whose publisher could not start, done on the thread that handed
/// it over (D3i): a batch publishes the [`unread_resets`] and the
/// [`unread_conversation_resets`] of its jobs, with no store read, and its
/// change ends once they are out.
fn unstarted(state: &Weak<CanonicalState>, task: Task) {
    match task {
        Task::Jobs(jobs, _change) => {
            if let Some(canonical) = state.upgrade() {
                for patch in &unread_resets(&canonical, &jobs) {
                    publish(&canonical, patch);
                }
                for patch in &unread_conversation_resets(&canonical, &jobs) {
                    publish_conversations(&canonical, patch);
                }
            }
        }
        #[cfg(test)]
        Task::Flush(done) => {
            let _ = done.send(());
        }
    }
}

/// The patches of a batch whose store the publisher could not open or read
/// (D3i): a `reset` of each mailbox its jobs name, in the order they first
/// name it as [`read_jobs`] orders them (the rows' mailboxes, a move's
/// destination, the mailboxes a job resets), and of every mailbox the state
/// lists for the account for a rollback that names none
/// ([`JobKind::ResetAll`]). A re-thread changes no flat row. Each carries the
/// total the state last told the clients, since the store that counts it is
/// out of reach; a client reads its windows of a mailbox again on a `reset`
/// before it compares a total.
fn unread_resets(canonical: &CanonicalState, jobs: &[Job]) -> Vec<ListPatch> {
    fn name(mailboxes: &mut Vec<String>, mailbox: &str) {
        if !mailboxes.iter().any(|held| held == mailbox) {
            mailboxes.push(mailbox.to_string());
        }
    }
    let Some(first) = jobs.first() else {
        return Vec::new();
    };
    let account = first.account.as_str();
    let mut mailboxes: Vec<String> = Vec::new();
    for job in jobs.iter().filter(|job| job.kind != JobKind::Rethread) {
        for row in &job.rows {
            name(&mut mailboxes, &row.mailbox);
        }
        match &job.kind {
            JobKind::Move { destination } => name(&mut mailboxes, destination),
            JobKind::Reset { mailboxes: reset } => {
                for mailbox in reset {
                    name(&mut mailboxes, mailbox);
                }
            }
            JobKind::ResetAll => {
                for mailbox in canonical.mailbox_slugs(account) {
                    name(&mut mailboxes, &mailbox);
                }
            }
            _ => {}
        }
    }
    mailboxes
        .into_iter()
        .map(|mailbox| ListPatch {
            account: account.to_string(),
            total: canonical
                .mailbox_counts(account, &mailbox)
                .map_or(0, |(total, _)| total),
            mailbox,
            ops: vec![ListPatchOp::Reset],
        })
        .collect()
}

/// The conversation patches of a batch whose store the publisher could not
/// open or read (D3j): a `reset` of every mailbox the state lists for the
/// account, as [`read_conversations`] resets them all when it cannot name a
/// batch's conversations (a conversation's row in one mailbox counts its
/// members in all of them), then of any other mailbox a job names: a row's,
/// a move's destination, a mailbox a job resets.
fn unread_conversation_resets(canonical: &CanonicalState, jobs: &[Job]) -> Vec<ConversationPatch> {
    let Some(first) = jobs.first() else {
        return Vec::new();
    };
    let account = first.account.as_str();
    let mut mailboxes = canonical.mailbox_slugs(account);
    for job in jobs {
        let named = job.rows.iter().map(|row| &row.mailbox);
        let more: &[String] = match &job.kind {
            JobKind::Move { destination } => std::slice::from_ref(destination),
            JobKind::Reset { mailboxes } => mailboxes,
            _ => &[],
        };
        for mailbox in named.chain(more) {
            if !mailboxes.contains(mailbox) {
                mailboxes.push(mailbox.clone());
            }
        }
    }
    mailboxes
        .into_iter()
        .map(|mailbox| ConversationPatch {
            account: account.to_string(),
            mailbox,
            ops: vec![ConversationPatchOp::Reset],
        })
        .collect()
}

/// The listed row of `dated`, whose mailbox holds another copy when `twin`.
fn row_of(account: &str, dated: &DatedRow, twin: bool, marks: &NoteMarks) -> ListRow {
    let mut twins = Twins::default();
    if twin {
        twins.insert(&dated.0.mailbox, &dated.0.message_id);
    }
    list_row(account, dated, &twins, marks)
}

/// The patches of `job`, as [`read_jobs`] reads a batch of one.
pub fn read_job(store: &Store, job: &Job) -> Result<Vec<ListPatch>> {
    read_jobs(store, std::slice::from_ref(job))
}

/// The patches of `jobs`, one account's batch, read on `store` in one
/// snapshot: one per mailbox in the order the jobs first name it (the
/// mailboxes its rows left, the one they went to, the ones a job resets),
/// then any other mailbox a row is in now, its ops in the order of the jobs.
///
/// Per row: an `update` where it is when the job changed it in place and it
/// is still there, else an `insert` where it is now; a `remove` from the
/// mailbox it was in when a move or delete took it out and it is no longer
/// there, with its `ord` as read now or, for a deleted row, as the job
/// carries it (a `reset` when neither knows it). A move, a delete or an
/// insert also sends an `update` of every other copy of the message in a
/// mailbox a row left or joined. A mailbox the batch names more than
/// [`LIST_PATCH_MAX_OPS`] rows in is one `reset`, and so is the destination
/// of a move out of it; its rows are not read.
pub fn read_jobs(store: &Store, jobs: &[Job]) -> Result<Vec<ListPatch>> {
    let Some(first) = jobs.first() else {
        return Ok(Vec::new());
    };
    let snapshot = store.cached_transaction()?;
    let account = first.account.as_str();
    let mut ops: BTreeMap<usize, Vec<ListPatchOp>> = BTreeMap::new();
    let mut mailboxes: Vec<String> = Vec::new();
    let slot = |mailboxes: &mut Vec<String>, mailbox: &str| -> usize {
        mailboxes
            .iter()
            .position(|m| m == mailbox)
            .unwrap_or_else(|| {
                mailboxes.push(mailbox.to_string());
                mailboxes.len() - 1
            })
    };
    // A re-thread changes no flat row: only the conversation patch sends it.
    let jobs: Vec<&Job> = jobs
        .iter()
        .filter(|job| job.kind != JobKind::Rethread)
        .collect();
    let mut named_in: HashMap<&str, usize> = HashMap::new();
    for job in &jobs {
        for row in &job.rows {
            slot(&mut mailboxes, &row.mailbox);
            *named_in.entry(row.mailbox.as_str()).or_default() += 1;
        }
        match &job.kind {
            JobKind::Move { destination } => {
                slot(&mut mailboxes, destination);
            }
            JobKind::Reset { mailboxes: reset } => {
                for mailbox in reset {
                    let index = slot(&mut mailboxes, mailbox);
                    self::reset(&mut ops, index);
                }
            }
            JobKind::ResetAll => {
                for mailbox in mailbox_totals::mailboxes(store, account)? {
                    let index = slot(&mut mailboxes, &mailbox);
                    self::reset(&mut ops, index);
                }
            }
            _ => {}
        }
    }
    let over: HashSet<&str> = named_in
        .into_iter()
        .filter(|&(_, rows)| rows > LIST_PATCH_MAX_OPS)
        .map(|(mailbox, _)| mailbox)
        .collect();
    let mut marks: Option<NoteMarks> = None;
    let named: HashSet<i64> = jobs
        .iter()
        .flat_map(|job| job.rows.iter().map(|row| row.id))
        .collect();
    // The (mailbox, Message-ID) whose other copies changed key.
    let mut copies: Vec<(usize, &str)> = Vec::new();
    for job in &jobs {
        let relocating = !matches!(job.kind, JobKind::Update | JobKind::Insert);
        for row in &job.rows {
            if over.contains(row.mailbox.as_str()) {
                let index = slot(&mut mailboxes, &row.mailbox);
                reset(&mut ops, index);
                if let JobKind::Move { destination } = &job.kind {
                    let index = slot(&mut mailboxes, destination);
                    reset(&mut ops, index);
                }
                continue;
            }
            let marks = marks.get_or_insert_with(|| NoteMarks::load(&job.notes));
            let now = window::dated_row_by_id(store, row.id, &row.message_id)?;
            let here = now.as_ref().map(|(dated, _)| dated.0.mailbox.as_str());
            let stayed = here == Some(row.mailbox.as_str());
            if let Some((dated, twin)) = &now {
                let index = slot(&mut mailboxes, &dated.0.mailbox);
                let row_now = row_of(account, dated, *twin, marks);
                ops.entry(index)
                    .or_default()
                    .push(if stayed && job.kind == JobKind::Update {
                        ListPatchOp::Update { row: row_now }
                    } else {
                        ListPatchOp::Insert { row: row_now }
                    });
                if (relocating && !stayed) || job.kind == JobKind::Insert {
                    copies.push((index, &row.message_id));
                }
            }
            if relocating && !stayed {
                let index = slot(&mut mailboxes, &row.mailbox);
                let ord = now.as_ref().map(|(dated, _)| ord_of(dated)).or(row.ord);
                ops.entry(index).or_default().push(match ord {
                    Some(ord) => ListPatchOp::Remove { id: row.id, ord },
                    None => ListPatchOp::Reset,
                });
                copies.push((index, &row.message_id));
            }
        }
    }
    let mut sent: HashSet<(usize, i64)> = HashSet::new();
    for (index, message_id) in copies {
        let mailbox = mailboxes[index].clone();
        for id in window::copy_ids(store, account, &mailbox, message_id)? {
            if named.contains(&id) || !sent.insert((index, id)) {
                continue;
            }
            if let Some((dated, twin)) = window::dated_row_by_id(store, id, message_id)? {
                let marks = marks.get_or_insert_with(|| NoteMarks::load(&first.notes));
                ops.entry(index).or_default().push(ListPatchOp::Update {
                    row: row_of(account, &dated, twin, marks),
                });
            }
        }
    }
    let mut patches = Vec::with_capacity(mailboxes.len());
    for (index, mailbox) in mailboxes.iter().enumerate() {
        let ops = ops.remove(&index).unwrap_or_default();
        if ops.is_empty() {
            continue;
        }
        patches.push(ListPatch {
            account: account.to_string(),
            mailbox: mailbox.clone(),
            total: mailbox_totals::total(store, account, mailbox)?,
            ops: capped(ops),
        });
    }
    snapshot.commit()?;
    Ok(patches)
}

/// The conversation key (`thread_id`, else `Message-ID`) of row `id`, read
/// by a caller before a commit that removes the row, for
/// [`Touched::thread`]; `None` when the row is gone or the read fails.
pub fn key_by_id(store: &Store, id: i64) -> Option<String> {
    let read = store.conn().query_row(
        "SELECT COALESCE(thread_id, message_id) FROM messages WHERE id = ?1",
        [id],
        |r| r.get::<_, String>(0),
    );
    read.optional().ok().flatten()
}

/// The mailbox and conversation key of row `id` as the store holds it now.
const ROW_KEY_SQL: &str =
    "SELECT mailbox, COALESCE(thread_id, message_id) FROM messages WHERE id = ?1";

/// Every mailbox holding a member of the conversation keyed `?2`: a row of
/// thread `?2` (`messages_thread_mailbox`), or a row without a thread whose
/// `Message-ID` is `?2` (`messages_message_id`).
const KEY_MAILBOXES_SQL: &str = "SELECT mailbox FROM messages \
     WHERE account = ?1 AND thread_id = ?2 \
     UNION SELECT mailbox FROM messages \
     WHERE message_id = ?2 AND account = ?1 AND thread_id IS NULL";

/// The conversation key of every row of the account carrying the
/// `Message-ID` `?2` (given without its brackets, matched with or without
/// them), in any mailbox: a note marks a member wherever it is listed, and
/// reading again a conversation a draft's link does not mark only sets it
/// to what it already shows.
const MARKED_KEYS_SQL: &str = "SELECT DISTINCT COALESCE(thread_id, message_id) FROM messages \
     WHERE +account = ?1 AND message_id IN (?2, '<' || ?2 || '>')";

/// The `conversation.patch`es of `jobs`, one account's batch, read on
/// `store` in one snapshot, after the batch's `list.patch`es (D3h).
///
/// A row a job names touched the conversation it is in now and, when it
/// left one (a delete, a prune, a re-thread), the one whose key the job
/// carries in [`Touched::thread`]. Each such conversation is read again in
/// the mailbox the row was in, the one it is in now and every mailbox that
/// holds a member of it now, since a conversation's row in one mailbox
/// counts its members in all of them and is ordered by the newest. Each
/// mailbox gets the conversations under those keys as
/// `message.list_conversations` lists them ([`conversation_rows_of`], the
/// same fold restricted to the keys): a `set` of the rows, or a `remove`
/// when the mailbox lists none.
///
/// A batch that resets a flat list, names more than [`LIST_PATCH_MAX_OPS`]
/// rows or deleted a row whose key it does not carry is one `reset` of
/// every mailbox the account holds a total for, since a conversation spans
/// mailboxes; a mailbox past [`LIST_PATCH_MAX_OPS`] keys or
/// [`LIST_PATCH_MAX_BYTES`] of ops is one `reset`.
///
/// [`conversation_rows_of`]: super::methods::message::conversation_rows_of
pub fn read_conversations(store: &Store, jobs: &[Job]) -> Result<Vec<ConversationPatch>> {
    let Some(first) = jobs.first() else {
        return Ok(Vec::new());
    };
    let account = first.account.as_str();
    let snapshot = store.cached_transaction()?;
    let named: usize = jobs
        .iter()
        .map(|job| match &job.kind {
            JobKind::Marked { message_ids } => message_ids.len(),
            _ => job.rows.len(),
        })
        .sum();
    let mut reset_all = named > LIST_PATCH_MAX_OPS
        || jobs.iter().any(|job| match &job.kind {
            JobKind::Reset { mailboxes } => !mailboxes.is_empty(),
            JobKind::ResetAll => true,
            _ => false,
        });
    // Each mailbox in the order first named, with its keys in that order.
    let mut wanted: Vec<(String, Vec<String>)> = Vec::new();
    let mut want = |mailbox: &str, key: &str| {
        let at = match wanted.iter().position(|(held, _)| held == mailbox) {
            Some(at) => at,
            None => {
                wanted.push((mailbox.to_string(), Vec::new()));
                wanted.len() - 1
            }
        };
        let keys = &mut wanted[at].1;
        if !keys.iter().any(|held| held == key) {
            keys.push(key.to_string());
        }
    };
    let mut row_key = store.conn().prepare_cached(ROW_KEY_SQL)?;
    let mut key_mailboxes = store.conn().prepare_cached(KEY_MAILBOXES_SQL)?;
    'rows: for job in jobs.iter().filter(|_| !reset_all) {
        for row in &job.rows {
            let now: Option<(String, String)> = row_key
                .query_row([row.id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            let mut keys: Vec<&str> = Vec::with_capacity(2);
            let mut boxes: Vec<String> = vec![row.mailbox.clone()];
            if let Some(thread) = &row.thread {
                keys.push(thread);
            }
            if let Some((mailbox, key)) = &now {
                boxes.push(mailbox.clone());
                if !keys.contains(&key.as_str()) {
                    keys.push(key);
                }
            }
            if keys.is_empty() {
                // A row gone whose conversation the job does not name.
                reset_all = true;
                break 'rows;
            }
            for key in &keys {
                let rows = key_mailboxes.query_map((account, key), |r| r.get::<_, String>(0))?;
                for mailbox in rows {
                    let mailbox = mailbox?;
                    if !boxes.contains(&mailbox) {
                        boxes.push(mailbox);
                    }
                }
            }
            for mailbox in &boxes {
                for key in &keys {
                    want(mailbox, key);
                }
            }
        }
    }
    // A marked message's conversation, in each mailbox holding a member of
    // it: every row carrying the Message-ID, as `mark_drafts` resolves a
    // draft's source and `NoteMarks` a note's message.
    let mut marked_rows = store.conn().prepare_cached(MARKED_KEYS_SQL)?;
    for job in jobs.iter().filter(|_| !reset_all) {
        let JobKind::Marked { message_ids } = &job.kind else {
            continue;
        };
        for message_id in message_ids {
            let bare = crate::selector::message_key(message_id);
            let keys = marked_rows
                .query_map((account, bare), |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            for key in &keys {
                let boxes = key_mailboxes
                    .query_map((account, key), |r| r.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?;
                for mailbox in &boxes {
                    want(mailbox, key);
                }
            }
        }
    }
    drop((row_key, key_mailboxes, marked_rows));
    if reset_all {
        let mut mailboxes = mailbox_totals::mailboxes(store, account)?;
        for job in jobs {
            let reset = match &job.kind {
                JobKind::Reset { mailboxes } => mailboxes.as_slice(),
                _ => &[],
            };
            for mailbox in job.rows.iter().map(|row| &row.mailbox).chain(reset) {
                if !mailboxes.contains(mailbox) {
                    mailboxes.push(mailbox.clone());
                }
            }
        }
        snapshot.commit()?;
        return Ok(mailboxes
            .into_iter()
            .map(|mailbox| ConversationPatch {
                account: account.to_string(),
                mailbox,
                ops: vec![ConversationPatchOp::Reset],
            })
            .collect());
    }
    let mut marks: Option<NoteMarks> = None;
    let mut patches = Vec::with_capacity(wanted.len());
    for (mailbox, keys) in wanted {
        let ops = if keys.len() > LIST_PATCH_MAX_OPS {
            vec![ConversationPatchOp::Reset]
        } else {
            let marks = marks.get_or_insert_with(|| NoteMarks::load(&first.notes));
            let mut rows = super::methods::message::conversation_rows_of(
                store, account, &mailbox, &keys, marks,
            )?;
            let ops = keys
                .into_iter()
                .map(|key| {
                    let (of_key, rest): (Vec<_>, Vec<_>) =
                        rows.drain(..).partition(|row| row.thread_id == key);
                    rows = rest;
                    if of_key.is_empty() {
                        ConversationPatchOp::Remove { thread_id: key }
                    } else {
                        ConversationPatchOp::Set {
                            thread_id: key,
                            rows: of_key,
                        }
                    }
                })
                .collect();
            capped_conversations(ops)
        };
        patches.push(ConversationPatch {
            account: account.to_string(),
            mailbox,
            ops,
        });
    }
    snapshot.commit()?;
    Ok(patches)
}

/// `ops`, or one `reset` when they pass [`LIST_PATCH_MAX_OPS`] or their
/// serialised form passes [`LIST_PATCH_MAX_BYTES`].
fn capped_conversations(ops: Vec<ConversationPatchOp>) -> Vec<ConversationPatchOp> {
    let too_long = ops.len() > LIST_PATCH_MAX_OPS
        || serde_json::to_vec(&ops).map_or(true, |bytes| bytes.len() > LIST_PATCH_MAX_BYTES);
    if too_long {
        vec![ConversationPatchOp::Reset]
    } else {
        ops
    }
}

/// Publish `patch`, unless it carries no op.
pub fn publish_conversations(canonical: &CanonicalState, patch: &ConversationPatch) {
    if patch.ops.is_empty() {
        return;
    }
    match serde_json::to_value(patch) {
        Ok(payload) => {
            canonical.publish(Event::ConversationPatch { payload });
        }
        Err(e) => log::warn!(
            "[conversation.patch] could not serialise the patch of {}/{}: {e}",
            patch.account,
            patch.mailbox
        ),
    }
}

/// Give mailbox `index` a `reset`, once.
fn reset(ops: &mut BTreeMap<usize, Vec<ListPatchOp>>, index: usize) {
    let held = ops.entry(index).or_default();
    if !held.contains(&ListPatchOp::Reset) {
        held.push(ListPatchOp::Reset);
    }
}

/// `ops`, or one `reset` when they hold one, pass [`LIST_PATCH_MAX_OPS`] or
/// their serialised form passes [`LIST_PATCH_MAX_BYTES`].
fn capped(ops: Vec<ListPatchOp>) -> Vec<ListPatchOp> {
    let too_long = ops.len() > LIST_PATCH_MAX_OPS
        || ops.contains(&ListPatchOp::Reset)
        || serde_json::to_vec(&ops).map_or(true, |bytes| bytes.len() > LIST_PATCH_MAX_BYTES);
    if too_long {
        vec![ListPatchOp::Reset]
    } else {
        ops
    }
}

/// Publish `patch`, unless it carries no op.
pub fn publish(canonical: &CanonicalState, patch: &ListPatch) {
    if patch.ops.is_empty() {
        return;
    }
    match serde_json::to_value(patch) {
        Ok(payload) => {
            canonical.publish(Event::Patch { payload });
        }
        Err(e) => log::warn!(
            "[list.patch] could not serialise the patch of {}/{}: {e}",
            patch.account,
            patch.mailbox
        ),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn row(id: i64, subject: String) -> ListRow {
        ListRow {
            id,
            key: format!("m{id}@example.com"),
            ord: [1_700_000_000, id],
            subject,
            ..ListRow::default()
        }
    }

    /// More rows than a patch carries are one `reset`, and its rows are not
    /// read: a job on a store that holds none of them still answers.
    #[test]
    fn list_patch_past_200_ops_is_one_reset() {
        let removes: Vec<ListPatchOp> = (0..=LIST_PATCH_MAX_OPS as i64)
            .map(|id| ListPatchOp::Remove { id, ord: [0, id] })
            .collect();
        assert_eq!(capped(removes.clone()), vec![ListPatchOp::Reset]);
        assert_eq!(capped(removes[..LIST_PATCH_MAX_OPS].to_vec()).len(), 200);

        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let job = Job {
            store: store.path().to_path_buf(),
            account: "a".to_string(),
            kind: JobKind::Update,
            rows: (0..=LIST_PATCH_MAX_OPS as i64)
                .map(|id| Touched {
                    id,
                    message_id: format!("<m{id}@x>"),
                    mailbox: "inbox".to_string(),
                    ord: None,
                    thread: None,
                })
                .collect(),
            notes: dir.path().join("notes.md"),
        };
        let patches = read_job(&store, &job).unwrap();
        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0].ops, vec![ListPatchOp::Reset]);
        assert_eq!(patches[0].total, 0);
    }

    fn state() -> Arc<CanonicalState> {
        use super::super::state::{AccountSeed, InstanceId};
        Arc::new(CanonicalState::new(
            InstanceId::new("list-patch"),
            vec![AccountSeed {
                name: "a".to_string(),
                mailboxes: Vec::new(),
            }],
        ))
    }

    /// The `seen` flag of row `id` in every `list.patch` the queue holds, in
    /// the order they were published.
    fn seen_in_patches(queue: &mut super::super::state::EventQueue, id: i64) -> Vec<bool> {
        queue
            .drain_all()
            .into_iter()
            .filter_map(|(_, event)| match event {
                Event::Patch { payload } => Some(payload),
                _ => None,
            })
            .flat_map(|payload| {
                let patch: ListPatch = serde_json::from_value(payload).unwrap();
                patch.ops
            })
            .filter_map(|op| match op {
                ListPatchOp::Update { row } | ListPatchOp::Insert { row } if row.id == id => {
                    Some(row.flags.seen)
                }
                _ => None,
            })
            .collect()
    }

    /// Two writers on one row hand their jobs over in the reverse order of
    /// their commits: the last patch still carries the store's final state,
    /// since each is read when it is published, after the one before it.
    #[test]
    fn list_patch_jobs_handed_over_out_of_commit_order_end_on_the_stored_state() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO messages (account, mailbox, uid, message_id, date_sort) \
                 VALUES ('a', 'inbox', 1, '<m1@x>', 1700000000)",
                [],
            )
            .unwrap();
        let id = store.conn().last_insert_rowid();
        let state = state();
        let conn = super::super::state::ConnectionId(1);
        let mut queue = state.subscribe(conn);
        state.bootstrap(conn);
        let job = || Job {
            store: store.path().to_path_buf(),
            account: "a".to_string(),
            kind: JobKind::Update,
            rows: vec![Touched {
                id,
                message_id: "<m1@x>".to_string(),
                mailbox: "inbox".to_string(),
                ord: None,
                thread: None,
            }],
            notes: dir.path().join("notes.md"),
        };
        let set_seen = |seen: bool| {
            store
                .conn()
                .execute(
                    "UPDATE messages SET flags = ?1 WHERE id = ?2",
                    rusqlite::params![if seen { "\\Seen" } else { "" }, id],
                )
                .unwrap();
        };

        let held = state.list_patches().hold("a");
        // Writer A commits seen, writer B commits unseen after it; B hands
        // its job over first, A second.
        set_seen(true);
        set_seen(false);
        enqueue(&state, job(), begin(&state, "a"));
        enqueue(&state, job(), begin(&state, "a"));
        drop(held);
        flush(&state, "a");
        assert_eq!(seen_in_patches(&mut queue, id), vec![false, false]);

        // A writer that commits between two reads: the patch read after it
        // carries its state, never the one before.
        let held = state.list_patches().hold("a");
        enqueue(&state, job(), begin(&state, "a"));
        set_seen(true);
        drop(held);
        flush(&state, "a");
        assert_eq!(seen_in_patches(&mut queue, id), vec![true]);
    }

    /// Every `list.patch` the queue holds, applied to a client that holds
    /// each mailbox's ids: the ids each mailbox ends with.
    fn applied(
        queue: &mut super::super::state::EventQueue,
        mut held: BTreeMap<String, BTreeSet<i64>>,
    ) -> BTreeMap<String, BTreeSet<i64>> {
        for (_, event) in queue.drain_all() {
            let Event::Patch { payload } = event else {
                continue;
            };
            let patch: ListPatch = serde_json::from_value(payload).unwrap();
            let rows = held.entry(patch.mailbox.clone()).or_default();
            for op in patch.ops {
                match op {
                    ListPatchOp::Insert { row } | ListPatchOp::Update { row } => {
                        rows.insert(row.id);
                    }
                    ListPatchOp::Remove { id, .. } => {
                        rows.remove(&id);
                    }
                    other => panic!("{other:?} in {}", patch.mailbox),
                }
            }
        }
        held.retain(|_, rows| !rows.is_empty());
        held
    }

    /// Opus F3: a settled move A to B commits, a second call moves the row on
    /// to C and hands its job over first, the settled one hands its job over
    /// after. The client that held the row in A ends with it in C only.
    #[test]
    fn list_patch_a_row_moved_on_during_a_settle_leaves_its_first_source() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO messages (account, mailbox, uid, message_id, date_sort) \
                 VALUES ('a', 'A', 1, '<m1@x>', 1700000000)",
                [],
            )
            .unwrap();
        let id = store.conn().last_insert_rowid();
        let state = state();
        let conn = super::super::state::ConnectionId(1);
        let mut queue = state.subscribe(conn);
        state.bootstrap(conn);
        let job = |from: &str, to: &str| Job {
            store: store.path().to_path_buf(),
            account: "a".to_string(),
            kind: JobKind::Move {
                destination: to.to_string(),
            },
            rows: vec![Touched {
                id,
                message_id: "<m1@x>".to_string(),
                mailbox: from.to_string(),
                ord: Some([1700000000, id]),
                thread: None,
            }],
            notes: dir.path().join("notes.md"),
        };
        let move_to = |mailbox: &str| {
            store
                .conn()
                .execute(
                    "UPDATE messages SET mailbox = ?1 WHERE id = ?2",
                    rusqlite::params![mailbox, id],
                )
                .unwrap();
        };

        let held = state.list_patches().hold("a");
        move_to("B");
        move_to("C");
        enqueue(&state, job("B", "C"), begin(&state, "a"));
        enqueue(&state, job("A", "B"), begin(&state, "a"));
        drop(held);
        flush(&state, "a");
        let client = BTreeMap::from([("A".to_string(), BTreeSet::from([id]))]);
        assert_eq!(
            applied(&mut queue, client),
            BTreeMap::from([("C".to_string(), BTreeSet::from([id]))])
        );
    }

    /// A move A to B and a move back B to A both commit before the publisher
    /// reads either job: the row is in A when both are read, so each of A's
    /// patches inserts it where it is and none removes it: a client holding
    /// a window of A would apply a `remove` as a removal above or inside it.
    #[test]
    fn list_patch_a_row_moved_out_and_back_before_the_read_is_not_removed() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO messages (account, mailbox, uid, message_id, date_sort) \
                 VALUES ('a', 'A', 1, '<m1@x>', 1700000000)",
                [],
            )
            .unwrap();
        let id = store.conn().last_insert_rowid();
        let state = state();
        let conn = super::super::state::ConnectionId(1);
        let mut queue = state.subscribe(conn);
        state.bootstrap(conn);
        let job = |from: &str, to: &str| Job {
            store: store.path().to_path_buf(),
            account: "a".to_string(),
            kind: JobKind::Move {
                destination: to.to_string(),
            },
            rows: vec![Touched {
                id,
                message_id: "<m1@x>".to_string(),
                mailbox: from.to_string(),
                ord: Some([1700000000, id]),
                thread: None,
            }],
            notes: dir.path().join("notes.md"),
        };
        let move_to = |mailbox: &str| {
            store
                .conn()
                .execute(
                    "UPDATE messages SET mailbox = ?1 WHERE id = ?2",
                    rusqlite::params![mailbox, id],
                )
                .unwrap();
        };

        let held = state.list_patches().hold("a");
        move_to("B");
        enqueue(&state, job("A", "B"), begin(&state, "a"));
        move_to("A");
        enqueue(&state, job("B", "A"), begin(&state, "a"));
        drop(held);
        flush(&state, "a");
        let patches: Vec<ListPatch> = queue
            .drain_all()
            .into_iter()
            .filter_map(|(_, event)| match event {
                Event::Patch { payload } => Some(serde_json::from_value(payload).unwrap()),
                _ => None,
            })
            .collect();
        // Each job's patch of A inserts the row where it is, and only B's
        // patch removes it: a publisher that sent nothing fails here too.
        let ops_of = |mailbox: &str| -> Vec<(&str, i64)> {
            patches
                .iter()
                .filter(|patch| patch.mailbox == mailbox)
                .flat_map(|patch| &patch.ops)
                .map(|op| match op {
                    ListPatchOp::Insert { row } => ("insert", row.id),
                    ListPatchOp::Update { row } => ("update", row.id),
                    ListPatchOp::Remove { id, .. } => ("remove", *id),
                    other => panic!("{other:?} in {patches:?}"),
                })
                .collect()
        };
        assert_eq!(
            ops_of("A"),
            vec![("insert", id), ("insert", id)],
            "A's ops in {patches:?}"
        );
        assert_eq!(ops_of("B"), vec![("remove", id)], "B's ops in {patches:?}");
    }

    /// Insert a row of account `a` into `mailbox`: its id.
    fn insert_row(store: &Store, mailbox: &str, uid: i64, subject: &str) -> i64 {
        store
            .conn()
            .execute(
                "INSERT INTO messages (account, mailbox, uid, message_id, date_sort, subject) \
                 VALUES ('a', ?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    mailbox,
                    uid,
                    format!("<{mailbox}-{uid}@x>"),
                    1_700_000_000 + uid,
                    subject
                ],
            )
            .unwrap();
        store.conn().last_insert_rowid()
    }

    fn listed(
        store: &Store,
        id: i64,
        mailbox: &str,
        change: crate::sync::ListedChange,
    ) -> crate::sync::Listed {
        let message_id = store
            .conn()
            .query_row(
                "SELECT message_id FROM messages WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .unwrap_or_else(|_| format!("<gone-{id}@x>"));
        crate::sync::Listed {
            id,
            message_id,
            mailbox: mailbox.to_string(),
            change,
            thread: None,
        }
    }

    /// Every `list.patch` and every `conversation.patch` the queue holds,
    /// each kind in publication order.
    fn both_in(
        queue: &mut super::super::state::EventQueue,
    ) -> (Vec<ListPatch>, Vec<ConversationPatch>) {
        let mut flat = Vec::new();
        let mut conversations = Vec::new();
        for (_, event) in queue.drain_all() {
            match event {
                Event::Patch { payload } => flat.push(serde_json::from_value(payload).unwrap()),
                Event::ConversationPatch { payload } => {
                    conversations.push(serde_json::from_value(payload).unwrap())
                }
                _ => {}
            }
        }
        (flat, conversations)
    }

    /// The mailboxes of `patches`, each of which must be one `reset`.
    fn conversation_resets(patches: &[ConversationPatch]) -> Vec<&str> {
        patches
            .iter()
            .map(|patch| {
                assert_eq!(patch.ops, vec![ConversationPatchOp::Reset], "{patch:?}");
                patch.mailbox.as_str()
            })
            .collect()
    }

    /// Every `list.patch` the queue holds, in publication order.
    fn patches_in(queue: &mut super::super::state::EventQueue) -> Vec<ListPatch> {
        queue
            .drain_all()
            .into_iter()
            .filter_map(|(_, event)| match event {
                Event::Patch { payload } => Some(serde_json::from_value(payload).unwrap()),
                _ => None,
            })
            .collect()
    }

    /// A patch's ops as `(op, id)`: `reset` with id 0.
    fn op_names(patch: &ListPatch) -> Vec<(&'static str, i64)> {
        patch
            .ops
            .iter()
            .map(|op| match op {
                ListPatchOp::Insert { row } => ("insert", row.id),
                ListPatchOp::Update { row } => ("update", row.id),
                ListPatchOp::Remove { id, .. } => ("remove", *id),
                ListPatchOp::Reset => ("reset", 0),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    /// Each patch as `(mailbox, total, ops)`, ops as [`op_names`] gives them.
    type Summary<'a> = Vec<(&'a str, u64, Vec<(&'static str, i64)>)>;

    fn summary(patches: &[ListPatch]) -> Summary<'_> {
        patches
            .iter()
            .map(|patch| (patch.mailbox.as_str(), patch.total, op_names(patch)))
            .collect()
    }

    /// D3e: one sync pass's changes (new mail in two mailboxes, the server's
    /// flags on a row, a prune) are one `list.patch` per mailbox: inserts with
    /// their rows, the update, the remove at the `ord` the row had, and the
    /// mailbox's total after the pass.
    #[test]
    fn list_patch_a_sync_pass_publishes_its_inserts_updates_and_removes() {
        use crate::sync::{ListedChange, ListedChanges};
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let reflagged = insert_row(&store, "inbox", 1, "kept");
        let pruned = insert_row(&store, "inbox", 2, "pruned");
        let pruned_ord = [1_700_000_002, pruned];
        let pruned_listed = listed(
            &store,
            pruned,
            "inbox",
            ListedChange::Removed { ord: pruned_ord },
        );
        let new_inbox = insert_row(&store, "inbox", 3, "new");
        let new_archive = insert_row(&store, "archive", 9, "filed");
        // Deleted after the inserts, so SQLite does not hand its rowid on.
        store
            .conn()
            .execute("DELETE FROM messages WHERE id = ?1", [pruned])
            .unwrap();
        store
            .conn()
            .execute(
                "UPDATE messages SET flags = '\\Seen' WHERE id = ?1",
                [reflagged],
            )
            .unwrap();
        let changes = ListedChanges {
            rows: vec![
                listed(&store, new_inbox, "inbox", ListedChange::Inserted),
                listed(&store, new_archive, "archive", ListedChange::Inserted),
                listed(&store, reflagged, "inbox", ListedChange::Updated),
                pruned_listed,
            ],
            resets: Vec::new(),
            marked: Vec::new(),
        };
        let jobs = listed_jobs(
            store.path().to_path_buf(),
            dir.path().join("notes.md"),
            "a",
            changes,
        );
        let state = state();
        let conn = super::super::state::ConnectionId(1);
        let mut queue = state.subscribe(conn);
        state.bootstrap(conn);
        enqueue_batch(&state, jobs, begin(&state, "a"));
        flush(&state, "a");

        let patches = patches_in(&mut queue);
        let by_mailbox = summary(&patches);
        assert_eq!(
            by_mailbox,
            vec![
                (
                    "inbox",
                    2,
                    vec![
                        ("insert", new_inbox),
                        ("update", reflagged),
                        ("remove", pruned)
                    ]
                ),
                ("archive", 1, vec![("insert", new_archive)]),
            ]
        );
        let inbox = &patches[0];
        assert!(inbox.ops.contains(&ListPatchOp::Remove {
            id: pruned,
            ord: pruned_ord
        }));
        let seen = inbox.ops.iter().find_map(|op| match op {
            ListPatchOp::Update { row } if row.id == reflagged => Some(row.flags.seen),
            _ => None,
        });
        assert_eq!(seen, Some(true), "the update carries the server's flags");
    }

    /// D3i on D3g: a window of Sent read between the commit of a send's Sent
    /// copy and the publish of its insert holds the copy and answers
    /// `unsettled`, so the client reads again at that insert instead of
    /// shifting its window a second time. The read runs in a listener heard
    /// before the daemon's, right after the commit, where the change must
    /// already count as begun.
    #[test]
    fn list_patch_a_window_read_between_a_sent_copy_and_its_patch_is_unsettled() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().join("data");
        let account_dir = root.join("accounts").join("a");
        std::fs::create_dir_all(&account_dir).unwrap();
        let store = Store::open(account_dir.join("store.sqlite3")).unwrap();
        let blobs = crate::store::BlobStore::new(account_dir.join("blobs"));
        let state = state();
        let reads = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&reads);
        let watched = Arc::downgrade(&state);
        let probe: Arc<crate::sync::listeners::Listener> =
            Arc::new(move |path: &std::path::Path, _| {
                let state = watched.upgrade().expect("the state outlives the send");
                let mark = Mark::before(&state, "a");
                let reader = crate::store::pool::read_store(path).unwrap();
                let window = crate::store::window::list_window(
                    &reader,
                    "a",
                    "sent",
                    crate::store::window::Anchor::Start,
                    0,
                    10,
                )
                .unwrap();
                lock(&sink).push((window.rows.len(), mark.unsettled()));
            });
        crate::sync::listeners::listen(&root, &probe);
        listen(&state, &root);

        let raw = b"From: a@example.com\r\nTo: b@example.com\r\nSubject: Re: hi\r\n\
                    Date: Wed, 21 Oct 2026 20:12:00 +0000\r\nMessage-ID: <sent@x>\r\n\r\nbody\r\n";
        crate::outbox::ingest_sent_copy(&store, &blobs, "a", "sent", raw, "<sent@x>", None)
            .unwrap();
        flush(&state, "a");

        assert_eq!(
            *lock(&reads),
            vec![(1, true)],
            "the read holds the Sent copy and its patch is still to come"
        );
        assert!(
            !Mark::before(&state, "a").unsettled(),
            "the change is done once its patch is out"
        );
    }

    /// D3e: a pass that changed rows it does not name (a UIDVALIDITY reset's
    /// unbinding) gives that mailbox one `reset`, whatever rows it also names
    /// there, and leaves the other mailboxes their row ops.
    #[test]
    fn list_patch_a_sync_reset_is_one_reset_of_its_mailbox() {
        use crate::sync::{ListedChange, ListedChanges};
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let rebound = insert_row(&store, "sent", 11, "rebound");
        let new_inbox = insert_row(&store, "inbox", 1, "new");
        let changes = ListedChanges {
            rows: vec![
                listed(&store, rebound, "sent", ListedChange::Updated),
                listed(&store, new_inbox, "inbox", ListedChange::Inserted),
            ],
            resets: vec!["sent".to_string()],
            marked: Vec::new(),
        };
        let jobs = listed_jobs(
            store.path().to_path_buf(),
            dir.path().join("notes.md"),
            "a",
            changes,
        );
        let patches = read_jobs(&store, &jobs).unwrap();
        let by_mailbox = summary(&patches);
        assert_eq!(
            by_mailbox,
            vec![
                ("sent", 1, vec![("reset", 0)]),
                ("inbox", 1, vec![("insert", new_inbox)]),
            ]
        );
    }

    /// D3i: a batch whose store the publisher cannot open still publishes,
    /// a `reset` of each mailbox its jobs name (a move's destination among
    /// them, a re-thread's mailbox not, since it changes no flat row), and
    /// for a rollback that names none, of every mailbox the account lists:
    /// a client trusting `list.patch.complete` reads again instead of
    /// keeping the list the batch changed. Each carries the total the state
    /// last told the clients, and the change still ends.
    #[test]
    fn list_patch_a_batch_on_a_store_it_cannot_open_resets_its_mailboxes() {
        use super::super::state::{AccountSeed, ConnectionId, InstanceId, MailboxSeed};
        let dir = tempfile::TempDir::new().unwrap();
        // A store under a regular file: no open, nor a rebuild, can reach it.
        let blocker = dir.path().join("accounts");
        std::fs::write(&blocker, b"a file where the account directory goes").unwrap();
        let unreadable = blocker.join("store.sqlite3");
        assert!(crate::store::pool::read_store(&unreadable).is_err());
        let seed = |slug: &str| MailboxSeed {
            role: slug.to_string(),
            slug: slug.to_string(),
            label: slug.to_string(),
            server: Some(slug.to_string()),
            policy: Default::default(),
        };
        let state = Arc::new(CanonicalState::new(
            InstanceId::new("list-patch"),
            vec![AccountSeed {
                name: "a".to_string(),
                mailboxes: vec![seed("inbox"), seed("archive"), seed("sent")],
            }],
        ));
        let conn = ConnectionId(1);
        let mut queue = state.subscribe(conn);
        state.bootstrap(conn);
        let job = |kind: JobKind, mailbox: &str| Job {
            store: unreadable.clone(),
            account: "a".to_string(),
            kind,
            rows: vec![Touched {
                id: 7,
                message_id: "<m7@x>".to_string(),
                mailbox: mailbox.to_string(),
                ord: None,
                thread: None,
            }],
            notes: dir.path().join("notes.md"),
        };

        let batch = vec![
            job(JobKind::Update, "sent"),
            job(JobKind::Rethread, "junk"),
            job(
                JobKind::Move {
                    destination: "archive".to_string(),
                },
                "inbox",
            ),
        ];
        enqueue_batch(&state, batch, begin(&state, "a"));
        flush(&state, "a");
        let (flat, conversations) = both_in(&mut queue);
        assert_eq!(
            summary(&flat),
            vec![
                ("sent", 0, vec![("reset", 0)]),
                ("inbox", 0, vec![("reset", 0)]),
                ("archive", 0, vec![("reset", 0)]),
            ]
        );
        // D3j: a conversation spans mailboxes, so every mailbox the account
        // lists, then a mailbox only the batch names (the re-thread's).
        assert_eq!(
            conversation_resets(&conversations),
            vec!["inbox", "archive", "sent", "junk"]
        );

        let rollback = Job {
            kind: JobKind::ResetAll,
            rows: Vec::new(),
            ..job(JobKind::Update, "inbox")
        };
        enqueue(&state, rollback, begin(&state, "a"));
        flush(&state, "a");
        let (flat, conversations) = both_in(&mut queue);
        assert_eq!(
            summary(&flat),
            vec![
                ("inbox", 0, vec![("reset", 0)]),
                ("archive", 0, vec![("reset", 0)]),
                ("sent", 0, vec![("reset", 0)]),
            ]
        );
        assert_eq!(
            conversation_resets(&conversations),
            vec!["inbox", "archive", "sent"]
        );
        assert!(
            !Mark::before(&state, "a").unsettled(),
            "the changes are done once their resets are out"
        );
    }

    /// D3i: a batch whose store opens but whose rows do not read (the pooled
    /// connection finds no `messages` table, renamed under it by a raw
    /// connection) publishes the same `reset`s as a store that does not
    /// open, and the change still ends. The batch's `conversation.patch`
    /// fails on the same read and publishes the same conversation resets
    /// (D3j).
    #[test]
    fn list_patch_a_batch_whose_read_fails_on_an_open_store_resets_its_mailboxes() {
        use super::super::state::{AccountSeed, ConnectionId, InstanceId, MailboxSeed};
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("store.sqlite3");
        let pool = crate::store::pool::ReadPool::open(&path, 1).unwrap();
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("ALTER TABLE messages RENAME TO messages_gone")
            .unwrap();
        assert!(crate::store::pool::read_store(&path).is_ok());
        let seed = |slug: &str| MailboxSeed {
            role: slug.to_string(),
            slug: slug.to_string(),
            label: slug.to_string(),
            server: Some(slug.to_string()),
            policy: Default::default(),
        };
        let state = Arc::new(CanonicalState::new(
            InstanceId::new("list-patch"),
            vec![AccountSeed {
                name: "a".to_string(),
                mailboxes: vec![seed("inbox"), seed("archive"), seed("sent")],
            }],
        ));
        let conn = ConnectionId(1);
        let mut queue = state.subscribe(conn);
        state.bootstrap(conn);
        let job = |kind: JobKind, mailbox: &str| Job {
            store: path.clone(),
            account: "a".to_string(),
            kind,
            rows: vec![Touched {
                id: 7,
                message_id: "<m7@x>".to_string(),
                mailbox: mailbox.to_string(),
                ord: None,
                thread: None,
            }],
            notes: dir.path().join("notes.md"),
        };

        let batch = vec![
            job(JobKind::Update, "sent"),
            job(JobKind::Rethread, "junk"),
            job(
                JobKind::Move {
                    destination: "archive".to_string(),
                },
                "inbox",
            ),
        ];
        enqueue_batch(&state, batch, begin(&state, "a"));
        flush(&state, "a");
        let (flat, conversations) = both_in(&mut queue);
        assert_eq!(
            summary(&flat),
            vec![
                ("sent", 0, vec![("reset", 0)]),
                ("inbox", 0, vec![("reset", 0)]),
                ("archive", 0, vec![("reset", 0)]),
            ]
        );
        // D3j: a conversation spans mailboxes, so every mailbox the account
        // lists, then a mailbox only the batch names (the re-thread's).
        assert_eq!(
            conversation_resets(&conversations),
            vec!["inbox", "archive", "sent", "junk"]
        );
        assert!(
            !Mark::before(&state, "a").unsettled(),
            "the change is done once its resets are out"
        );
        drop(pool);
    }

    /// D3i: a batch whose publisher fails to start still publishes, on the
    /// thread that handed it over, a `reset` of each mailbox its jobs name,
    /// and (D3j) a conversation `reset` of every mailbox the account lists,
    /// and its change ends; the next batch starts a publisher again.
    #[test]
    fn list_patch_a_batch_whose_publisher_fails_to_start_resets_its_mailboxes() {
        use super::super::state::{AccountSeed, ConnectionId, InstanceId, MailboxSeed};
        let dir = tempfile::TempDir::new().unwrap();
        // A store under a regular file, so the publisher once started reads
        // nothing either and publishes the same resets.
        let blocker = dir.path().join("accounts");
        std::fs::write(&blocker, b"a file where the account directory goes").unwrap();
        let unreadable = blocker.join("store.sqlite3");
        let seed = |slug: &str| MailboxSeed {
            role: slug.to_string(),
            slug: slug.to_string(),
            label: slug.to_string(),
            server: Some(slug.to_string()),
            policy: Default::default(),
        };
        let state = Arc::new(CanonicalState::new(
            InstanceId::new("list-patch"),
            vec![AccountSeed {
                name: "a".to_string(),
                mailboxes: vec![seed("inbox"), seed("archive")],
            }],
        ));
        let conn = ConnectionId(1);
        let mut queue = state.subscribe(conn);
        state.bootstrap(conn);
        let moved = Job {
            store: unreadable,
            account: "a".to_string(),
            kind: JobKind::Move {
                destination: "archive".to_string(),
            },
            rows: vec![Touched {
                id: 7,
                message_id: "<m7@x>".to_string(),
                mailbox: "inbox".to_string(),
                ord: None,
                thread: None,
            }],
            notes: dir.path().join("notes.md"),
        };
        let resets = vec![
            ("inbox", 0, vec![("reset", 0)]),
            ("archive", 0, vec![("reset", 0)]),
        ];

        state
            .list_patches()
            .refuse_start
            .store(true, Ordering::SeqCst);
        enqueue(&state, moved.clone(), begin(&state, "a"));
        let (flat, conversations) = both_in(&mut queue);
        assert_eq!(summary(&flat), resets);
        assert_eq!(
            conversation_resets(&conversations),
            vec!["inbox", "archive"]
        );
        assert!(
            !Mark::before(&state, "a").unsettled(),
            "the change is done once its resets are out"
        );

        state
            .list_patches()
            .refuse_start
            .store(false, Ordering::SeqCst);
        enqueue(&state, moved, begin(&state, "a"));
        flush(&state, "a");
        let (flat, conversations) = both_in(&mut queue);
        assert_eq!(summary(&flat), resets);
        assert_eq!(
            conversation_resets(&conversations),
            vec!["inbox", "archive"]
        );
    }

    /// D3e: the record of a pass that lands more rows in one mailbox than a
    /// patch carries keeps none of that mailbox's rows, and publishes exactly
    /// one `reset` of it with its total; a second mailbox under the limit
    /// still gets its inserts.
    #[test]
    fn list_patch_a_pass_past_the_limit_holds_a_bounded_record_and_publishes_one_reset() {
        use crate::sync::{ListedChange, ObservationSink};
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let sink = ObservationSink::default();
        let bulk = LIST_PATCH_MAX_OPS as i64 + 50;
        let mut few = Vec::new();
        for uid in 0..bulk {
            let id = insert_row(&store, "inbox", uid, "bulk");
            sink.push_listed(listed(&store, id, "inbox", ListedChange::Inserted));
            // The second mailbox's rows arrive between the first's.
            if uid % 100 == 0 {
                let id = insert_row(&store, "sent", uid, "few");
                sink.push_listed(listed(&store, id, "sent", ListedChange::Inserted));
                few.push(id);
            }
        }
        let changes = sink.take_listed();
        assert_eq!(changes.resets, vec!["inbox".to_string()]);
        assert!(
            changes.rows.iter().all(|listed| listed.mailbox == "sent"),
            "the record keeps no inbox row: {} rows",
            changes.rows.len()
        );
        assert_eq!(changes.rows.len(), few.len());

        let jobs = listed_jobs(
            store.path().to_path_buf(),
            dir.path().join("notes.md"),
            "a",
            changes,
        );
        let state = state();
        let conn = super::super::state::ConnectionId(1);
        let mut queue = state.subscribe(conn);
        state.bootstrap(conn);
        enqueue_batch(&state, jobs, begin(&state, "a"));
        flush(&state, "a");

        let patches = patches_in(&mut queue);
        assert_eq!(
            summary(&patches),
            vec![
                ("inbox", bulk as u64, vec![("reset", 0)]),
                (
                    "sent",
                    few.len() as u64,
                    few.iter().map(|&id| ("insert", id)).collect::<Vec<_>>()
                ),
            ]
        );
        // The sink starts the next pass empty, its count per mailbox too.
        assert!(sink.take_listed().is_empty());
        let id = insert_row(&store, "inbox", bulk, "next pass");
        sink.push_listed(listed(&store, id, "inbox", ListedChange::Inserted));
        assert_eq!(sink.take_listed().rows.len(), 1);
    }

    /// The bound's edge: a pass naming exactly [`LIST_PATCH_MAX_OPS`] rows of
    /// a mailbox keeps every one of them and records no reset, and the row
    /// after them turns the mailbox into a reset holding none.
    #[test]
    fn list_patch_a_pass_at_the_limit_keeps_its_rows_and_the_next_row_resets() {
        use crate::sync::{ListedChange, ObservationSink};
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let ids: Vec<i64> = (0..=LIST_PATCH_MAX_OPS as i64)
            .map(|uid| insert_row(&store, "inbox", uid, "edge"))
            .collect();
        let (at_limit, past) = ids.split_at(LIST_PATCH_MAX_OPS);

        let sink = ObservationSink::default();
        for &id in at_limit {
            sink.push_listed(listed(&store, id, "inbox", ListedChange::Inserted));
        }
        let changes = sink.take_listed();
        assert!(changes.resets.is_empty(), "{:?}", changes.resets);
        assert_eq!(
            changes.rows.iter().map(|row| row.id).collect::<Vec<_>>(),
            at_limit,
            "every row at the limit is kept"
        );

        for &id in at_limit.iter().chain(past) {
            sink.push_listed(listed(&store, id, "inbox", ListedChange::Inserted));
        }
        let changes = sink.take_listed();
        assert_eq!(changes.resets, vec!["inbox".to_string()]);
        assert!(
            changes.rows.is_empty(),
            "one row past the limit keeps none: {} rows",
            changes.rows.len()
        );
    }

    /// D3e: a pass that lands more rows in a mailbox than a patch carries, or
    /// rows whose JSON passes 64 kB, publishes one `reset` for that mailbox
    /// and no event per row; a mailbox under both limits keeps its inserts.
    #[test]
    fn list_patch_a_sync_batch_past_the_limits_is_one_reset_per_mailbox() {
        use crate::sync::{ListedChange, ListedChanges};
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let mut rows = Vec::new();
        for uid in 0..=LIST_PATCH_MAX_OPS as i64 {
            let id = insert_row(&store, "inbox", uid, "bulk");
            rows.push(listed(&store, id, "inbox", ListedChange::Inserted));
        }
        let long = "s".repeat(1_000);
        for uid in 0..100 {
            let id = insert_row(&store, "archive", uid, &long);
            rows.push(listed(&store, id, "archive", ListedChange::Inserted));
        }
        let few: Vec<i64> = (0..3)
            .map(|uid| insert_row(&store, "sent", uid, "few"))
            .collect();
        for &id in &few {
            rows.push(listed(&store, id, "sent", ListedChange::Inserted));
        }
        let jobs = listed_jobs(
            store.path().to_path_buf(),
            dir.path().join("notes.md"),
            "a",
            ListedChanges {
                rows,
                resets: Vec::new(),
                marked: Vec::new(),
            },
        );
        let state = state();
        let conn = super::super::state::ConnectionId(1);
        let mut queue = state.subscribe(conn);
        state.bootstrap(conn);
        enqueue_batch(&state, jobs, begin(&state, "a"));
        flush(&state, "a");

        let patches = patches_in(&mut queue);
        let by_mailbox = summary(&patches);
        assert_eq!(
            by_mailbox,
            vec![
                ("inbox", LIST_PATCH_MAX_OPS as u64 + 1, vec![("reset", 0)]),
                ("archive", 100, vec![("reset", 0)]),
                (
                    "sent",
                    3,
                    few.iter().map(|&id| ("insert", id)).collect::<Vec<_>>()
                ),
            ]
        );
    }

    /// Ops whose JSON passes 64 kB are one `reset`, under 200 ops.
    #[test]
    fn list_patch_past_64_kb_is_one_reset() {
        let long = "s".repeat(LIST_PATCH_MAX_BYTES / 10);
        let ops: Vec<ListPatchOp> = (0..10)
            .map(|id| ListPatchOp::Update {
                row: row(id, long.clone()),
            })
            .collect();
        assert!(serde_json::to_vec(&ops).unwrap().len() > LIST_PATCH_MAX_BYTES);
        assert_eq!(capped(ops), vec![ListPatchOp::Reset]);

        let fits: Vec<ListPatchOp> = (0..9)
            .map(|id| ListPatchOp::Update {
                row: row(id, long.clone()),
            })
            .collect();
        assert!(serde_json::to_vec(&fits).unwrap().len() <= LIST_PATCH_MAX_BYTES);
        assert_eq!(capped(fits.clone()), fits);
    }

    /// A held conversation list: each mailbox's rows as
    /// `message.list_conversations` streams them.
    pub(crate) type Held = BTreeMap<String, Vec<mp_protocol::listing::ConversationRow>>;

    const CONVERSATION_MAILBOXES: [&str; 3] = ["inbox", "Later", "archive"];

    fn fresh_conversations(store: &Store, notes: &std::path::Path) -> Held {
        let marks = NoteMarks::load(notes);
        CONVERSATION_MAILBOXES
            .iter()
            .map(|mb| {
                let rows = super::super::methods::message::listed_conversation_rows(
                    store, "a", mb, &marks,
                );
                (mb.to_string(), rows)
            })
            .collect()
    }

    /// Apply `patches` as `docs/daemon-protocol.md` says: a `set` drops the
    /// held rows of its key and places each row by `ord`, a `remove` drops
    /// them. The number of resets.
    pub(crate) fn apply_conversations(held: &mut Held, patches: Vec<ConversationPatch>) -> usize {
        let ord = |row: &mp_protocol::listing::ConversationRow| row.ord.expect("an ord");
        let mut resets = 0;
        for patch in patches {
            let rows = held.entry(patch.mailbox.clone()).or_default();
            for op in patch.ops {
                match op {
                    ConversationPatchOp::Remove { thread_id } => {
                        rows.retain(|row| row.thread_id != thread_id);
                    }
                    ConversationPatchOp::Set {
                        thread_id,
                        rows: set,
                    } => {
                        rows.retain(|row| row.thread_id != thread_id);
                        for row in set {
                            let at = rows
                                .iter()
                                .position(|r| ord(r) < ord(&row))
                                .unwrap_or(rows.len());
                            rows.insert(at, row);
                        }
                    }
                    ConversationPatchOp::Reset | ConversationPatchOp::Unknown => resets += 1,
                }
            }
        }
        resets
    }

    /// Ingest `<id>` into `mailbox` under `uid`, a reply to `<parent>` when
    /// one is named: the listed changes the sync engine records for it.
    fn ingest_listed(
        store: &Store,
        blobs: &crate::store::BlobStore,
        mailbox: &str,
        uid: i64,
        id: &str,
        parent: Option<&str>,
        day: u32,
    ) -> Vec<crate::sync::Listed> {
        let reply = parent
            .map(|p| format!("In-Reply-To: <{p}>\r\nReferences: <{p}>\r\n"))
            .unwrap_or_default();
        let raw = format!(
            "From: Friend <friend@ok.example>\r\nTo: a@example.com\r\nSubject: {id}\r\n\
             Message-ID: <{id}>\r\n{reply}Date: {:02} Oct 2026 10:00:00 +0000\r\n\r\nbody\r\n",
            day
        );
        let email = crate::parse::parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap();
        let outcome = crate::ingest::ingest_message(
            store,
            blobs,
            &crate::ingest::IngestInput {
                account: "a",
                mailbox,
                uid,
                email: &email,
                raw: Some(raw.as_bytes()),
            },
        )
        .unwrap();
        let mut listed = vec![crate::sync::Listed {
            id: outcome.row_id,
            message_id: outcome.message_id.clone(),
            mailbox: mailbox.to_string(),
            change: if outcome.inserted {
                crate::sync::ListedChange::Inserted
            } else {
                crate::sync::ListedChange::Updated
            },
            thread: None,
        }];
        for moved in &outcome.rethreaded {
            listed.push(crate::sync::Listed {
                id: moved.id,
                message_id: moved.message_id.clone(),
                mailbox: moved.mailbox.clone(),
                change: crate::sync::ListedChange::Rethreaded,
                thread: Some(moved.from.clone()),
            });
        }
        listed
    }

    /// The rows a prune of `uids` from `mailbox` deleted, as the engine lists them.
    fn prune_listed(
        store: &Store,
        blobs: &crate::store::BlobStore,
        mailbox: &str,
        uids: &[i64],
    ) -> Vec<crate::sync::Listed> {
        crate::ingest::prune_vanished_rows(store, blobs, "a", mailbox, uids)
            .into_iter()
            .map(|pruned| crate::sync::Listed {
                id: pruned.row.id,
                message_id: pruned.row.message_id,
                mailbox: mailbox.to_string(),
                change: crate::sync::ListedChange::Removed { ord: pruned.ord },
                thread: Some(pruned.thread),
            })
            .collect()
    }

    /// D3h: a seeded sequence of sync passes over threads that span three
    /// mailboxes (new mail, a reply joining a thread from another mailbox,
    /// the server's flags on a member, a parent arriving after its replies,
    /// which merges their thread into its own, prunes that leave a thread
    /// and that empty it) publishes conversation patches that, applied to
    /// the lists held before, end on a fresh listing of every mailbox.
    #[test]
    fn conversation_patch_a_sync_sequence_equals_a_fresh_listing() {
        use crate::sync::{Listed, ListedChanges};
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = crate::store::BlobStore::new(dir.path().join("blobs"));
        let notes = dir.path().join("notes.md");
        // A thread across the three mailboxes, two orphans whose parent the
        // store does not hold yet, and conversations of one.
        ingest_listed(&store, &blobs, "inbox", 1, "t1r@x", None, 10);
        ingest_listed(&store, &blobs, "Later", 1, "t1a@x", Some("t1r@x"), 11);
        ingest_listed(&store, &blobs, "archive", 1, "t1b@x", Some("t1a@x"), 12);
        ingest_listed(&store, &blobs, "inbox", 2, "o2@x", Some("p@x"), 13);
        ingest_listed(&store, &blobs, "archive", 2, "o3@x", Some("o2@x"), 14);
        ingest_listed(&store, &blobs, "inbox", 3, "s0@x", None, 5);
        ingest_listed(&store, &blobs, "Later", 2, "l0@x", None, 6);
        let mut held = fresh_conversations(&store, &notes);
        assert!(
            held["Later"].iter().any(|row| row.count == 3),
            "the seeded thread spans mailboxes: {:#?}",
            held["Later"]
        );

        /// A named change of the sequence, answering the rows it listed.
        type Step<'a> = (&'static str, Box<dyn Fn() -> Vec<Listed> + 'a>);
        let seen = crate::types::MessageFlags {
            seen: true,
            ..Default::default()
        };
        let mut rethreads = 0;
        let mut steps: Vec<Step<'_>> = Vec::new();
        steps.push((
            "new mail and a reply joining the thread from another mailbox",
            Box::new(|| {
                let mut rows = ingest_listed(&store, &blobs, "inbox", 4, "s1@x", None, 20);
                rows.extend(ingest_listed(
                    &store,
                    &blobs,
                    "Later",
                    3,
                    "t1c@x",
                    Some("t1b@x"),
                    21,
                ));
                rows
            }),
        ));
        steps.push((
            "the server's read flag on a member",
            Box::new(|| {
                crate::ingest::apply_flags(&store, "a", "inbox", vec![(1, seen)])
                    .changed
                    .into_iter()
                    .map(|row| Listed {
                        id: row.id,
                        message_id: row.message_id,
                        mailbox: "inbox".to_string(),
                        change: crate::sync::ListedChange::Updated,
                        thread: None,
                    })
                    .collect()
            }),
        ));
        steps.push((
            "a parent arriving after its replies, itself a reply into the thread",
            Box::new(|| ingest_listed(&store, &blobs, "archive", 3, "p@x", Some("t1r@x"), 22)),
        ));
        steps.push((
            "prunes that leave a thread and empty a conversation of one",
            Box::new(|| {
                let mut rows = prune_listed(&store, &blobs, "Later", &[1]);
                rows.extend(prune_listed(&store, &blobs, "inbox", &[4]));
                rows
            }),
        ));
        steps.push((
            "prunes that take a thread's last member out of a mailbox",
            Box::new(|| {
                let mut rows = prune_listed(&store, &blobs, "Later", &[3]);
                rows.extend(prune_listed(&store, &blobs, "archive", &[1]));
                rows
            }),
        ));
        let mut mismatches = Vec::new();
        let mut resets = 0;
        for (label, step) in &steps {
            let rows = step();
            rethreads += rows
                .iter()
                .filter(|row| row.change == crate::sync::ListedChange::Rethreaded)
                .count();
            let jobs = listed_jobs(
                store.path().to_path_buf(),
                notes.clone(),
                "a",
                ListedChanges {
                    rows,
                    resets: Vec::new(),
                    marked: Vec::new(),
                },
            );
            let patches = read_conversations(&store, &jobs).unwrap();
            resets += apply_conversations(&mut held, patches);
            let fresh = fresh_conversations(&store, &notes);
            for mb in CONVERSATION_MAILBOXES {
                if held[mb] != fresh[mb] {
                    mismatches.push(format!(
                        "{label}: {mb}\n  held  {:#?}\n  fresh {:#?}",
                        held[mb], fresh[mb]
                    ));
                }
            }
        }
        assert!(rethreads > 0, "a step re-threads stored rows");
        assert_eq!(resets, 0, "no step here is past the limits");
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    }

    /// D3h: a stored row without a thread, as an older build left one, is
    /// its own conversation keyed by its Message-ID. Ingested again once its
    /// parent is stored, it joins the parent's thread, and the patch removes
    /// the old key from its mailbox and sets the joined thread everywhere.
    #[test]
    fn conversation_patch_a_row_given_a_thread_on_reingest_leaves_its_own_key() {
        use crate::sync::ListedChanges;
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = crate::store::BlobStore::new(dir.path().join("blobs"));
        let notes = dir.path().join("notes.md");
        ingest_listed(&store, &blobs, "inbox", 1, "root@x", None, 10);
        ingest_listed(&store, &blobs, "archive", 1, "reply@x", Some("root@x"), 11);
        ingest_listed(&store, &blobs, "archive", 2, "lone@x", None, 9);
        store
            .conn()
            .execute(
                "UPDATE messages SET thread_id = NULL WHERE message_id = '<reply@x>'",
                [],
            )
            .unwrap();
        let mut held = fresh_conversations(&store, &notes);
        assert!(
            held["archive"]
                .iter()
                .any(|row| row.thread_id == "<reply@x>" && row.count == 1),
            "the unthreaded row is its own conversation: {:#?}",
            held["archive"]
        );

        let rows = ingest_listed(&store, &blobs, "archive", 1, "reply@x", Some("root@x"), 11);
        let jobs = listed_jobs(
            store.path().to_path_buf(),
            notes.clone(),
            "a",
            ListedChanges {
                rows,
                resets: Vec::new(),
                marked: Vec::new(),
            },
        );
        let patches = read_conversations(&store, &jobs).unwrap();
        assert_eq!(apply_conversations(&mut held, patches), 0);
        let fresh = fresh_conversations(&store, &notes);
        assert_eq!(held, fresh);
        assert!(
            fresh["archive"]
                .iter()
                .all(|row| row.thread_id != "<reply@x>"),
            "the row left its own key: {:#?}",
            fresh["archive"]
        );
        assert_eq!(fresh["inbox"][0].count, 2, "{:#?}", fresh["inbox"]);
    }

    /// D3h after D3e's fix pass: a sync pass that names more than
    /// [`LIST_PATCH_MAX_OPS`] rows of one mailbox drops them and resets that
    /// mailbox's flat list. One of the dropped rows is a reply joining a
    /// thread whose other members sit in two other mailboxes, so the
    /// conversation patch cannot be read from the rows kept: every mailbox
    /// gets a conversation `reset`, and none a `set` or a `remove`. The held
    /// lists, read again where reset, end on a fresh listing.
    #[test]
    fn conversation_patch_a_pass_past_the_limit_resets_every_mailbox() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = crate::store::BlobStore::new(dir.path().join("blobs"));
        let notes = dir.path().join("notes.md");
        ingest_listed(&store, &blobs, "inbox", 1, "t1r@x", None, 10);
        ingest_listed(&store, &blobs, "Later", 1, "t1a@x", Some("t1r@x"), 11);
        ingest_listed(&store, &blobs, "archive", 1, "t1b@x", Some("t1a@x"), 12);
        ingest_listed(&store, &blobs, "archive", 2, "a0@x", None, 5);
        let mut held = fresh_conversations(&store, &notes);

        // The pass: the server's read flag on a conversation of one in the
        // archive, kept, then more new Inbox rows than a patch carries, the
        // first a reply into the thread, dropped.
        let sink = crate::sync::ObservationSink::default();
        let seen = crate::types::MessageFlags {
            seen: true,
            ..Default::default()
        };
        for row in crate::ingest::apply_flags(&store, "a", "archive", vec![(2, seen)]).changed {
            sink.push_listed(crate::sync::Listed {
                id: row.id,
                message_id: row.message_id,
                mailbox: "archive".to_string(),
                change: crate::sync::ListedChange::Updated,
                thread: None,
            });
        }
        let past = LIST_PATCH_MAX_OPS as i64 + 1;
        for uid in 2..=past + 1 {
            let parent = (uid == 2).then_some("t1b@x");
            let id = format!("bulk{uid}@x");
            for listed in ingest_listed(&store, &blobs, "inbox", uid, &id, parent, 20) {
                sink.push_listed(listed);
            }
        }
        let changes = sink.take_listed();
        assert_eq!(changes.resets, vec!["inbox".to_string()]);
        assert!(changes.rows.iter().all(|row| row.mailbox == "archive"));

        let jobs = listed_jobs(store.path().to_path_buf(), notes.clone(), "a", changes);
        let patches = read_conversations(&store, &jobs).unwrap();
        let mut reset: Vec<&str> = Vec::new();
        for patch in &patches {
            assert_eq!(
                patch.ops,
                vec![ConversationPatchOp::Reset],
                "{}: only a reset",
                patch.mailbox
            );
            reset.push(&patch.mailbox);
        }
        for mb in CONVERSATION_MAILBOXES {
            assert!(reset.contains(&mb), "{mb} reset: {reset:?}");
        }
        let fresh = fresh_conversations(&store, &notes);
        for mb in reset {
            held.insert(mb.to_string(), fresh[mb].clone());
        }
        assert_eq!(held, fresh);
        assert!(
            fresh["Later"].iter().any(|row| row.count == 4),
            "the dropped reply joined the thread: {:#?}",
            fresh["Later"]
        );
    }
}
