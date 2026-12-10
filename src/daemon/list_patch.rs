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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex, Weak};

use anyhow::Result;
use mp_protocol::listing::{
    ListFlags, ListPatch, ListPatchOp, ListRow, LIST_PATCH_MAX_BYTES, LIST_PATCH_MAX_OPS,
};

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

/// What a user action did to the rows a [`Job`] names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobKind {
    /// A read or flag change: the rows stay where they are.
    Update,
    /// A delete.
    Delete,
    /// A move or an archive into `destination`, a block's move into Junk.
    Move {
        /// The mailbox the rows went to.
        destination: String,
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
}

/// One account's publisher: its job queue and the gate a test holds it at.
struct Worker {
    tasks: mpsc::Sender<Task>,
    gate: Arc<Gate>,
}

enum Task {
    Job(Box<Job>),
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
        let spawned = std::thread::Builder::new()
            .name(format!("list-patch-{account}"))
            .spawn(move || run(&state, &queue, &worker_gate));
        if let Err(e) = spawned {
            log::warn!("[list.patch] could not start the publisher of {account}: {e}");
            return;
        }
        // A fresh channel whose receiver lives in the thread just started.
        let _ = tasks.send(task);
        workers.insert(account.to_string(), Worker { tasks, gate });
    }

    /// Shut `account`'s publisher before its next task until the guard is
    /// dropped.
    #[cfg(test)]
    fn hold(&self, account: &str) -> Hold {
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
struct Hold(Arc<Gate>);

#[cfg(test)]
impl Drop for Hold {
    fn drop(&mut self) {
        *lock(&self.0.shut) = false;
        self.0.opened.notify_all();
    }
}

/// Hand `job` to its account's publisher, which reads and publishes its
/// patches after every job handed over before it. Called once the change
/// committed; never waits for the read.
pub fn enqueue(canonical: &Arc<CanonicalState>, job: Job) {
    if job.rows.is_empty() {
        return;
    }
    let account = job.account.clone();
    canonical.list_patches().send(
        Arc::downgrade(canonical),
        &account,
        Task::Job(Box::new(job)),
    );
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
            Task::Job(job) => {
                let Some(canonical) = state.upgrade() else {
                    return;
                };
                let read = crate::store::pool::read_store(&job.store)
                    .and_then(|store| read_job(&store, &job));
                match read {
                    Ok(patches) => {
                        for patch in &patches {
                            publish(&canonical, patch);
                        }
                    }
                    // The action has committed, and a client that misses the
                    // patch still hears the old events.
                    Err(e) => log::warn!(
                        "[list.patch] could not read the patches of {}: {e:#}",
                        job.account
                    ),
                }
            }
            #[cfg(test)]
            Task::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

/// The listed row of `dated`, whose mailbox holds another copy when `twin`.
fn row_of(account: &str, dated: &DatedRow, twin: bool, marks: &NoteMarks) -> ListRow {
    let mut twins = Twins::default();
    if twin {
        twins.insert(&dated.0.mailbox, &dated.0.message_id);
    }
    list_row(account, dated, &twins, marks)
}

/// The patches of `job`, read on `store` in one snapshot, one per mailbox in
/// the order the job first names it: the mailboxes its rows left, the one
/// they went to, then any other mailbox a row is in now.
///
/// Per row: an `update` where it is when the job changed it in place and it
/// is still there, else an `insert` where it is now; a `remove` from the
/// mailbox it was in when a move or delete took it out and it is no longer
/// there, with its `ord` as read now or, for a deleted row, as the job
/// carries it (a `reset` when neither knows it). A move or delete also sends
/// an `update` of every other copy of the message in a mailbox a row left or
/// joined.
pub fn read_job(store: &Store, job: &Job) -> Result<Vec<ListPatch>> {
    let snapshot = store.cached_transaction()?;
    let account = job.account.as_str();
    let relocating = job.kind != JobKind::Update;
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
    for row in &job.rows {
        slot(&mut mailboxes, &row.mailbox);
    }
    if let JobKind::Move { destination } = &job.kind {
        slot(&mut mailboxes, destination);
    }
    if job.rows.len() > LIST_PATCH_MAX_OPS {
        for index in 0..mailboxes.len() {
            ops.insert(index, vec![ListPatchOp::Reset]);
        }
    } else {
        let marks = NoteMarks::load(&job.notes);
        let named: HashSet<i64> = job.rows.iter().map(|row| row.id).collect();
        // The (mailbox, Message-ID) whose other copies changed key.
        let mut copies: Vec<(usize, &str)> = Vec::new();
        for row in &job.rows {
            let now = window::dated_row_by_id(store, row.id, &row.message_id)?;
            let here = now.as_ref().map(|(dated, _)| dated.0.mailbox.as_str());
            if let Some((dated, twin)) = &now {
                let index = slot(&mut mailboxes, &dated.0.mailbox);
                let row_now = row_of(account, dated, *twin, &marks);
                let stayed = here == Some(row.mailbox.as_str());
                ops.entry(index)
                    .or_default()
                    .push(if stayed && !relocating {
                        ListPatchOp::Update { row: row_now }
                    } else {
                        ListPatchOp::Insert { row: row_now }
                    });
                if relocating && !stayed {
                    copies.push((index, &row.message_id));
                }
            }
            if relocating && here != Some(row.mailbox.as_str()) {
                let index = slot(&mut mailboxes, &row.mailbox);
                let ord = now.as_ref().map(|(dated, _)| ord_of(dated)).or(row.ord);
                ops.entry(index).or_default().push(match ord {
                    Some(ord) => ListPatchOp::Remove { id: row.id, ord },
                    None => ListPatchOp::Reset,
                });
                copies.push((index, &row.message_id));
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
                    ops.entry(index).or_default().push(ListPatchOp::Update {
                        row: row_of(account, &dated, twin, &marks),
                    });
                }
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
mod tests {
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
        enqueue(&state, job());
        enqueue(&state, job());
        drop(held);
        flush(&state, "a");
        assert_eq!(seen_in_patches(&mut queue, id), vec![false, false]);

        // A writer that commits between two reads: the patch read after it
        // carries its state, never the one before.
        let held = state.list_patches().hold("a");
        enqueue(&state, job());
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
        enqueue(&state, job("B", "C"));
        enqueue(&state, job("A", "B"));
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
        enqueue(&state, job("A", "B"));
        move_to("A");
        enqueue(&state, job("B", "A"));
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
}
