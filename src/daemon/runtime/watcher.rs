//! The per-account watcher (P5-U8, #0124): what the TUI's two watcher threads
//! did, done by the account runtime.
//!
//! Until Phase 5 every client that wanted to hear about new mail ran its own
//! watcher: `src/tui/helpers.rs` held an IMAP IDLE loop and a 60 s Graph
//! enumeration per account, each on a thread of the TUI's, each holding a
//! server connection of its own. Two clients watched twice, a client that was
//! not running watched not at all, and the daemon - the process that holds the
//! engine lock and does the ingesting - watched nothing.
//!
//! It runs here now, once per account, beside the runtime that would do the
//! ingest anyway. A round that sees the mailbox move runs one
//! [`TickKind::Quick`] tick through [`tick_and_publish`], which commits the
//! `sync.completed` every subscribed client reads, arrivals included
//! ([`mp_protocol::events::Arrival`]). The counts move with it, as one
//! [`crate::daemon::state::Change::MailboxCounts`] per mailbox whose totals
//! differ from the canonical state's, so a client's sidebar converges without
//! asking.
//!
//! No IDLE runs while that tick does, so each IMAP round starts by comparing
//! the mailbox against the state the previous round left
//! ([`crate::imap_client::watch_mailbox_since`]) and reports a change at once
//! when it moved in between: the second leg of two back-to-back moves, or mail
//! that arrived mid-tick, is ticked for straight away rather than at the next
//! scheduled tick (PERSO-240).
//!
//! # Why a watcher is not a scheduler
//!
//! This is the watch the TUI had and nothing more: it reacts to a server
//! saying something changed, and it only hears INBOX (IDLE) or the Graph inbox
//! id set. Everything it cannot hear - another mailbox, a flag changed on a
//! Graph account, a queued op waiting out its backoff, a dead IDLE connection
//! nobody noticed - is the scheduler's ([`super::scheduler`], #0134): a quick
//! tick once the account has gone `imap.sync_interval_secs` without one. A
//! tick the watcher runs pushes the scheduled one back, so the two never
//! double up.
//!
//! # What ends a watch
//!
//! The runtime it was spawned for retiring, which is what a configuration swap
//! does to an account it removed or changed (`config::reconcile`), or being
//! dropped, which is what a shutdown does. The watcher holds that runtime
//! weakly and races its retirement signal ([`AccountRuntime::retired`])
//! against every round and every pause, so a changed account never has two
//! watchers and an IDLE connection does not outlive the runtime it served. It
//! never looks its runtime up by name: after a swap the name belongs to the
//! replacement, which has its own watcher.
//!
//! A blocked runtime never watches: it holds no engine lock, so a tick it
//! started would refuse itself, and the engine that does hold the lock is
//! watching the same mailbox.

use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, Weak};
use std::time::Duration;

use log::{debug, info, warn};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::config::{AccountConfig, AuthMethod, ImapConfig};
use crate::daemon::state::CanonicalState;

use super::account::{off_thread, AccountRuntime, TickKind};
use super::publish::tick_and_publish;

/// The mailbox an IDLE round watches, which is the one the TUI watched.
const WATCHED_MAILBOX: &str = "INBOX";

/// How long one IDLE round lasts before it is renewed, in seconds.
///
/// The TUI's number. A bounded round is what makes a stopped runtime
/// observable at all, and what keeps a server that silently dropped the
/// connection from being waited on for ever.
const IDLE_ROUND_SECS: u64 = 300;

/// [`crate::imap_client::watch_mailbox`]'s answer for a round that expired
/// without the mailbox changing.
const IDLE_TIMED_OUT: i32 = 2;

/// How long the Graph poller waits between rounds.
///
/// A round is one `/messages/delta` walk from the previous round's resume
/// point, an empty page when nothing changed (PERSO-223); only a tenant that
/// refuses delta tokens still has the whole inbox listed every minute.
const GRAPH_POLL: Duration = Duration::from_secs(60);

/// First gap after a failed round, doubling to [`MAX_BACKOFF`].
const BASE_BACKOFF: Duration = Duration::from_secs(30);

/// The longest a watcher waits before trying again.
const MAX_BACKOFF: Duration = Duration::from_secs(300);

