//! The listeners of listed changes a write outside a sync pass commits: the
//! Sent copy a send files, the answered flag it sets on the source message,
//! the Graph attachment repair and inline backfill, and the resets of a
//! folder rename and a store rebuild (D3i).
//!
//! Those writes run deep in their callers, on a store the writer opened
//! itself, far from the daemon state that publishes `list.patch`. Instead of
//! threading a sink through every caller, the daemon listens once for every
//! store under its data directory. A writer that inserts, removes or rewrites
//! listed rows calls [`begin`] before it commits and records what it
//! committed on the [`Pending`] it got; a reset, which makes every client
//! read again, is [`record`]ed after the commit alone. A process that runs
//! no daemon has no listener, and both are a lookup that finds none.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use super::ListedChanges;

/// What hears the listed changes of the stores under a directory.
pub trait Listen: Send + Sync {
    /// Called before a writer commits in the store at `store`: what to do
    /// with the changes once they committed. The daemon counts the change
    /// begun here (D3g), so a window read between the commit and the publish
    /// knows a patch is still to come; dropping the recorder unused ends it.
    fn begin(self: Arc<Self>, store: &Path) -> Recorder;
}

/// What a listener does with the changes once they committed, handed the
/// store they committed in.
pub type Recorder = Box<dyn FnOnce(&Path, ListedChanges) + Send>;

/// A listener, as the registry holds it.
pub type Listener = dyn Listen;

/// A listener with nothing to do before the commit: the function handed the
/// store and the changes after it.
impl<F> Listen for F
where
    F: Fn(&Path, ListedChanges) + Send + Sync + 'static,
{
    fn begin(self: Arc<Self>, _store: &Path) -> Recorder {
        Box::new(move |store, changes| self(store, changes))
    }
}

/// The live listeners, by the directory whose stores they hear. Held weakly,
/// so a daemon that ends takes its listener with it.
static LISTENERS: Mutex<Vec<(PathBuf, Weak<Listener>)>> = Mutex::new(Vec::new());

fn listeners() -> std::sync::MutexGuard<'static, Vec<(PathBuf, Weak<Listener>)>> {
    LISTENERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The path `path` resolves to, or `path` itself when it does not resolve.
fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Hand `listener` the listed changes of every store under `root` from now
/// on, for as long as the caller keeps the `Arc`.
pub fn listen(root: &Path, listener: &Arc<Listener>) {
    let mut held = listeners();
    held.retain(|(_, listener)| listener.strong_count() > 0);
    held.push((root.to_path_buf(), Arc::downgrade(listener)));
}

/// The listed changes a writer is about to commit in one store, begun with
/// each listener of a directory that holds it. Recorded once they committed;
/// dropped unrecorded, when the write failed or changed no listed row, it
/// ends the change with nothing to publish.
#[must_use = "a Pending records the changes once they committed"]
pub struct Pending {
    store: PathBuf,
    recorders: Vec<Recorder>,
}

/// Begin the listed changes a writer is about to commit in the store at
/// `store`, before it commits them (D3g): a change that inserts, removes or
/// rewrites listed rows.
pub fn begin(store: &Path) -> Pending {
    // Upgraded under the lock and begun after it, so a listener that begins
    // or listens in turn cannot deadlock.
    let live: Vec<Arc<Listener>> = {
        let held = listeners();
        if held.is_empty() {
            return Pending {
                store: store.to_path_buf(),
                recorders: Vec::new(),
            };
        }
        let store = resolved(store);
        // Resolved here rather than at `listen`: a root the daemon names
        // before it creates it resolves once a store lies under it.
        held.iter()
            .filter(|(root, _)| store.starts_with(resolved(root)))
            .filter_map(|(_, listener)| listener.upgrade())
            .collect()
    };
    Pending {
        recorders: live
            .into_iter()
            .map(|listener| listener.begin(store))
            .collect(),
        store: store.to_path_buf(),
    }
}

impl Pending {
    /// Hand `changes`, now committed, to each listener the change was begun
    /// with.
    pub fn record(self, changes: ListedChanges) {
        if changes.is_empty() {
            return;
        }
        for recorder in self.recorders {
            recorder(&self.store, changes.clone());
        }
    }
}

