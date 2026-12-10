//! What the runtime's background tasks publish after they touched an account:
//! a tick's outcome and the mailbox counts that moved.
//!
//! The watcher, the scheduler and the drainer each end their work the same
//! way, so they share it here rather than each keeping a copy. A tick commits
//! its `sync.completed` through [`commit_tick`] and then the counts; a drain,
//! which ran no sync, commits the counts alone.
//!
//! Counts are compared against the canonical state rather than a memory of the
//! caller's own, because every one of these tasks and a client's own fetch
//! publish counts: a private map would miss a mailbox that moved away and back
//! between two of its own runs, and would republish on its first run what the
//! state already holds.

use std::collections::HashMap;
use std::sync::Arc;

use log::warn;

use crate::catalogue::SidebarRow;
use crate::config::AccountConfig;
use crate::daemon::dispatch::ResourceId;
use crate::daemon::server::commit_tick;
use crate::daemon::state::events::Event;
use crate::daemon::state::{CanonicalState, Change};
use crate::store::write::MutatedRow;

use super::account::{AccountRuntime, TickKind, TickOutcome};

/// Run one tick of `kind` on `runtime`, commit its outcome, and publish the
/// mailbox counts it moved.
///
/// A tick that was refused (blocked or retired) ran nothing and publishes
/// nothing. A joiner publishes no `sync.completed`, because the runner commits
/// that once, but it does publish counts: whatever the runner has not
/// published yet by the time the joiner reads the store is the same set, and
/// one the runner did publish compares equal and is skipped.
///
/// A tick that failed is logged here (PERSO-170): nobody waits on a scheduled
/// or a watcher tick, so its error would otherwise reach no one but the
/// `sync.completed` it carries.
pub async fn tick_and_publish(
    runtime: &AccountRuntime,
    canonical: &Arc<CanonicalState>,
    kind: TickKind,
) -> TickOutcome {
    let outcome = commit_tick(runtime, canonical, kind).await;
    if let Some(line) = failure_line(runtime.account(), &outcome) {
        warn!("{line}");
    }
    if !outcome.blocked {
        publish_changed_counts(canonical, runtime.config()).await;
    }
    outcome
}

/// The warning a failed tick leaves in the log, naming the account and the
/// error; `None` for a tick that did not fail, was refused, or joined one
/// already running, whose runner reports the error once.
fn failure_line(account: &str, outcome: &TickOutcome) -> Option<String> {
    if outcome.blocked || outcome.joined {
        return None;
    }
    let kind = match outcome.kind {
        TickKind::Quick => "quick",
        TickKind::Full => "full",
    };
    outcome
        .error
        .as_ref()
        .map(|error| format!("[daemon] a background {kind} tick of {account} failed: {error}"))
}

/// Bring the canonical state's view of `account` up to date after a pass:
/// the sidebar hierarchy its catalogue now resolves to, then one
/// [`Change::MailboxCounts`] per mailbox whose counts differ from what the
/// state holds.
///
/// The hierarchy comes first (#0141): a pass that listed a folder the server
/// just created re-seeds the account, announces every new or changed row as
/// a counts change (which is what makes both clients re-read the sidebar,
/// even for an empty folder whose counts did not move from zero), and every
/// row that went as a `state.remove`.
///
/// A `status-only` folder's counts are the server's, read by the tick's
/// `STATUS`; every other mailbox's are the store's.
///
/// The account's outbox counts follow, as one [`Change::OutboxCounts`] when
/// they moved: a pass's drains send, park and file rows on their own, a send
/// that never reached the server among them, retried for a day and then
/// parked (PERSO-330), and the `outbox:<account>` invalidation it travels as
/// is what tells an open client to read `send.outbox_list` again.
pub async fn publish_changed_counts(canonical: &Arc<CanonicalState>, account: &AccountConfig) {
    if let Some((seed, fresh)) = read_hierarchy(account).await {
        land_hierarchy(canonical, &account.name, seed, fresh, false);
    }
    publish_changed_outbox(canonical, &account.name).await;
}

