//! The listeners of listed changes a write outside a sync pass commits: the
//! Sent copy a send files, the answered flag it sets on the source message
//! (D3i).
//!
//! Those writes run deep in the send path, on a store the writer opened
//! itself, far from the daemon state that publishes `list.patch`. Instead of
//! threading a sink through every caller, the daemon listens once for every
//! store under its data directory, and a writer records what it committed by
//! its store. A process that runs no daemon has no listener, and a record is
//! a lookup that finds none.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use super::ListedChanges;

/// What a listener is handed: the store the changes committed in and the
/// changes.
pub type Listener = dyn Fn(&Path, ListedChanges) + Send + Sync;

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

/// Hand `changes`, committed in the store at `store`, to each listener of a
/// directory that holds it. Called once the changes committed.
pub fn record(store: &Path, changes: ListedChanges) {
    if changes.is_empty() {
        return;
    }
    // Upgraded under the lock and called after it, so a listener that
    // records or listens in turn cannot deadlock.
    let live: Vec<Arc<Listener>> = {
        let held = listeners();
        if held.is_empty() {
            return;
        }
        let store = resolved(store);
        // Resolved here rather than at `listen`: a root the daemon names
        // before it creates it resolves once a store lies under it.
        held.iter()
            .filter(|(root, _)| store.starts_with(resolved(root)))
            .filter_map(|(_, listener)| listener.upgrade())
            .collect()
    };
    for listener in live {
        listener(store, changes.clone());
    }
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
}
