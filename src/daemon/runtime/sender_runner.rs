//! The per-account blocked-senders runner (PERSO-261): after every tick that
//! ran a body, move what arrived in the Inbox from a blocked sender to Junk.
//!
//! It waits on the record the hook runner and the arrival runner wait on
//! ([`AccountRuntime::judging`]), so a watcher tick, a scheduled tick, a
//! client's `mp sync`, a startup fetch and a `mp sync --mailbox` that brought
//! new inbox mail all wake it (PERSO-186), and it scans once when it starts. The scan, the judged mark and the moves are
//! [`crate::daemon::senders`]; this module is the wake-up, and what follows a
//! scan that moved something: a drain request, so the server half runs soon
//! rather than at the next tick, the removal of each moved row and the Junk
//! listing's invalidate, so every client drops the rows (PERSO-286), and the
//! mailbox counts, so every client re-reads the sidebar.
//!
//! # What gets a runner
//!
//! A ready runtime of an account with a server, IMAP or Graph, whatever the
//! list holds: an empty list still marks what arrives as judged, so a sender
//! blocked later is not applied to mail that came before by the scan (the
//! block call's own move is what reaches that mail). A blocked runtime
//! ingests nothing, and a local-only account has no mail arriving.
//!
//! # Lifetime
//!
//! The scheduler's rules: spawned for one runtime, held weakly, stopped by its
//! retirement or its drop.

use std::sync::{Arc, Weak};

use log::{debug, info, warn};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::config::AccountConfig;
use crate::daemon::senders;
use crate::daemon::state::CanonicalState;

use super::account::{AccountRuntime, Judge, Readiness};

/// Start the runner for `runtime`, if its account can receive mail.
pub fn spawn(
    runtime: &Arc<AccountRuntime>,
    canonical: Arc<CanonicalState>,
    cfg: &AccountConfig,
) -> Option<JoinHandle<()>> {
    if cfg.is_local_only() || runtime.readiness() != Readiness::Ready {
        return None;
    }
    Some(tokio::spawn(run(
        Arc::downgrade(runtime),
        runtime.retired(),
        runtime.judging(),
        canonical,
        cfg.clone(),
    )))
}

/// Resolve once `retired` goes `true` or its runtime is dropped.
async fn stopped(retired: &mut watch::Receiver<bool>) {
    let _ = retired.wait_for(|retired| *retired).await;
}

/// One account's runner, until the runtime it was spawned for retires.
async fn run(
    runtime: Weak<AccountRuntime>,
    mut retired: watch::Receiver<bool>,
    mut ticks: watch::Receiver<Instant>,
    canonical: Arc<CanonicalState>,
    cfg: AccountConfig,
) {
    loop {
        let tick = *ticks.borrow_and_update();
        if *retired.borrow() {
            break;
        }
        let Some(live) = runtime.upgrade() else {
            break;
        };
        scan_once(&live, &canonical, &cfg).await;
        // What this tick brought in has been judged, whatever the scan did:
        // its new mail may be announced now (PERSO-186).
        live.judged(Judge::Senders, tick);
        drop(live);
        tokio::select! {
            biased;
            () = stopped(&mut retired) => break,
            changed = ticks.changed() => {
                if changed.is_err() {
                    break;
                }
            }
        }
    }
    info!(
        "[senders] {}'s runtime retired; stopped judging its mail",
        cfg.name
    );
}

