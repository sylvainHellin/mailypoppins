//! An account's engine turn, watched (PERSO-394).
//!
//! Every tick, drain, send and drafts reconcile of an account takes the one
//! turn of its [`AccountRuntime`](super::account::AccountRuntime) and holds it
//! across awaits, so an operation that never returns (a request waiting on a
//! dead connection) stalls the whole account, and its only trace used to be
//! the log lines that stopped coming.
//!
//! [`Turn`] is that async mutex plus who holds it and since when. Each
//! [`Turn::take`] starts a watchdog task that logs one WARN once the holder
//! has kept the turn for the threshold ([`stuck_after`]) and one more per
//! further threshold period, never one per tick; when a holder that went past
//! it lets go, one INFO line says after how long. [`Turn::stuck`] is what
//! `daemon.status` and `diagnostic.health` report per account.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use log::{info, warn};
use mp_protocol::daemon::StuckTurn;
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// The shortest threshold: a holder this long is past anything an account
/// does in one stretch under the turn. A quick tick's sync is bounded by its
/// body budget, a full one on IMAP lets go of the turn between two slices of
/// that budget, and a drain, a send or a drafts reconcile is a few requests.
const STUCK_FLOOR: Duration = Duration::from_secs(15 * 60);

/// What is left to a bounded holder past its own ceiling before it counts as
/// stuck: its bookkeeping after the cut-off.
const STUCK_MARGIN: Duration = Duration::from_secs(5 * 60);

/// The longest threshold: a day, past which a hold is stuck whatever the
/// configured body budget says.
const STUCK_CEILING: Duration = Duration::from_secs(24 * 3_600);

/// The longest body-fetch deadline the threshold reads: the config accepts
/// any value, and twenty of an unbounded one overflow a [`Duration`].
/// Twenty hours of ceiling is already past [`STUCK_CEILING`].
pub(crate) const WATCHED_DEADLINE: Duration = Duration::from_secs(3_600);

/// How long an operation may hold the turn before the watchdog speaks: the
/// [`STUCK_FLOOR`], or the longest bounded hold (`ceiling`, a quick Graph
/// pass's twenty body-fetch deadlines) plus [`STUCK_MARGIN`] when that is
/// longer, so an account with a generous body budget is not warned about a
/// pass that is only slow; never more than [`STUCK_CEILING`].
pub(crate) fn stuck_after(ceiling: Option<Duration>) -> Duration {
    ceiling.map_or(STUCK_FLOOR, |ceiling| {
        ceiling
            .saturating_add(STUCK_MARGIN)
            .clamp(STUCK_FLOOR, STUCK_CEILING)
    })
}

/// A duration in seconds as a person reads it in a log or a status line:
/// `3h12m`, `15m`, `42s`; the seconds go once there are minutes.
pub(crate) fn hours_minutes(secs: u64) -> String {
    let (hours, minutes) = (secs / 3_600, (secs / 60) % 60);
    if hours > 0 {
        format!("{hours}h{minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{secs}s")
    }
}

/// The current holder of a turn.
struct Holder {
    /// What holds it, in words, e.g. `the drafts reconcile`.
    operation: String,
    /// When it took the turn, on tokio's clock (paused in tests).
    since: Instant,
    /// The same moment on the wall clock, for the status answer.
    since_wall: chrono::DateTime<chrono::Utc>,
}

type Slot = Arc<Mutex<Option<Holder>>>;

fn lock(slot: &Slot) -> MutexGuard<'_, Option<Holder>> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// An account's engine turn: an async mutex, its holder and the watchdog's
/// threshold.
pub(crate) struct Turn {
    account: String,
    mutex: tokio::sync::Mutex<()>,
    holder: Slot,
    after: Duration,
}

impl Turn {
    /// A free turn of `account`, warned about past `after`.
    pub(crate) fn new(account: String, after: Duration) -> Self {
        Self {
            account,
            mutex: tokio::sync::Mutex::new(()),
            holder: Arc::new(Mutex::new(None)),
            after,
        }
    }