/// The outbox half of [`publish_changed_counts`], which a committed tick
/// runs as well (`server::commit_outcome`): a sync a client asked for drains
/// the outbox as a scheduled tick does, and nothing else would publish what
/// its drains moved until the next scheduled tick.
pub async fn publish_changed_outbox(canonical: &CanonicalState, account: &str) {
    let name = account.to_string();
    match tokio::task::spawn_blocking(move || crate::outbox::counts_for_account(&name)).await {
        Ok(read) => commit_read_outbox(canonical, account, read),
        Err(e) => warn!("[daemon] the outbox count task for {account} {e}"),
    }
}

/// [`commit_changed_outbox`] for the counts a read gave, or for none: a read
/// that failed (a read pool that stayed busy past its wait among the
/// reasons) keeps the counts held, because zeros published for a store that
/// could not be read would clear a badge whose rows are still there.
fn commit_read_outbox(
    canonical: &CanonicalState,
    account: &str,
    read: anyhow::Result<crate::outbox::OutboxCounts>,
) {
    match read {
        Ok(counts) => commit_changed_outbox(canonical, account, counts),
        Err(e) => {
            warn!("[daemon] publish_changed_outbox kept the outbox counts {account} holds: {e:#}")
        }
    }
}

/// The comparison and the commit of [`publish_changed_outbox`], apart from
/// the store read so a test can drive it. `queued` is the rows still
/// working, `failed` the rows parked for the user, as the sidebar's outbox
/// line counts them.
fn commit_changed_outbox(
    canonical: &CanonicalState,
    account: &str,
    counts: crate::outbox::OutboxCounts,
) {
    let fresh = (counts.open as u64, counts.failed as u64);
    if canonical
        .outbox_counts(account)
        .is_none_or(|held| held == fresh)
    {
        return;
    }
    canonical.apply(Change::OutboxCounts {
        account: account.to_string(),
        queued: fresh.0,
        failed: fresh.1,
    });
}

/// Complete `account`'s seed from its store once the runtime start has opened
/// it (PERSO-109), announcing what the hierarchy gained, changed or lost as
/// [`publish_changed_counts`] does for a pass.
///
/// The daemon starts from the configuration's seeds, because reading every
/// catalogue before it serves would open every store first; this is where an
/// account's listed folders join its sidebar. Only the rows the reseed touched
/// are committed, with their counts: the other counts are the next pass's to
/// publish, as they were before the daemon seeded from the configuration.
pub async fn reseed_from_store(canonical: &Arc<CanonicalState>, account: &AccountConfig) {
    if let Some((seed, fresh)) = read_hierarchy(account).await {
        land_hierarchy(canonical, &account.name, seed, fresh, true);
    }
}

/// An account's seed and the total and unread counts its sidebar shows per
/// slug.
type Hierarchy = (crate::daemon::state::AccountSeed, Vec<(String, (u64, u64))>);

/// The hierarchy `account`'s catalogue resolves to and the counts its sidebar
/// shows per slug, read off the async thread; `None`, logged, when the store
/// could not be read.
async fn read_hierarchy(account: &AccountConfig) -> Option<Hierarchy> {
    let cfg = account.clone();
    let read = tokio::task::spawn_blocking(move || hierarchy(&cfg)).await;
    let name = &account.name;
    match read {
        Ok(Ok(read)) => Some(read),
        Ok(Err(e)) => {
            warn!("[daemon] counting the mailboxes of {name}: {e:#}");
            None
        }
        Err(e) => {
            warn!("[daemon] the count task for {name} {e}");
            None
        }
    }
}

/// [`read_hierarchy`]'s blocking body: the account's seed and the counts its
/// sidebar shows per slug, read from its store.
fn hierarchy(cfg: &AccountConfig) -> anyhow::Result<Hierarchy> {
    let store = crate::store::pool::read_store(&crate::config::store_path(&cfg.name))?;
    let stored = crate::store::read::mailbox_read_counts(&store, &cfg.name)?;
    let listed = crate::catalogue::listing::load(&store, &cfg.name)?;
    let catalogue = crate::catalogue::Catalogue::resolve(cfg, &listed);
    let seed = crate::daemon::state::seed_with(cfg, &catalogue);
    let rows = crate::catalogue::sidebar(cfg, &catalogue);
    let stored: HashMap<String, (u64, u64)> = stored
        .into_iter()
        .map(|(mailbox, counts)| (mailbox, (counts.total as u64, counts.unread as u64)))
        .collect();
    Ok((seed, effective_counts(&rows, stored)))
}