/// Scan once, and when something moved ask for a drain and publish the rows
/// that left the Inbox and the counts that moved.
pub async fn scan_once(
    runtime: &AccountRuntime,
    canonical: &Arc<CanonicalState>,
    cfg: &AccountConfig,
) {
    let account = cfg.name.clone();
    let scan_cfg = cfg.clone();
    // Counted from before the scan moves rows until their patch is published
    // (D3g); dropped on the way out when nothing moved.
    let change = crate::daemon::list_patch::begin(canonical, &account);
    let scanned = tokio::task::spawn_blocking(move || {
        let Some(store) = crate::store::open_store(&scan_cfg.name) else {
            return anyhow::Ok(senders::Scanned::default());
        };
        senders::scan(&store, &scan_cfg, &senders::list_path())
    })
    .await;
    let outcome = match scanned {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(e)) => return warn!("[senders] scanning {account}: {e:#}"),
        Err(e) => return warn!("[senders] the scan task of {account} {e}"),
    };
    if outcome.moved.is_empty() {
        debug!("[senders] {account}: nothing to move");
        return;
    }
    runtime.request_drain();
    super::publish::publish_departures(canonical, &account, &outcome.moved, Some(&outcome.junk));
    publish_moved(canonical, &account, &outcome.junk, &outcome.moved, change);
    super::publish::publish_changed_counts(canonical, cfg).await;
}

/// Hand the move of `departed` into `junk` to `account`'s `list.patch`
/// publisher, after the old events, as `sender.block` does (D3e), with
/// `change`, the move's, taken before it committed (D3g).
fn publish_moved(
    canonical: &Arc<CanonicalState>,
    account: &str,
    junk: &str,
    departed: &[crate::store::write::MutatedRow],
    change: crate::daemon::list_patch::Unpublished,
) {
    crate::daemon::list_patch::enqueue(
        canonical,
        crate::daemon::list_patch::Job::moved_to(
            crate::config::store_path(account),
            account,
            junk,
            departed,
        ),
        change,
    );
}