/// Start watching `cfg`'s server for `runtime`, if it has one.
///
/// A local-only account has nothing to watch and gets no task: the whole point
/// of the loop is a server connection. The handle is the test's; the daemon
/// lets the task run until the runtime it was spawned for retires.
pub fn spawn(
    runtime: &Arc<AccountRuntime>,
    canonical: Arc<CanonicalState>,
    cfg: AccountConfig,
) -> Option<JoinHandle<()>> {
    if cfg.is_local_only() {
        debug!("[watcher] {} has no server to watch", cfg.name);
        return None;
    }
    let source = if cfg.auth_method == AuthMethod::Graph {
        Source::Graph {
            client: None,
            watch: GraphWatch::default(),
        }
    } else {
        Source::Imap { since: None }
    };
    Some(tokio::spawn(watch(
        Arc::downgrade(runtime),
        runtime.retired(),
        canonical,
        cfg,
        source,
    )))
}

/// What one round watches.
enum Source {
    /// One IMAP IDLE round on [`WATCHED_MAILBOX`].
    Imap {
        /// The mailbox's state as the last round left it, which the next
        /// round compares its own SELECT against: a change that landed while
        /// the tick ran, or between two rounds, is a change, though no IDLE
        /// was running to hear it (PERSO-240). `None` before the first round.
        /// A failed round leaves it alone, so a change during the backoff is
        /// heard too.
        since: Option<crate::sync::MailboxState>,
    },
    /// One Graph round on the inbox ([`GraphWatch`]).
    Graph {
        /// Built on the first round, and again after a failed one: the token
        /// is the likeliest thing to have gone stale and it lives here.
        client: Option<crate::graph::GraphClient>,
        watch: GraphWatch,
    },
    /// A round that never ends, which is what an IDLE round looks like from
    /// outside for its first five minutes.
    #[cfg(test)]
    Never,
}

impl Source {
    fn label(&self) -> &'static str {
        match self {
            Source::Imap { .. } => "IMAP IDLE",
            Source::Graph { .. } => "Graph",
            #[cfg(test)]
            Source::Never => "nothing",
        }
    }

    /// `true` when the mailbox moved during the round.
    async fn round(&mut self, cfg: &AccountConfig) -> anyhow::Result<bool> {
        match self {
            Source::Imap { since } => idle_imap(cfg, since).await,
            Source::Graph { client, watch } => poll_graph(cfg, client, watch).await,
            #[cfg(test)]
            Source::Never => std::future::pending().await,
        }
    }

    /// Forget what a failed round may have left stale.
    fn failed(&mut self) {
        if let Source::Graph { client, .. } = self {
            *client = None;
        }
    }

    /// The pause after a round that succeeded: a poll waits, an IDLE round
    /// already did.
    fn gap(&self) -> Option<Duration> {
        matches!(self, Source::Graph { .. }).then_some(GRAPH_POLL)
    }
}

/// Resolve once `retired` goes `true` or its runtime is dropped.
async fn stopped(retired: &mut watch::Receiver<bool>) {
    let _ = retired.wait_for(|retired| *retired).await;
}

/// One account's watch, until the runtime it was spawned for retires.
///
/// Held weakly and stopped by the runtime's own signal, never by a lookup by
/// name: a swap that changes the account puts a *new* runtime under the same
/// name, and a watcher that only checked for the name would carry on with the
/// old configuration beside the new runtime's watcher. The signal is raced
/// against every round and every pause, so an IDLE connection does not outlive
/// its runtime by a round.
async fn watch(
    runtime: Weak<AccountRuntime>,
    mut retired: watch::Receiver<bool>,
    canonical: Arc<CanonicalState>,
    cfg: AccountConfig,
    mut source: Source,
) {
    info!("[watcher] watching {} over {}", cfg.name, source.label());
    let mut failures: u32 = 0;
    // The refused login last logged (PERSO-296). A refusal on the list fails
    // every round at once without dialling, so the loop stays as it is, and
    // the warning is written once per refusal rather than once per round.
    let mut logged_refusal: Option<u64> = None;

    loop {
        let round = tokio::select! {
            () = stopped(&mut retired) => break,
            round = source.round(&cfg) => round,
        };
        let pause = match round {
            Ok(changed) => {
                failures = 0;
                if changed {
                    let Some(runtime) = runtime.upgrade() else {
                        break;
                    };
                    info!("[watcher] {} changed; ticking", cfg.name);
                    tick_and_publish(&runtime, &canonical, TickKind::Quick).await;
                }
                source.gap()
            }
            Err(e) => {
                source.failed();
                failures = failures.saturating_add(1);
                let refusal = crate::login_gate::login_rejected(&e).and_then(|r| r.entry());
                if refusal.is_some() && refusal == logged_refusal {
                    debug!(
                        "[watcher] watching {} failed ({failures} in a row): {e:#}",
                        cfg.name
                    );
                } else {
                    logged_refusal = refusal.or(logged_refusal);
                    warn!(
                        "[watcher] watching {} failed ({failures} in a row): {e:#}",
                        cfg.name
                    );
                }
                Some(backoff(failures))
            }
        };
        if let Some(pause) = pause {
            tokio::select! {
                () = stopped(&mut retired) => break,
                () = tokio::time::sleep(pause) => {}
            }
        }
    }
    info!("[watcher] {}'s runtime retired; stopped watching", cfg.name);
}