/// Reseed `name` with `seed`, announce every row that went as a
/// `state.remove`, and commit the counts in `fresh` that moved or whose row
/// the reseed touched; with `touched_only`, the touched rows' alone.
fn land_hierarchy(
    canonical: &CanonicalState,
    name: &str,
    seed: crate::daemon::state::AccountSeed,
    fresh: Vec<(String, (u64, u64))>,
    touched_only: bool,
) {
    let (touched, removed) = canonical.reseed_account(seed);
    for slug in removed {
        canonical.publish(Event::Remove {
            resource: ResourceId::new(format!("mailbox:{name}/{slug}")),
        });
    }
    let fresh = fresh
        .into_iter()
        .filter(|(slug, _)| !touched_only || touched.contains(slug));
    commit_changed_counts(canonical, name, fresh, &touched);
}

/// The scope of a mailbox's listing, the `message.list` answer a client holds
/// for it, as a `state.invalidate` names it when rows joined the mailbox
/// (PERSO-286); `{"query": "counts"}` is the sidebar's.
pub fn listing_scope() -> serde_json::Value {
    serde_json::json!({"query": "list"})
}

/// Announce rows of `account` that left their mailboxes (PERSO-286): one
/// `state.remove` of `message:<account>/<mailbox>/<uid>` per row, by the
/// mailbox and the uid it had there, which is what a client's held listing
/// and search hits know it by; then, when they went into `destination`, one
/// `state.invalidate` of that mailbox's listing, since a client cannot add a
/// row it was never sent.
///
/// A move, an archive, a delete, a block and the blocked-senders runner all
/// end here, so a client drops the row whichever client or daemon task moved
/// it, where before it only heard the counts.
pub fn publish_departures(
    canonical: &CanonicalState,
    account: &str,
    departed: &[MutatedRow],
    destination: Option<&str>,
) {
    for row in departed {
        canonical.publish(Event::Remove {
            resource: ResourceId::new(format!("message:{account}/{}/{}", row.mailbox, row.uid)),
        });
    }
    if let Some(destination) = destination.filter(|_| !departed.is_empty()) {
        canonical.publish(Event::Invalidate {
            resource: ResourceId::new(format!("mailbox:{account}/{destination}")),
            scope: listing_scope(),
        });
    }
}

/// The counts the sidebar shows per slug: each row's ([`SidebarRow::counts`])
/// but the local Drafts view's, which no store row counts, then every other
/// mailbox the store holds rows under, by its store counts.
fn effective_counts(
    rows: &[SidebarRow],
    mut stored: HashMap<String, (u64, u64)>,
) -> Vec<(String, (u64, u64))> {
    let mut fresh: Vec<(String, (u64, u64))> = rows
        .iter()
        .filter(|row| row.slug != crate::selector::DRAFTS_MAILBOX)
        .map(|row| (row.slug.clone(), row.counts(stored.remove(&row.slug))))
        .collect();
    let mut rest: Vec<(String, (u64, u64))> = stored.into_iter().collect();
    rest.sort();
    fresh.extend(rest);
    fresh
}