/// Move the mail in `cfg`'s Inbox from the senders a `sender.block` owed the
/// account while its store was opening to Junk ([`senders::move_owed`]); the
/// store is open by now, so its integrity check has run. A move that fails
/// stays owed for the account's next start. A move asks `runtime` for a
/// drain and publishes the rows that left the Inbox and the counts, as the
/// block call does for an open account (PERSO-286). The moves owed to an
/// account `configured` no longer names are dropped on the way
/// ([`senders::owed`]).
pub async fn move_owed(
    runtime: Option<&AccountRuntime>,
    canonical: &Arc<CanonicalState>,
    cfg: &AccountConfig,
    configured: &[AccountConfig],
) {
    let account = cfg.name.clone();
    let move_cfg = cfg.clone();
    let configured: Vec<String> = configured.iter().map(|a| a.name.clone()).collect();
    let change = crate::daemon::list_patch::begin(canonical, &account);
    let moved = tokio::task::spawn_blocking(move || {
        let list = senders::list_path();
        let configured: Vec<&str> = configured.iter().map(String::as_str).collect();
        if senders::owed(&list, &move_cfg.name, &configured)?.is_empty() {
            return Ok(senders::Moved::Rows {
                mailbox: String::new(),
                departed: Vec::new(),
            });
        }
        let Some(store) = crate::store::open_store(&move_cfg.name) else {
            anyhow::bail!("its store did not open; the move stays owed");
        };
        senders::move_owed(&store, &move_cfg, &list)
    })
    .await;
    let (junk, departed) = match moved {
        Ok(Ok(senders::Moved::Rows { mailbox, departed })) if !departed.is_empty() => {
            info!("[senders] {account}: moved {} message(s) from senders blocked while its store was opening to Junk", departed.len());
            (mailbox, departed)
        }
        Ok(Ok(senders::Moved::Rows { .. })) => {
            return debug!("[senders] {account}: nothing owed to move");
        }
        Ok(Ok(senders::Moved::NoJunk { matched })) => {
            return warn!("[senders] {account}: {matched} message(s) from a blocked sender stay in the Inbox: {}", senders::no_junk_reason(&account));
        }
        Ok(Err(e)) => return warn!("[senders] moving the mail owed to {account}: {e:#}"),
        Err(e) => return warn!("[senders] the owed move of {account} {e}"),
    };
    if let Some(runtime) = runtime {
        runtime.request_drain();
    }
    super::publish::publish_departures(canonical, &account, &departed, Some(&junk));
    publish_moved(canonical, &account, &junk, &departed, change);
    super::publish::publish_changed_counts(canonical, cfg).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::list_patch::flush;
    use crate::daemon::state::events::Event;
    use crate::daemon::state::{ConnectionId, InstanceId};
    use mp_protocol::listing::{ListPatch, ListPatchOp};

    /// D3e: the rows a blocked-senders scan or an owed move took from the
    /// Inbox to Junk are one `list.patch` per mailbox, the Inbox's `remove`
    /// and Junk's `insert`, with each mailbox's total after the move.
    #[test]
    fn a_runner_move_to_junk_is_a_remove_and_an_insert() {
        let _data = crate::config::test_env::TestDataDir::new();
        let fx = crate::reconcile::tests::fixture_in(&crate::config::account_dir("alice"));
        let id = fx.ingest_plain("inbox", 1, "Spam");
        let gone = crate::store::write::row_coordinates(&fx.store, id)
            .unwrap()
            .unwrap();
        fx.store
            .conn()
            .execute("UPDATE messages SET mailbox = 'junk' WHERE id = ?1", [id])
            .unwrap();
        let canonical = Arc::new(CanonicalState::new(InstanceId::new("test"), Vec::new()));
        let conn = ConnectionId(1);
        let mut queue = canonical.subscribe(conn);
        canonical.bootstrap(conn);

        let change = crate::daemon::list_patch::begin(&canonical, "alice");
        publish_moved(&canonical, "alice", "junk", &[gone], change);
        flush(&canonical, "alice");

        assert_eq!(
            moves_of(&mut queue, id),
            vec![
                ("inbox".to_string(), 0, vec!["remove"]),
                ("junk".to_string(), 1, vec!["insert"]),
            ]
        );
    }

    /// Every `list.patch` the queue holds as `(mailbox, total, ops)`, each op
    /// a `remove` or an `insert` of row `id`.
    fn moves_of(
        queue: &mut crate::daemon::state::EventQueue,
        id: i64,
    ) -> Vec<(String, u64, Vec<&'static str>)> {
        queue
            .drain_all()
            .into_iter()
            .filter_map(|(_, event)| match event {
                Event::Patch { payload } => {
                    Some(serde_json::from_value::<ListPatch>(payload).unwrap())
                }
                _ => None,
            })
            .map(|patch| {
                let ops = patch
                    .ops
                    .iter()
                    .map(|op| match op {
                        ListPatchOp::Remove { id: removed, .. } if *removed == id => "remove",
                        ListPatchOp::Insert { row } if row.id == id => "insert",
                        other => panic!("{other:?}"),
                    })
                    .collect();
                (patch.mailbox, patch.total, ops)
            })
            .collect()
    }

    /// Account `alpha`, whose Inbox the runner judges.
    fn alpha() -> AccountConfig {
        AccountConfig {
            name: "alpha".to_string(),
            mailboxes: crate::config::MailboxesConfig {
                inbox: Some(crate::config::MailboxMapping {
                    server: "INBOX".to_string(),
                }),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// `alpha`'s store in the test's data root, its last folder listing an
    /// Inbox and a folder the server marks `\\Junk`.
    fn alpha_store() -> crate::store::Store {
        use crate::catalogue::ListedFolder;
        std::fs::create_dir_all(crate::config::account_dir("alpha")).unwrap();
        let store = crate::store::Store::open(crate::config::store_path("alpha")).unwrap();
        let listed = [
            ListedFolder::named("INBOX").with_attributes(&["\\Inbox"]),
            ListedFolder::named("Junk").with_attributes(&["\\Junk"]),
        ];
        crate::catalogue::listing::replace(&store, "alpha", &listed).unwrap();
        store
    }

    /// Ingest a message from `from` into `alpha`'s Inbox at `uid`: its row id.
    fn ingest(store: &crate::store::Store, uid: i64, from: &str) -> i64 {
        let message_id = format!("<m{uid}@x>");
        let raw = format!(
            "From: {from}\r\nTo: alpha@example.com\r\nSubject: s{uid}\r\nMessage-ID: {message_id}\r\nDate: Wed, 30 Sep 2026 10:00:00 +0200\r\n\r\nbody\r\n"
        );
        let email = crate::parse::parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap();
        crate::ingest::ingest_message(
            store,
            &crate::store::BlobStore::new(crate::config::blobs_dir("alpha")),
            &crate::ingest::IngestInput {
                account: "alpha",
                mailbox: "inbox",
                uid,
                email: &email,
                raw: Some(raw.as_bytes()),
            },
        )
        .unwrap();
        store
            .conn()
            .query_row(
                "SELECT id FROM messages WHERE message_id = ?1",
                [&message_id],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// A runtime whose every thread, the blocking ones the scan and the move
    /// hop to included, reads the test's data root.
    fn in_data_root() -> tokio::runtime::Runtime {
        let root = crate::config::mailypoppins_data_dir();
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .on_thread_start(move || {
                std::mem::forget(crate::config::test_env::DataDirOverride::set(&root));
            })
            .build()
            .unwrap()
    }

    /// D3e: a scan that moved a blocked sender's new mail to Junk publishes
    /// the move as a `list.patch` of each mailbox.
    #[test]
    fn a_scan_that_moved_mail_publishes_its_move_to_junk() {
        use futures::FutureExt;
        let _data = crate::config::test_env::TestDataDir::new();
        let cfg = alpha();
        let store = alpha_store();
        crate::ingest::record_mailbox_cursor(
            &store,
            "alpha",
            "inbox",
            &crate::ingest::MailboxCursor {
                uidvalidity: Some(7),
                last_uid: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        senders::block(&senders::list_path(), "@spam.example", &mut |_| {}).unwrap();
        let canonical = Arc::new(CanonicalState::new(InstanceId::new("test"), Vec::new()));
        let conn = ConnectionId(1);
        let mut queue = canonical.subscribe(conn);
        canonical.bootstrap(conn);
        let runtime_dir = tempfile::tempdir().unwrap();
        let quiet: super::super::account::DrainHook =
            Arc::new(|_ctx| async { String::new() }.boxed());
        let hooks = super::super::account::TickHooks {
            outbox: Arc::clone(&quiet),
            mutations: quiet,
            body: Arc::new(|_ctx| async { Ok(()) }.boxed()),
        };

        let id = in_data_root().block_on(async {
            let runtime =
                AccountRuntime::start_at_with_hooks(runtime_dir.path(), cfg.clone(), 1, hooks)
                    .unwrap();
            // The first scan of a synced Inbox arms the judge and moves none.
            scan_once(&runtime, &canonical, &cfg).await;
            let id = ingest(&store, 2, "x@spam.example");
            scan_once(&runtime, &canonical, &cfg).await;
            id
        });
        flush(&canonical, "alpha");

        assert_eq!(
            moves_of(&mut queue, id),
            vec![
                ("inbox".to_string(), 0, vec!["remove"]),
                ("Junk".to_string(), 1, vec!["insert"]),
            ]
        );
    }

    /// D3e: the move a `sender.block` owed an account while its store was
    /// opening publishes its rows' move to Junk as a `list.patch` of each
    /// mailbox, here with no runtime to ask for a drain.
    #[test]
    fn an_owed_move_publishes_its_move_to_junk() {
        let _data = crate::config::test_env::TestDataDir::new();
        let cfg = alpha();
        let store = alpha_store();
        let id = ingest(&store, 1, "x@spam.example");
        let list = senders::list_path();
        senders::block(&list, "x@spam.example", &mut |_| {}).unwrap();
        senders::owe(&list, "alpha", "x@spam.example").unwrap();
        let canonical = Arc::new(CanonicalState::new(InstanceId::new("test"), Vec::new()));
        let conn = ConnectionId(1);
        let mut queue = canonical.subscribe(conn);
        canonical.bootstrap(conn);

        in_data_root().block_on(move_owed(
            None,
            &canonical,
            &cfg,
            std::slice::from_ref(&cfg),
        ));
        flush(&canonical, "alpha");

        assert_eq!(
            moves_of(&mut queue, id),
            vec![
                ("inbox".to_string(), 0, vec!["remove"]),
                ("Junk".to_string(), 1, vec!["insert"]),
            ]
        );
    }
}