/// The gap after `failures` consecutive failures: the TUI's curve, capped.
fn backoff(failures: u32) -> Duration {
    let doubled = BASE_BACKOFF.saturating_mul(1u32 << failures.saturating_sub(1).min(8));
    doubled.min(MAX_BACKOFF)
}

/// One IDLE round: `true` when the mailbox moved, during the round or since
/// the state `since` holds, `false` when the round expired. `since` takes the
/// state the round leaves for the next one.
async fn idle_imap(
    cfg: &AccountConfig,
    since: &mut Option<crate::sync::MailboxState>,
) -> anyhow::Result<bool> {
    let cfg = Arc::new(cfg.clone());
    let baseline = since.clone();
    let (code, state) = off_thread("the IDLE watch", move || async move {
        let imap = ImapConfig::load(&cfg)?;
        crate::imap_client::watch_mailbox_since(
            &imap,
            WATCHED_MAILBOX,
            Some(IDLE_ROUND_SECS),
            baseline.as_ref(),
        )
        .await
    })
    .await
    .and_then(|inner| inner)?;
    *since = Some(state);
    Ok(code != IDLE_TIMED_OUT)
}

/// One Graph round on the inbox: `true` when it changed since the previous
/// round ([`GraphWatch::round`]).
async fn poll_graph(
    cfg: &AccountConfig,
    client: &mut Option<crate::graph::GraphClient>,
    watch: &mut GraphWatch,
) -> anyhow::Result<bool> {
    match client.as_mut() {
        Some(existing) => {
            let graph = crate::config::GraphConfig::load(cfg)?;
            existing.refresh_token(&graph).await?;
        }
        None => {
            let graph = crate::config::GraphConfig::load(cfg)?;
            *client = Some(crate::graph::GraphClient::new_async(&graph).await?);
        }
    }
    let client = client.as_ref().expect("the client was built above");
    watch.round(client).await
}

/// What a Graph round asks of the inbox: [`crate::graph::GraphClient`] in the
/// daemon, a fake in the tests.
trait InboxProbe {
    /// A resume point describing the inbox now, `None` when Graph gave none.
    fn mint(&self) -> impl Future<Output = Option<String>>;
    /// What changed since the resume point `link`, with the next one.
    fn walk(
        &self,
        link: &str,
    ) -> impl Future<Output = Result<crate::graph::FolderDelta, crate::graph::DeltaDiscard>>;
    /// The `internetMessageId` of every message in the inbox.
    fn ids(&self) -> impl Future<Output = anyhow::Result<HashSet<String>>>;
}

impl InboxProbe for crate::graph::GraphClient {
    async fn mint(&self) -> Option<String> {
        self.mint_delta_token(WATCHED_GRAPH_FOLDER).await
    }

    async fn walk(
        &self,
        link: &str,
    ) -> Result<crate::graph::FolderDelta, crate::graph::DeltaDiscard> {
        self.walk_delta(link).await
    }

    async fn ids(&self) -> anyhow::Result<HashSet<String>> {
        let folder = self.enumerate_folder(WATCHED_GRAPH_FOLDER).await?;
        Ok(folder.entries.into_keys().collect())
    }
}

/// The Graph folder a watcher hears.
const WATCHED_GRAPH_FOLDER: &str = "inbox";

/// What the Graph rounds of one watcher carry from one to the next
/// (PERSO-223).
///
/// A round walks `/messages/delta` from the resume point the previous one
/// left, which answers what changed since, arrivals, removals and read state
/// alike, in one request when nothing did, where it used to list the whole
/// inbox every minute. Without a resume point, on the first round and after a
/// walk Graph refused (an expired token, a failed request), the round mints
/// one describing the inbox now (`$deltatoken=latest`) and lists nothing.
/// Only when Graph gives no token at all does the round list the inbox and
/// compare the *set* of ids, because one arrival plus one archive inside the
/// same interval leaves the count untouched.
///
/// The first look only records, because a watcher that reported a change on
/// it would sync every account once per daemon start for no reason; a later
/// round that has to start over reports one, since what changed while it had
/// no resume point is unknown and one sync settles it.
#[derive(Debug, Default)]
struct GraphWatch {
    /// The resume point of the next walk.
    token: Option<String>,
    /// The inbox's ids, for a tenant that gives no delta token.
    known: Option<HashSet<String>>,
    /// Whether a round has looked at the inbox yet.
    looked: bool,
}