/// Hand `changes`, committed in the store at `store`, to each listener of a
/// directory that holds it, begun and recorded at once: for a `reset` of
/// whole mailboxes (a folder rename, a store rebuild), after which every
/// client reads its windows again, so nothing needs counting before the
/// commit.
pub fn record(store: &Path, changes: ListedChanges) {
    if changes.is_empty() {
        return;
    }
    begin(store).record(changes);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::{Listed, ListedChange};

    fn one_insert() -> ListedChanges {
        ListedChanges {
            rows: vec![Listed {
                id: 1,
                message_id: "<a@x>".into(),
                mailbox: "sent".into(),
                change: ListedChange::Inserted,
                thread: None,
            }],
            resets: Vec::new(),
            marked: Vec::new(),
        }
    }

    /// A listener hears the stores under its root and no other, and stops
    /// hearing once its owner drops it.
    #[test]
    fn a_listener_hears_the_stores_under_its_root_while_it_is_held() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("mine");
        let other = dir.path().join("other");
        std::fs::create_dir_all(root.join("accounts/a")).unwrap();
        std::fs::create_dir_all(other.join("accounts/a")).unwrap();
        let heard = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let sink = Arc::clone(&heard);
        let listener: Arc<Listener> = Arc::new(move |store: &Path, _| {
            sink.lock().unwrap().push(store.to_path_buf());
        });
        listen(&root, &listener);

        record(&root.join("accounts/a/store.sqlite3"), one_insert());
        record(&other.join("accounts/a/store.sqlite3"), one_insert());
        record(
            &root.join("accounts/a/store.sqlite3"),
            ListedChanges::default(),
        );
        drop(listener);
        record(&root.join("accounts/a/store.sqlite3"), one_insert());

        let heard = heard.lock().unwrap();
        assert_eq!(heard.len(), 1, "{heard:?}");
        assert!(heard[0].ends_with("mine/accounts/a/store.sqlite3"));
    }

    /// What a counting listener saw: changes begun, ended, and recorded.
    #[derive(Default)]
    struct Counts {
        begun: usize,
        ended: usize,
        recorded: usize,
    }

    /// A listener that counts each change from its begin until its recorder
    /// is used or dropped, as the daemon's counts it for the window mark.
    struct Counting(Arc<Mutex<Counts>>);

    /// Ends its change when dropped, recorded or not.
    struct Ending(Arc<Mutex<Counts>>);

    impl Drop for Ending {
        fn drop(&mut self) {
            self.0.lock().unwrap().ended += 1;
        }
    }

    impl Listen for Counting {
        fn begin(self: Arc<Self>, _store: &Path) -> Recorder {
            self.0.lock().unwrap().begun += 1;
            let ending = Ending(Arc::clone(&self.0));
            Box::new(move |_, _| ending.0.lock().unwrap().recorded += 1)
        }
    }

    /// A change is begun before its commit and still open after it until it
    /// is recorded; one dropped unrecorded, or recorded empty, ends with
    /// nothing heard.
    #[test]
    fn a_pending_change_is_open_from_its_begin_until_it_is_recorded_or_dropped() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("accounts/a")).unwrap();
        let store = dir.path().join("accounts/a/store.sqlite3");
        let counts = Arc::new(Mutex::new(Counts::default()));
        let listener: Arc<Listener> = Arc::new(Counting(Arc::clone(&counts)));
        listen(dir.path(), &listener);
        let snapshot = || {
            let c = counts.lock().unwrap();
            (c.begun, c.ended, c.recorded)
        };

        let pending = begin(&store);
        assert_eq!(snapshot(), (1, 0, 0), "begun before the commit");
        pending.record(one_insert());
        assert_eq!(snapshot(), (1, 1, 1));

        drop(begin(&store));
        assert_eq!(snapshot(), (2, 2, 1), "a failed write ends its change");
        begin(&store).record(ListedChanges::default());
        assert_eq!(snapshot(), (3, 3, 1), "an empty record is heard by none");
        record(&store, one_insert());
        assert_eq!(snapshot(), (4, 4, 2), "record begins and records at once");
    }
}