    /// Wait for the turn and hold it as `operation`.
    pub(crate) async fn take(&self, operation: impl Into<String>) -> TurnGuard<'_> {
        let guard = self.mutex.lock().await;
        let since = Instant::now();
        *lock(&self.holder) = Some(Holder {
            operation: operation.into(),
            since,
            since_wall: chrono::Utc::now(),
        });
        // Outside a tokio runtime there is no clock to watch with; every
        // caller in the daemon runs on one.
        let watchdog = tokio::runtime::Handle::try_current().ok().map(|handle| {
            handle.spawn(watch(
                self.account.clone(),
                Arc::clone(&self.holder),
                since,
                self.after,
            ))
        });
        TurnGuard {
            turn: self,
            since,
            watchdog,
            _guard: guard,
        }
    }

    /// Whether something holds the turn right now.
    pub(crate) fn held(&self) -> bool {
        self.mutex.try_lock().is_err()
    }

    /// The holder, once it has held the turn for the threshold or longer.
    pub(crate) fn stuck(&self) -> Option<StuckTurn> {
        let holder = lock(&self.holder);
        let holder = holder.as_ref()?;
        let held = holder.since.elapsed();
        (held >= self.after).then(|| StuckTurn {
            operation: holder.operation.clone(),
            since: holder
                .since_wall
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            held_secs: held.as_secs(),
        })
    }
}

/// The watchdog of one hold: a WARN at the threshold and one per further
/// threshold period, for as long as the hold that started at `since` lasts.
async fn watch(account: String, holder: Slot, since: Instant, after: Duration) {
    let mut periods = 1;
    loop {
        tokio::time::sleep_until(since + after * periods).await;
        let operation = match lock(&holder).as_ref() {
            Some(holder) if holder.since == since => holder.operation.clone(),
            _ => return,
        };
        warn!(
            "[daemon] {account}: {operation} has held the account's turn for {}; \
             nothing else on the account runs until it lets go",
            hours_minutes(since.elapsed().as_secs())
        );
        periods += 1;
    }
}

/// A held turn: dropping it lets go, stops its watchdog and, when the hold
/// went past the threshold, logs after how long.
pub struct TurnGuard<'a> {
    turn: &'a Turn,
    since: Instant,
    watchdog: Option<JoinHandle<()>>,
    _guard: tokio::sync::MutexGuard<'a, ()>,
}

impl TurnGuard<'_> {
    /// Name what holds the turn from here on, e.g. the step of a tick, while
    /// keeping the time it was taken.
    pub fn relabel(&self, operation: impl Into<String>) {
        if let Some(holder) = lock(&self.turn.holder).as_mut() {
            holder.operation = operation.into();
        }
    }
}

impl Drop for TurnGuard<'_> {
    fn drop(&mut self) {
        if let Some(watchdog) = self.watchdog.take() {
            watchdog.abort();
        }
        let Some(holder) = lock(&self.turn.holder).take() else {
            return;
        };
        let held = self.since.elapsed();
        if held >= self.turn.after {
            info!(
                "[daemon] {}: {} released the account's turn after {}",
                self.turn.account,
                holder.operation,
                hours_minutes(held.as_secs())
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duration_reads_in_hours_and_minutes() {
        assert_eq!(hours_minutes(42), "42s");
        assert_eq!(hours_minutes(15 * 60 + 1), "15m");
        assert_eq!(hours_minutes(3 * 3_600 + 12 * 60 + 41), "3h12m");
        assert_eq!(hours_minutes(26 * 3_600), "26h0m");
    }

    /// The default body budget of 30s puts a quick Graph pass's ceiling at
    /// ten minutes, under the floor; a larger budget moves the threshold.
    #[test]
    fn the_threshold_stays_above_the_longest_bounded_hold() {
        assert_eq!(stuck_after(None), Duration::from_secs(900));
        assert_eq!(
            stuck_after(Some(Duration::from_secs(600))),
            Duration::from_secs(900)
        );
        assert_eq!(
            stuck_after(Some(Duration::from_secs(1_200))),
            Duration::from_secs(1_500)
        );
    }

    /// No ceiling, however large, overflows the threshold.
    #[test]
    fn the_threshold_is_bounded() {
        assert_eq!(
            stuck_after(Some(Duration::MAX)),
            Duration::from_secs(24 * 3_600)
        );
    }
}