/// The comparison and the commits of [`publish_changed_counts`], apart from
/// the store read so a test can drive it. A slug in `touched` is committed
/// even when its counts did not move: it is a row the hierarchy just gained
/// or changed, and the commit is what tells a client to read it.
fn commit_changed_counts(
    canonical: &CanonicalState,
    account: &str,
    fresh: impl IntoIterator<Item = (String, (u64, u64))>,
    touched: &[String],
) {
    for (mailbox, pair) in fresh {
        if canonical.mailbox_counts(account, &mailbox) == Some(pair) && !touched.contains(&mailbox)
        {
            continue;
        }
        canonical.apply(Change::MailboxCounts {
            account: account.to_string(),
            mailbox,
            total: pair.0,
            unread: pair.1,
            // What the sidebar prints beside the label, which is the total
            // (`src/daemon/methods/mailbox.rs`).
            badge: pair.0,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hierarchy a runtime reads on every published pass borrows the
    /// runtime's read pool: it opens no store of its own, so it pays no
    /// open's validation and leaves no parked descriptor behind.
    #[test]
    fn the_hierarchy_read_borrows_the_runtimes_pool() {
        crate::store::counters::arm();
        let _data = crate::config::test_env::TestDataDir::new();
        let cfg = AccountConfig {
            name: "alpha".to_string(),
            ..Default::default()
        };
        let path = crate::config::store_path(&cfg.name);
        crate::config::create_private_dir_all(path.parent().unwrap()).unwrap();
        let _pool = crate::store::pool::ReadPool::open(&path, 2).unwrap();

        let (opens, _) = crate::store::counters::on_this_thread();
        hierarchy(&cfg).expect("the hierarchy reads");
        let (opens_after, _) = crate::store::counters::on_this_thread();
        assert_eq!(opens_after - opens, 0, "the hierarchy read opened a store");
    }

    fn seeded_state() -> CanonicalState {
        use crate::daemon::state::{AccountSeed, MailboxSeed};
        CanonicalState::new(
            crate::daemon::state::InstanceId::new("test"),
            vec![AccountSeed {
                name: "alpha".to_string(),
                mailboxes: ["inbox", "archive"]
                    .into_iter()
                    .map(|slug| MailboxSeed {
                        role: slug.to_string(),
                        slug: slug.to_string(),
                        label: slug.to_string(),
                        ..Default::default()
                    })
                    .collect(),
            }],
        )
    }

    fn outcome(error: Option<&str>) -> TickOutcome {
        TickOutcome {
            kind: TickKind::Quick,
            limit: crate::daemon::runtime::account::QUICK_TICK_LIMIT,
            phases: Vec::new(),
            joined: false,
            blocked: false,
            body_deadline: None,
            status: String::new(),
            error: error.map(str::to_string),
            sync: None,
            contacts: None,
            calendar_changed: false,
            calendar: None,
            stopped: false,
            listed: crate::sync::ListedChanges::default(),
        }
    }

    /// A tick that listed a new folder re-seeds the account's hierarchy and
    /// announces the new row even at 0/0, which is what makes both clients
    /// read the sidebar again; a folder the server stopped listing is
    /// reported as dropped, and the counts of a slug that stays are kept
    /// (#0141).
    #[test]
    fn a_new_folder_reseeds_the_account_and_is_announced() {
        use crate::daemon::state::{AccountSeed, MailboxSeed};
        let state = seeded_state();
        commit_changed_counts(&state, "alpha", vec![("inbox".to_string(), (4, 1))], &[]);
        let seed = |slugs: &[&str]| AccountSeed {
            name: "alpha".to_string(),
            mailboxes: slugs
                .iter()
                .map(|slug| MailboxSeed {
                    role: slug.to_string(),
                    slug: slug.to_string(),
                    label: slug.to_string(),
                    ..Default::default()
                })
                .collect(),
        };

        let (touched, removed) = state.reseed_account(seed(&["inbox", "archive", "Spesen"]));
        assert_eq!(touched, ["Spesen"]);
        assert!(removed.is_empty());
        assert_eq!(
            state.mailbox_counts("alpha", "inbox"),
            Some((4, 1)),
            "carried"
        );
        let before = state.revision().get();
        commit_changed_counts(
            &state,
            "alpha",
            vec![
                ("inbox".to_string(), (4, 1)),
                ("Spesen".to_string(), (0, 0)),
            ],
            &touched,
        );
        assert_eq!(
            state.revision().get(),
            before + 1,
            "only the new row is announced"
        );

        let (touched, removed) = state.reseed_account(seed(&["inbox", "Spesen"]));
        assert!(touched.is_empty());
        assert_eq!(removed, ["archive"]);
        assert_eq!(
            state.reseed_account(seed(&["inbox", "Spesen"])),
            (Vec::new(), Vec::new()),
            "an unchanged hierarchy is no change"
        );
    }

    /// A failed tick's warning names the account and carries the error
    /// verbatim, the line a silent scheduled tick never left (PERSO-170).
    #[test]
    fn a_failed_tick_is_logged_with_its_account_and_error() {
        let error = "secrets backend not initialized -- call secrets::init() first";
        assert_eq!(
            failure_line("tum", &outcome(Some(error))).as_deref(),
            Some(
                "[daemon] a background quick tick of tum failed: \
                 secrets backend not initialized -- call secrets::init() first"
            )
        );
        assert_eq!(failure_line("tum", &outcome(None)), None, "a clean tick");

        let mut joined = outcome(Some(error));
        joined.joined = true;
        assert_eq!(failure_line("tum", &joined), None, "the runner logs it");
        let mut blocked = outcome(Some(error));
        blocked.blocked = true;
        assert_eq!(
            failure_line("tum", &blocked),
            None,
            "a refused tick ran nothing"
        );
    }

    /// Only a mailbox whose counts differ from the state's is committed, so a
    /// drain or a tick that moved nothing publishes nothing.
    #[test]
    fn only_moved_counts_are_committed() {
        let state = seeded_state();
        let before = state.revision().get();
        let fresh = || {
            vec![
                ("inbox".to_string(), (4, 1)),
                ("archive".to_string(), (0, 0)),
            ]
        };
        commit_changed_counts(&state, "alpha", fresh(), &[]);
        assert_eq!(
            state.revision().get(),
            before + 1,
            "the archive was already 0/0"
        );
        assert_eq!(state.mailbox_counts("alpha", "inbox"), Some((4, 1)));

        commit_changed_counts(&state, "alpha", fresh(), &[]);
        assert_eq!(
            state.revision().get(),
            before + 1,
            "nothing moved the second time"
        );

        commit_changed_counts(&state, "alpha", fresh(), &["archive".to_string()]);
        assert_eq!(
            state.revision().get(),
            before + 2,
            "a row the hierarchy just gained is announced even at 0/0"
        );
    }

    /// An outbox count that could not be read (the read pool stayed busy
    /// past its wait) keeps the counts the state holds: publishing zeros
    /// would clear a badge whose rows are still in the outbox. The read runs
    /// on the test's thread, whose data dir the override points at, which a
    /// `spawn_blocking` thread would not see.
    #[test]
    fn an_unread_outbox_count_keeps_the_held_counts() {
        let _data = crate::config::test_env::TestDataDir::new();
        let path = crate::config::store_path("alpha");
        crate::config::create_private_dir_all(path.parent().unwrap()).unwrap();
        let pool = crate::store::pool::ReadPool::open_with_wait(
            &path,
            1,
            std::time::Duration::from_millis(50),
        )
        .unwrap();
        let state = seeded_state();
        let parked = crate::outbox::OutboxCounts {
            open: 1,
            failed: 2,
            ..Default::default()
        };
        commit_changed_outbox(&state, "alpha", parked);
        let before = state.revision().get();

        let held = pool.try_get().expect("the one connection is free");
        commit_read_outbox(&state, "alpha", crate::outbox::counts_for_account("alpha"));
        assert_eq!(state.outbox_counts("alpha"), Some((1, 2)), "kept");
        assert_eq!(state.revision().get(), before, "nothing published");

        drop(held);
        commit_read_outbox(&state, "alpha", crate::outbox::counts_for_account("alpha"));
        assert_eq!(
            state.outbox_counts("alpha"),
            Some((0, 0)),
            "a store read publishes its counts"
        );
    }

    /// The outbox counts are committed when a drain moved them, a row the
    /// drains retried for a day and then parked among them (PERSO-330), so
    /// an open client reads the outbox again; a pass that moved none commits
    /// nothing, and an account the state does not list is left alone.
    #[test]
    fn only_moved_outbox_counts_are_committed() {
        let state = seeded_state();
        let before = state.revision().get();
        let retrying = crate::outbox::OutboxCounts {
            open: 1,
            ..Default::default()
        };
        commit_changed_outbox(&state, "alpha", retrying);
        assert_eq!(state.revision().get(), before + 1);
        assert_eq!(state.outbox_counts("alpha"), Some((1, 0)));

        commit_changed_outbox(&state, "alpha", retrying);
        assert_eq!(state.revision().get(), before + 1, "nothing moved");

        let parked = crate::outbox::OutboxCounts {
            failed: 1,
            ..Default::default()
        };
        commit_changed_outbox(&state, "alpha", parked);
        assert_eq!(state.outbox_counts("alpha"), Some((0, 1)));
        assert_eq!(state.revision().get(), before + 2);

        commit_changed_outbox(&state, "nobody", parked);
        assert_eq!(state.revision().get(), before + 2, "not a listed account");
    }
}