impl GraphWatch {
    /// `true` when the inbox changed since the previous round.
    async fn round<P: InboxProbe>(&mut self, probe: &P) -> anyhow::Result<bool> {
        if let Some(link) = self.token.take() {
            match probe.walk(&link).await {
                Ok(delta) => {
                    self.token = Some(delta.delta_link);
                    return Ok(!delta.changed.is_empty() || delta.removed > 0);
                }
                Err(why) => {
                    debug!("[watcher] the inbox's delta was given up ({why:?}); starting over")
                }
            }
        }
        let started_over = std::mem::replace(&mut self.looked, true);
        if let Some(link) = probe.mint().await {
            self.token = Some(link);
            self.known = None;
            return Ok(started_over);
        }
        let ids = match probe.ids().await {
            Ok(ids) => ids,
            Err(e) => {
                self.looked = started_over;
                return Err(e);
            }
        };
        let changed = match &self.known {
            Some(previous) => *previous != ids,
            None => started_over,
        };
        self.known = Some(ids);
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The curve widens and stops widening, and it never dips below the first
    /// gap: backing *off* may not retry sooner.
    #[test]
    fn the_backoff_widens_to_the_cap_and_never_dips_below_the_base() {
        assert_eq!(backoff(0), BASE_BACKOFF);
        assert_eq!(backoff(1), BASE_BACKOFF);
        assert_eq!(backoff(2), BASE_BACKOFF * 2);
        let widening: Vec<Duration> = (1..=10).map(backoff).collect();
        for pair in widening.windows(2) {
            assert!(pair[1] >= pair[0], "the curve narrowed: {widening:?}");
        }
        assert_eq!(backoff(10), MAX_BACKOFF);
    }

    /// An inbox that hands out resume points: each names the ids the inbox
    /// held when it was minted, and a walk answers what differs since.
    #[derive(Default)]
    struct FakeInbox {
        ids: std::cell::RefCell<HashSet<String>>,
        minted: std::cell::RefCell<Vec<HashSet<String>>>,
        /// Graph gives this tenant no delta token.
        no_tokens: bool,
        /// The next walk is answered 410.
        expire_next: std::cell::Cell<bool>,
        /// `mint`, `walk`, `list`, in order.
        log: std::cell::RefCell<Vec<&'static str>>,
    }

    impl FakeInbox {
        fn holding(ids: &[&str]) -> FakeInbox {
            let inbox = FakeInbox::default();
            inbox.set(ids);
            inbox
        }

        fn set(&self, ids: &[&str]) {
            *self.ids.borrow_mut() = ids.iter().map(|id| id.to_string()).collect();
        }

        fn token(&self) -> String {
            let mut minted = self.minted.borrow_mut();
            minted.push(self.ids.borrow().clone());
            format!("delta:{}", minted.len() - 1)
        }

        fn took(&self) -> Vec<&'static str> {
            std::mem::take(&mut *self.log.borrow_mut())
        }
    }

    impl InboxProbe for FakeInbox {
        async fn mint(&self) -> Option<String> {
            self.log.borrow_mut().push("mint");
            (!self.no_tokens).then(|| self.token())
        }

        async fn walk(
            &self,
            link: &str,
        ) -> Result<crate::graph::FolderDelta, crate::graph::DeltaDiscard> {
            self.log.borrow_mut().push("walk");
            if self.expire_next.take() {
                return Err(crate::graph::DeltaDiscard::Expired);
            }
            let index: usize = link.trim_start_matches("delta:").parse().unwrap();
            let then = self.minted.borrow()[index].clone();
            let now = self.ids.borrow().clone();
            let changed = now
                .difference(&then)
                .map(|id| {
                    let entry = crate::graph::FolderEntry {
                        graph_id: format!("AAMk-{id}"),
                        is_read: false,
                        last_verb: None,
                        received: None,
                    };
                    (id.clone(), entry)
                })
                .collect();
            Ok(crate::graph::FolderDelta {
                changed,
                removed: then.difference(&now).count(),
                delta_link: self.token(),
                pages: 1,
            })
        }

        async fn ids(&self) -> anyhow::Result<HashSet<String>> {
            self.log.borrow_mut().push("list");
            Ok(self.ids.borrow().clone())
        }
    }

    /// A Graph round walks the delta from the previous round's resume point
    /// and lists nothing (PERSO-223): the first look only records, a round
    /// with nothing new is quiet, and one arrival plus one archive, which
    /// leave the count as it was, is a change.
    #[tokio::test]
    async fn a_graph_round_walks_the_delta_and_never_lists_the_inbox() {
        let inbox = FakeInbox::holding(&["<a@x>", "<b@x>"]);
        let mut watch = GraphWatch::default();
        assert!(
            !watch.round(&inbox).await.unwrap(),
            "the first look records"
        );
        assert!(!watch.round(&inbox).await.unwrap());
        inbox.set(&["<a@x>", "<c@x>"]);
        assert!(watch.round(&inbox).await.unwrap());
        assert!(!watch.round(&inbox).await.unwrap());
        assert_eq!(inbox.took(), ["mint", "walk", "walk", "walk"]);
    }

    /// A walk Graph refuses starts over from a new resume point without a
    /// listing, and that round reports a change, since what moved while the
    /// token was dead is unknown; the round after is quiet again.
    #[tokio::test]
    async fn an_expired_delta_starts_over_and_reports_a_change_once() {
        let inbox = FakeInbox::holding(&["<a@x>"]);
        let mut watch = GraphWatch::default();
        watch.round(&inbox).await.unwrap();
        inbox.expire_next.set(true);
        assert!(watch.round(&inbox).await.unwrap());
        assert!(!watch.round(&inbox).await.unwrap());
        assert_eq!(inbox.took(), ["mint", "walk", "mint", "walk"]);
    }

    /// A tenant that gives no delta token has its inbox listed each round,
    /// compared as a set of ids, as before.
    #[tokio::test]
    async fn without_delta_tokens_a_graph_round_compares_the_listed_ids() {
        let inbox = FakeInbox {
            no_tokens: true,
            ..FakeInbox::holding(&["<a@x>", "<b@x>"])
        };
        let mut watch = GraphWatch::default();
        assert!(
            !watch.round(&inbox).await.unwrap(),
            "the first look records"
        );
        assert!(!watch.round(&inbox).await.unwrap());
        inbox.set(&["<a@x>", "<c@x>"]);
        assert!(watch.round(&inbox).await.unwrap());
        assert_eq!(
            inbox.took(),
            ["mint", "list", "mint", "list", "mint", "list"]
        );
    }

    fn runtime(dir: &std::path::Path) -> Arc<AccountRuntime> {
        use super::super::account::{DrainHook, TickHooks};
        use futures::future::FutureExt;
        let quiet: DrainHook = Arc::new(|_ctx| async { String::new() }.boxed());
        let hooks = TickHooks {
            outbox: Arc::clone(&quiet),
            mutations: quiet,
            body: Arc::new(|_ctx| async { Ok(()) }.boxed()),
        };
        let cfg = AccountConfig {
            name: "alpha".to_string(),
            ..Default::default()
        };
        Arc::new(AccountRuntime::start_at_with_hooks(dir, cfg, 1, hooks).expect("a start"))
    }

    /// A swap that changes an account retires the old runtime and starts a new
    /// one under the same name: the old watcher stops mid-round, and exactly
    /// one watcher, the replacement's, is left.
    #[tokio::test]
    async fn a_replaced_runtime_leaves_exactly_one_watcher() {
        let canonical = Arc::new(CanonicalState::new(
            crate::daemon::state::InstanceId::new("test"),
            Vec::new(),
        ));
        let cfg = AccountConfig {
            name: "alpha".to_string(),
            ..Default::default()
        };
        let (first_dir, second_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());

        let old = runtime(first_dir.path());
        let old_watch = tokio::spawn(watch(
            Arc::downgrade(&old),
            old.retired(),
            Arc::clone(&canonical),
            cfg.clone(),
            Source::Never,
        ));
        // The swap: retire and drop the old one, start its replacement.
        let new = runtime(second_dir.path());
        let new_watch = tokio::spawn(watch(
            Arc::downgrade(&new),
            new.retired(),
            Arc::clone(&canonical),
            cfg,
            Source::Never,
        ));
        assert!(old.retire(Duration::from_secs(1)).await);

        tokio::time::timeout(Duration::from_secs(5), old_watch)
            .await
            .expect("the old watcher stopped inside its round")
            .expect("the old watcher's task");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !new_watch.is_finished(),
            "the replacement's watcher is still watching"
        );

        // A runtime dropped without a retire (the shutdown) stops its watcher too.
        drop(new);
        tokio::time::timeout(Duration::from_secs(5), new_watch)
            .await
            .expect("a dropped runtime stops its watcher")
            .expect("the new watcher's task");
    }
}
