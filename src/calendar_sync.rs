//! The calendar sync of one account (PERSO-200, `.agents/plans/calendar.md`,
//! "Sync"): the backend's calendars and the events of the rolling window into
//! the store's calendar cache ([`crate::store::calendar`]).
//!
//! A sync lists the calendars, stores them, and syncs each calendar's window
//! from its stored token. The token is passed only while it is still good for
//! the window: a token is bound to the window it was minted for (Graph's
//! delta), so a moved window, or a baseline older than
//! [`REBASELINE_AFTER`], starts a fresh baseline instead.
//!
//! The daemon runs [`poll_account`] after the mail pass of every tick, and
//! [`sync_account`] again right after a write (`event.respond`). Both go
//! through [`account_lock`], so a tick and a write never sync one account's
//! cache side by side from the same token.
//!
//! [`invite_event`] answers which server event an invitation mail stands for,
//! asking the backend once per mail and remembering the answer in the store.
//! [`apply_mailed_replies`] hands the attendees' replies that came by mail to
//! a backend whose server never sees them (PERSO-348).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};

use chrono::{DateTime, Duration, Utc};
use log::{info, warn};

use crate::calendar_backend::{backend_for, BackendResult, CalendarBackend, CalendarBackendError};
use crate::calendar_model::{window_for, EventId};
use crate::config::AccountConfig;
use crate::store::calendar as cache;
use crate::store::Store;

/// One async lock per account name, held across a whole sync.
static ACCOUNT_LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

/// The lock every sync of `account`'s calendar cache holds.
pub fn account_lock(account: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = ACCOUNT_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(locks.entry(account.to_string()).or_default())
}

/// How old a calendar's last baseline may grow before the next sync takes a
/// fresh one over the current window (the daily re-baseline of the plan's
/// "Sync"). The window is day-aligned ([`window_for`]), so it moves at the
/// first sync of each UTC day anyway; the age bound also covers a clock that
/// went backwards.
pub const REBASELINE_AFTER: Duration = Duration::days(1);

/// What one account sync did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncReport {
    /// The calendars the backend listed.
    pub calendars: usize,
    /// Events written, across calendars.
    pub upserts: usize,
    /// Events removed by an incremental sync, across calendars.
    pub removed: usize,
    /// Calendars whose window was replaced by a baseline.
    pub baselines: usize,
    /// Calendars whose cached rows the sync moved ([`cache::apply_sync`]).
    pub moved: usize,
    /// Calendars that failed, with why; the others synced regardless.
    pub failed: Vec<(String, String)>,
}

impl SyncReport {
    /// Whether the sync moved the cache: an event added, removed or changed.
    /// A baseline, a refused token included, that reads back what the cache
    /// held moved nothing, and neither did a clean incremental sync.
    pub fn changed(&self) -> bool {
        self.moved > 0
    }
}

/// What [`poll_account`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Polled {
    /// The account has no calendar backend.
    NoBackend,
    /// The sync ran; some calendars may have failed beside the others.
    Synced(SyncReport),
    /// The sync failed as a whole, with why.
    Failed {
        error: String,
        /// The sign-in lacks the calendar scope, which the diagnostics
        /// already prompt about, so a tick that reports the mail pass
        /// leaves it out of the log.
        missing_scope: bool,
    },
}

impl Polled {
    /// Whether the sync moved the account's calendar cache.
    pub fn changed(&self) -> bool {
        matches!(self, Polled::Synced(report) if report.changed())
    }
}

/// The calendar half of a daemon tick on `account`: connect its backend and
/// sync it, under [`account_lock`], then apply the attendees' replies that
/// came by mail where its server leaves them to the client
/// ([`apply_mailed_replies`]), syncing again what they changed. The mail
/// pass of the tick ran first, so a reply that just arrived is applied.
///
/// An account without a backend does nothing. Nothing is logged here: the
/// tick of a mail account reports the mail pass and logs this failure
/// beside it, and the tick of a calendar-only account (PERSO-318) reports
/// this as its own outcome.
pub async fn poll_account(account: &AccountConfig, now: DateTime<Utc>) -> Polled {
    let name = account.name.as_str();
    let result = async {
        let Some(backend) = backend_for(account).await? else {
            return Ok(None);
        };
        let store = Store::open(crate::config::store_path(name))?;
        let lock = account_lock(name);
        let _held = lock.lock().await;
        let report = sync_account(&store, &backend, name, now).await?;
        let blobs = crate::store::BlobStore::for_account(name);
        if apply_mailed_replies(&store, &blobs, &backend, name).await? == 0 {
            return Ok(Some(report));
        }
        // The copies the replies changed, read back into the cache.
        let mut again = sync_account(&store, &backend, name, now).await?;
        again.moved += report.moved;
        Ok(Some(again))
    }
    .await;
    match result {
        Ok(None) => Polled::NoBackend,
        Ok(Some(report)) => Polled::Synced(report),
        Err(err) => Polled::Failed {
            missing_scope: matches!(err, CalendarBackendError::MissingScope { .. }),
            error: err.to_string(),
        },
    }
}

/// The server event the invitation mail `row_id` of `account` stands for.
///
/// Asked of the backend once under the key [`invite_server_key`] names, and
/// remembered in the store, a miss included; a mail with no such key stands
/// for nothing known. A failed lookup is logged and not remembered, so the
/// next `message.invite` asks again.
pub async fn invite_event(account: &AccountConfig, row_id: i64) -> Option<EventId> {
    let name = account.name.as_str();
    let server_id = {
        let store = Store::open(crate::config::store_path(name)).ok()?;
        let blobs = crate::store::BlobStore::for_account(name);
        let server_id = invite_server_key(&store, &blobs, account, row_id).ok()??;
        if let Ok(Some(known)) = cache::cached_invite_event(&store, name, row_id, &server_id) {
            return known;
        }
        server_id
    };
    let looked_up = async {
        match backend_for(account).await? {
            Some(backend) => backend.event_for_message(&server_id).await,
            None => Ok(None),
        }
    }
    .await;
    match looked_up {
        Ok(event) => {
            let remembered = Store::open(crate::config::store_path(name)).and_then(|store| {
                cache::remember_invite_event(&store, name, row_id, &server_id, event.as_deref())
            });
            if let Err(err) = remembered {
                warn!("[calendar] {name}: remembering an invitation's event: {err:#}");
            }
            event
        }
        Err(err) => {
            warn!("[calendar] {name}: looking up the event of invitation row {row_id}: {err}");
            None
        }
    }
}

/// What the backend of `account` looks the invitation mail `row_id` up
/// under: the mail's Message-ID on an EWS account, whose mail comes over
/// IMAP; the `UID` of its stored invitation on a CalDAV account, the key its
/// server event shares (D8), with the occurrence its `RECURRENCE-ID` names
/// ([`crate::calendar_backend::caldav::invite_key`]); and its Graph id
/// otherwise, `None` on a row no
/// listing has bound to one (an IMAP row of any other account).
fn invite_server_key(
    store: &Store,
    blobs: &crate::store::BlobStore,
    account: &AccountConfig,
    row_id: i64,
) -> anyhow::Result<Option<String>> {
    match account.calendar_backend() {
        crate::config::CalendarBackendKind::Ews => crate::store::read::message_id(store, row_id),
        crate::config::CalendarBackendKind::Caldav => Ok(crate::store::read::load_invite_ics(
            store, blobs, row_id,
        )
        .and_then(|ics| {
            crate::calendar_backend::caldav::invite_key(&ics, crate::calendar_model::local_zone())
        })),
        _ => crate::store::read::graph_id(store, row_id),
    }
}

/// Sync `account`'s calendars from `backend` into `store` as of `now`.
///
/// A missing scope fails the whole account, so the clients can prompt for a
/// new sign-in, and so does a refused login, which no later calendar of the
/// pass may ask the server again; any other failure of one calendar is
/// reported in [`SyncReport::failed`] and leaves that calendar's cache and
/// token as they were.
pub async fn sync_account<B: CalendarBackend>(
    store: &Store,
    backend: &B,
    account: &str,
    now: DateTime<Utc>,
) -> BackendResult<SyncReport> {
    let calendars = backend.list_calendars().await?;
    cache::upsert_calendars(store, account, &calendars)?;
    backend.remember_series(cache::load_series(store, account)?);
    let window = window_for(now);
    let mut report = SyncReport {
        calendars: calendars.len(),
        ..Default::default()
    };
    for calendar in &calendars {
        let state = cache::load_sync_state(store, account, &calendar.id)?;
        let token = state
            .filter(|state| state.window == window && now - state.baselined_at < REBASELINE_AFTER)
            .and_then(|state| state.token);
        let baseline = token.is_none();
        match backend.sync_window(calendar, window, token).await {
            Ok(mut result) => {
                // A sync asked for without a token is a baseline whatever the
                // backend says: the rows of a former window must go.
                result.full_resync |= baseline;
                let moved = cache::apply_sync(store, account, &calendar.id, &result, window, now)?;
                report.moved += usize::from(moved);
                report.upserts += result.upserts.len();
                report.removed += result.removed.len();
                report.baselines += usize::from(result.full_resync);
            }
            Err(
                err @ (CalendarBackendError::MissingScope { .. }
                | CalendarBackendError::LoginRefused(_)),
            ) => return Err(err),
            Err(err) => {
                warn!(
                    "[calendar] {account}: syncing {} failed: {err}",
                    calendar.name
                );
                report.failed.push((calendar.id.clone(), err.to_string()));
            }
        }
    }
    info!(
        "[calendar] {account}: {} calendar(s), {} event(s) written, {} removed, {} baseline(s), \
         {} moved, {} failed",
        report.calendars,
        report.upserts,
        report.removed,
        report.baselines,
        report.moved,
        report.failed.len()
    );
    Ok(report)
}

/// The reply mails of each account this process has handed its backend,
/// applied or found to change nothing (older than the copy, say): asked
/// once each per run of the daemon, so a stale reply costs no request on
/// every tick. A failed attempt is not remembered and is tried again.
static HANDLED_REPLIES: LazyLock<Mutex<HashSet<(String, i64)>>> = LazyLock::new(Mutex::default);

/// Apply the attendees' replies that came by mail to the copies the user
/// organizes, when `backend`'s server leaves them to the client (a CalDAV
/// server without `calendar-auto-schedule`, PERSO-348); how many it
/// applied.
///
/// The winner per attendee, event and occurrence is the reply of the
/// highest `(SEQUENCE, DTSTAMP)` in the account's mail, the user's own in
/// Sent left out, and it goes to the backend only while the cache shows
/// that attendee of an event the user organizes in another status, so a
/// pass after the sync that brought the answer back asks nothing; the
/// backend checks the `SEQUENCE` against the copy itself
/// ([`CalendarBackend::apply_reply`]).
pub async fn apply_mailed_replies<B: CalendarBackend>(
    store: &Store,
    blobs: &crate::store::BlobStore,
    backend: &B,
    account: &str,
) -> BackendResult<usize> {
    if !backend.applies_replies().await? {
        return Ok(0);
    }
    let invites = crate::reconcile::load_invites(store, blobs, account);
    let mut winners: HashMap<(String, Option<String>, String), &crate::reconcile::InviteMessage> =
        HashMap::new();
    for invite in invites
        .iter()
        .filter(|invite| invite.method() == "REPLY" && !invite.is_sent_copy())
    {
        let (Some(uid), Some(attendee)) = (invite.uid(), invite.parsed.attendees.first()) else {
            continue;
        };
        let key = (
            uid.to_string(),
            invite.occurrence_key(),
            attendee.address.trim().to_lowercase(),
        );
        let rank = |invite: &crate::reconcile::InviteMessage| {
            (invite.parsed.sequence, invite.dtstamp().to_string())
        };
        if winners
            .get(&key)
            .is_none_or(|held| rank(invite) > rank(held))
        {
            winners.insert(key, invite);
        }
    }
    let mut applied = 0;
    for ((uid, occurrence, attendee), invite) in winners {
        let status = &invite.parsed.attendees[0].status;
        let shown_otherwise = cache::events_with_uid(store, account, &uid)?
            .iter()
            .any(|event| {
                event.is_organizer
                    && occurrence.as_ref().is_none_or(|key| {
                        event
                            .recurrence_id
                            .as_deref()
                            .map(crate::reconcile::occurrence_key)
                            == Some(key.clone())
                    })
                    && event.attendees.iter().any(|known| {
                        known.email.eq_ignore_ascii_case(&attendee)
                            && serde_json::to_value(known.status)
                                .ok()
                                .and_then(|word| word.as_str().map(str::to_string))
                                .as_deref()
                                != Some(status.as_str())
                    })
            });
        let handled = (account.to_string(), invite.row_id);
        let asked = HANDLED_REPLIES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&handled);
        if !shown_otherwise || asked {
            continue;
        }
        let Some(ics) = crate::store::read::load_invite_ics(store, blobs, invite.row_id) else {
            continue;
        };
        match backend.apply_reply(&ics).await {
            Ok(changed) => applied += usize::from(changed),
            Err(
                err @ (CalendarBackendError::MissingScope { .. }
                | CalendarBackendError::LoginRefused(_)),
            ) => return Err(err),
            Err(err) => {
                warn!("[calendar] {account}: applying {attendee}'s reply to {uid} failed: {err}");
                continue;
            }
        }
        HANDLED_REPLIES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(handled);
    }
    if applied > 0 {
        info!("[calendar] {account}: applied {applied} reply(ies) that came by mail");
    }
    Ok(applied)
}

/// Drop `account`'s calendar cache, keeping which calendars are hidden, and
/// sync it afresh (`calendar.rebuild` on an account with a backend).
pub async fn rebuild_account<B: CalendarBackend>(
    store: &Store,
    backend: &B,
    account: &str,
    now: DateTime<Utc>,
) -> BackendResult<SyncReport> {
    cache::drop_calendar_cache(store, account)?;
    sync_account(store, backend, account, now).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar_backend::fake::FakeCalendarBackend;
    use crate::calendar_backend::SyncResult;
    use crate::calendar_model::{CalendarWindow, Event, EventTime};
    use chrono::TimeZone;

    fn open() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        (dir, store)
    }

    fn at(d: u32, h: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, d, h, 0, 0).unwrap()
    }

    fn november() -> CalendarWindow {
        CalendarWindow {
            start: at(1, 0),
            end: Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap(),
        }
    }

    fn cached(store: &Store, visible_only: bool) -> Vec<String> {
        cache::events_in_range(store, &["evoqs"], november(), chrono_tz::UTC, visible_only)
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect()
    }

    fn event(fake: &FakeCalendarBackend, id: &str) -> Event {
        fake.events().into_iter().find(|e| e.id == id).unwrap()
    }

    #[tokio::test]
    async fn a_second_sync_brings_the_additions_changes_and_deletions() {
        let (_dir, store) = open();
        let fake = FakeCalendarBackend::canned();
        let first = sync_account(&store, &fake, "evoqs", at(1, 8))
            .await
            .unwrap();
        assert_eq!(first.calendars, 2);
        assert_eq!(first.baselines, 2);
        assert_eq!(
            cached(&store, false),
            ["ev-meeting", "ev-holiday", "ev-weekly-2"]
        );

        let mut meeting = event(&fake, "ev-meeting");
        meeting.summary = "Project review, moved".into();
        meeting.time = EventTime::timed(at(4, 9), at(4, 10), "Europe/Berlin").unwrap();
        fake.put_event(meeting.clone());
        let mut added = meeting.clone();
        added.id = "ev-new".into();
        added.uid = "ev-new@example.com".into();
        added.time = EventTime::timed(at(2, 9), at(2, 10), "Europe/Berlin").unwrap();
        fake.put_event(added);
        fake.remove_event("ev-weekly-2");

        let second = sync_account(&store, &fake, "evoqs", at(1, 9))
            .await
            .unwrap();
        assert_eq!(second.baselines, 0);
        assert_eq!(second.upserts, 2);
        assert_eq!(
            cached(&store, false),
            ["ev-new", "ev-meeting", "ev-holiday"]
        );
        assert_eq!(
            cache::get_event(&store, "evoqs", "ev-meeting").unwrap(),
            Some(meeting)
        );
        let state = cache::load_sync_state(&store, "evoqs", "cal-main")
            .unwrap()
            .unwrap();
        assert_eq!(state.baselined_at, at(1, 8));
        assert_eq!(state.synced_at, at(1, 9));
        assert_eq!(state.path.as_deref(), Some("fake"));
    }

    #[tokio::test]
    async fn a_refused_token_replaces_the_cached_window() {
        let (_dir, store) = open();
        let fake = FakeCalendarBackend::canned();
        sync_account(&store, &fake, "evoqs", at(1, 8))
            .await
            .unwrap();
        // A row the server never had, which only a replacement removes.
        let mut ghost = event(&fake, "ev-meeting");
        ghost.id = "ev-ghost".into();
        let stray = SyncResult {
            upserts: vec![ghost],
            token: cache::load_sync_state(&store, "evoqs", "cal-main")
                .unwrap()
                .unwrap()
                .token,
            ..Default::default()
        };
        cache::apply_sync(
            &store,
            "evoqs",
            "cal-main",
            &stray,
            window_for(at(1, 8)),
            at(1, 8),
        )
        .unwrap();
        assert!(cached(&store, false).contains(&"ev-ghost".to_string()));

        fake.expire_tokens();
        let report = sync_account(&store, &fake, "evoqs", at(1, 9))
            .await
            .unwrap();
        assert_eq!(report.baselines, 2);
        assert_eq!(report.moved, 1, "only cal-main lost a row");
        assert!(report.changed());
        assert_eq!(
            cached(&store, false),
            ["ev-meeting", "ev-holiday", "ev-weekly-2"]
        );
        let state = cache::load_sync_state(&store, "evoqs", "cal-main")
            .unwrap()
            .unwrap();
        assert_eq!(state.baselined_at, at(1, 9));
    }

    #[tokio::test]
    async fn a_sync_that_reads_back_the_cache_changes_nothing() {
        let (_dir, store) = open();
        let fake = FakeCalendarBackend::canned();
        let first = sync_account(&store, &fake, "evoqs", at(1, 8))
            .await
            .unwrap();
        assert!(first.changed());

        let second = sync_account(&store, &fake, "evoqs", at(1, 9))
            .await
            .unwrap();
        assert_eq!(second.baselines, 0);
        assert!(!second.changed(), "{second:?}");

        // A baseline over the same rows, as a refused token or a calendar read
        // in full on every sync brings, moves nothing either.
        fake.expire_tokens();
        let rebaselined = sync_account(&store, &fake, "evoqs", at(1, 10))
            .await
            .unwrap();
        assert_eq!(rebaselined.baselines, 2);
        assert_eq!(rebaselined.upserts, 3);
        assert!(!rebaselined.changed(), "{rebaselined:?}");
        assert_eq!(
            cached(&store, false),
            ["ev-meeting", "ev-holiday", "ev-weekly-2"]
        );
        let state = cache::load_sync_state(&store, "evoqs", "cal-main")
            .unwrap()
            .unwrap();
        assert_eq!(state.baselined_at, at(1, 10));

        let mut meeting = event(&fake, "ev-meeting");
        meeting.summary = "Project review, moved".into();
        fake.put_event(meeting);
        let edited = sync_account(&store, &fake, "evoqs", at(1, 11))
            .await
            .unwrap();
        assert_eq!(edited.moved, 1);
        assert!(edited.changed());
    }

    #[tokio::test]
    async fn a_rebuild_keeps_the_hidden_calendars_hidden() {
        let (_dir, store) = open();
        let fake = FakeCalendarBackend::canned();
        sync_account(&store, &fake, "evoqs", at(1, 8))
            .await
            .unwrap();
        cache::set_calendar_visible(&store, "evoqs", "cal-second", false).unwrap();

        let report = rebuild_account(&store, &fake, "evoqs", at(1, 9))
            .await
            .unwrap();
        assert_eq!(report.baselines, 2);
        let calendars = cache::list_calendars(&store, "evoqs").unwrap();
        let visibility: Vec<_> = calendars
            .iter()
            .map(|c| (c.id.as_str(), c.visible))
            .collect();
        assert_eq!(visibility, [("cal-main", true), ("cal-second", false)]);
        assert_eq!(
            cached(&store, false),
            ["ev-meeting", "ev-holiday", "ev-weekly-2"]
        );
        assert_eq!(cached(&store, true), ["ev-meeting", "ev-weekly-2"]);
    }

    #[tokio::test]
    async fn a_moved_window_or_a_day_old_baseline_starts_afresh() {
        let (_dir, store) = open();
        let fake = FakeCalendarBackend::canned();
        sync_account(&store, &fake, "evoqs", at(1, 8))
            .await
            .unwrap();
        let same_day = sync_account(&store, &fake, "evoqs", at(1, 20))
            .await
            .unwrap();
        assert_eq!(same_day.baselines, 0);

        // The next UTC day moves the window.
        let next_day = sync_account(&store, &fake, "evoqs", at(2, 1))
            .await
            .unwrap();
        assert_eq!(next_day.baselines, 2);
        let state = cache::load_sync_state(&store, "evoqs", "cal-main")
            .unwrap()
            .unwrap();
        assert_eq!(state.window, window_for(at(2, 1)));
        assert_eq!(state.baselined_at, at(2, 1));

        // Same window, but a baseline more than a day old.
        let mut aged = state.clone();
        aged.baselined_at = at(2, 1) - REBASELINE_AFTER - Duration::seconds(1);
        cache::save_sync_state(&store, "evoqs", "cal-main", &aged).unwrap();
        let aged_sync = sync_account(&store, &fake, "evoqs", at(2, 2))
            .await
            .unwrap();
        assert_eq!(
            aged_sync.baselines, 1,
            "only the aged calendar re-baselines"
        );
        let state = cache::load_sync_state(&store, "evoqs", "cal-main")
            .unwrap()
            .unwrap();
        assert_eq!(state.baselined_at, at(2, 2));
    }

    /// An occurrence deleted in Outlook leaves the cache with the next
    /// sync, though the delta re-sends its series without naming it, and a
    /// series deleted there takes every occurrence along.
    #[tokio::test]
    async fn a_deletion_made_in_outlook_leaves_no_ghost_occurrence() {
        let (_dir, store) = open();
        let canned = FakeCalendarBackend::canned();
        let mut master = event(&canned, "ev-weekly-2");
        master.id = "ev-weekly".into();
        master.kind = crate::calendar_model::EventKind::SeriesMaster;
        master.series_master_id = None;
        let series = crate::calendar_backend::SeriesInfo {
            master_id: "ev-weekly".into(),
            uid: "ev-weekly@example.com".into(),
            recurrence: None,
            master: Some(Box::new(master)),
            zone: Some("Europe/Berlin".into()),
        };
        let fake = canned.with_series(vec![series]);
        let mut next = event(&fake, "ev-weekly-2");
        next.id = "ev-weekly-3".into();
        next.time = EventTime::timed(at(17, 14), at(17, 15), "Europe/Berlin").unwrap();
        fake.put_event(next);
        sync_account(&store, &fake, "evoqs", at(1, 8))
            .await
            .unwrap();
        assert_eq!(
            cached(&store, false),
            ["ev-meeting", "ev-holiday", "ev-weekly-2", "ev-weekly-3"]
        );

        fake.delete_in_outlook("ev-weekly-3");
        let one = sync_account(&store, &fake, "evoqs", at(1, 9))
            .await
            .unwrap();
        assert_eq!(one.baselines, 0);
        assert!(one.changed());
        assert_eq!(
            cached(&store, false),
            ["ev-meeting", "ev-holiday", "ev-weekly-2"]
        );

        fake.delete_in_outlook("ev-weekly");
        let all = sync_account(&store, &fake, "evoqs", at(1, 10))
            .await
            .unwrap();
        assert_eq!(all.baselines, 0);
        assert_eq!(cached(&store, false), ["ev-meeting", "ev-holiday"]);
        assert_eq!(
            cache::get_series(&store, "evoqs", "ev-weekly").unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn a_missing_scope_fails_the_account_and_writes_nothing() {
        let (_dir, store) = open();
        let fake = FakeCalendarBackend::canned().missing_scope();
        let err = sync_account(&store, &fake, "evoqs", at(1, 8))
            .await
            .unwrap_err();
        assert!(matches!(err, CalendarBackendError::MissingScope { .. }));
        assert!(cache::list_calendars(&store, "evoqs").unwrap().is_empty());
    }

    /// What an invitation mail is looked up under: its Graph id on a Graph
    /// account, and its Message-ID on an EWS account, whose mail comes over
    /// IMAP and so has no server id the backend knows; an EWS row without a
    /// Message-ID, and an IMAP row on a Graph account, stand for nothing.
    #[test]
    fn an_invitation_is_looked_up_by_its_graph_id_or_its_message_id() {
        let (dir, store) = open();
        let blobs = crate::store::BlobStore::new(dir.path().join("blobs"));
        store
            .conn()
            .execute(
                "INSERT INTO messages (account, mailbox, uid, message_id, subject)
                 VALUES ('tum', 'inbox', 1, '<invite@tum.de>', 'Invitation'),
                        ('tum', 'inbox', 2, '', 'No Message-ID')",
                [],
            )
            .unwrap();
        let row = |uid: i64| -> i64 {
            store
                .conn()
                .query_row("SELECT id FROM messages WHERE uid = ?1", [uid], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        let ews = crate::config::AccountConfig {
            name: "tum".into(),
            calendar_backend: Some(crate::config::CalendarBackendKind::Ews),
            ews: Some(crate::config::EwsSettings {
                endpoint: "https://mail.tum.de/ews/exchange.asmx".into(),
                username: "ab12cde".into(),
                password_from: Some(crate::config::PasswordSource::Imap),
                delegate_calendars: Vec::new(),
            }),
            ..Default::default()
        };
        assert_eq!(
            invite_server_key(&store, &blobs, &ews, row(1))
                .unwrap()
                .as_deref(),
            Some("<invite@tum.de>")
        );
        assert_eq!(
            invite_server_key(&store, &blobs, &ews, row(2)).unwrap(),
            None
        );
        let graph = crate::config::AccountConfig {
            name: "tum".into(),
            auth_method: crate::config::AuthMethod::Graph,
            ..Default::default()
        };
        assert_eq!(
            invite_server_key(&store, &blobs, &graph, row(1)).unwrap(),
            None
        );
    }

    /// A CalDAV account's invitation mail is looked up under the `UID` its
    /// stored invitation carries, the key its server event shares (D8); a
    /// mail without one stands for nothing.
    #[test]
    fn a_caldav_invitation_is_looked_up_by_its_uid() {
        let (dir, store) = open();
        let blobs = crate::store::BlobStore::new(dir.path().join("blobs"));
        store
            .conn()
            .execute(
                "INSERT INTO messages (account, mailbox, uid, message_id, subject)
                 VALUES ('zimbra', 'inbox', 1, '<invite@x.org>', 'Invitation'),
                        ('zimbra', 'inbox', 2, '<plain@x.org>', 'Plain')",
                [],
            )
            .unwrap();
        let row = |uid: i64| -> i64 {
            store
                .conn()
                .query_row("SELECT id FROM messages WHERE uid = ?1", [uid], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        let ics = b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nMETHOD:REQUEST\r\n\
                    BEGIN:VEVENT\r\nUID:meeting-1@x.org\r\nDTSTAMP:20261201T120000Z\r\n\
                    DTSTART:20261222T020000Z\r\nSUMMARY:mp test\r\nEND:VEVENT\r\n\
                    END:VCALENDAR\r\n";
        let hash = blobs.write(ics).unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO message_blobs (message_row, kind, hash, filename)
                 VALUES (?1, 'attachment', ?2, ?3)",
                rusqlite::params![
                    row(1),
                    hash.to_string(),
                    crate::parse::CALENDAR_SIDECAR_NAME
                ],
            )
            .unwrap();
        let caldav = crate::config::AccountConfig {
            name: "zimbra".into(),
            calendar_backend: Some(crate::config::CalendarBackendKind::Caldav),
            ..Default::default()
        };
        assert_eq!(
            invite_server_key(&store, &blobs, &caldav, row(1))
                .unwrap()
                .as_deref(),
            Some("meeting-1@x.org")
        );
        assert_eq!(
            invite_server_key(&store, &blobs, &caldav, row(2)).unwrap(),
            None
        );
        // A mail for one occurrence names it after the UID, by its original
        // start in UTC, as the occurrence's event id does.
        let occurrence = b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nMETHOD:REQUEST\r\n\
                    BEGIN:VEVENT\r\nUID:meeting-1@x.org\r\nDTSTAMP:20261201T120000Z\r\n\
                    RECURRENCE-ID;TZID=Europe/Berlin:20261223T030000\r\n\
                    DTSTART;TZID=Europe/Berlin:20261223T033000\r\nSUMMARY:mp test\r\n\
                    END:VEVENT\r\nEND:VCALENDAR\r\n";
        store
            .conn()
            .execute(
                "INSERT INTO messages (account, mailbox, uid, message_id, subject)
                 VALUES ('zimbra', 'inbox', 3, '<moved@x.org>', 'Moved')",
                [],
            )
            .unwrap();
        let hash = blobs.write(occurrence).unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO message_blobs (message_row, kind, hash, filename)
                 VALUES (?1, 'attachment', ?2, ?3)",
                rusqlite::params![
                    row(3),
                    hash.to_string(),
                    crate::parse::CALENDAR_SIDECAR_NAME
                ],
            )
            .unwrap();
        assert_eq!(
            invite_server_key(&store, &blobs, &caldav, row(3))
                .unwrap()
                .as_deref(),
            Some("meeting-1@x.org\n20261223T020000Z")
        );
    }

    /// Store `ics` as the invitation payload of a mail of `evoqs` in
    /// `mailbox` under the IMAP uid `uid`.
    fn store_invite(
        store: &Store,
        blobs: &crate::store::BlobStore,
        mailbox: &str,
        uid: i64,
        ics: &str,
    ) {
        store
            .conn()
            .execute(
                "INSERT INTO messages (account, mailbox, uid, message_id, subject)
                 VALUES ('evoqs', ?1, ?2, ?3, 'Reply')",
                rusqlite::params![mailbox, uid, format!("<reply-{mailbox}-{uid}@x.org>")],
            )
            .unwrap();
        let row: i64 = store
            .conn()
            .query_row(
                "SELECT id FROM messages WHERE mailbox = ?1 AND uid = ?2",
                rusqlite::params![mailbox, uid],
                |r| r.get(0),
            )
            .unwrap();
        let hash = blobs.write(ics.as_bytes()).unwrap();
        store
            .conn()
            .execute(
                "INSERT INTO message_blobs (message_row, kind, hash, filename)
                 VALUES (?1, 'attachment', ?2, ?3)",
                rusqlite::params![row, hash.to_string(), crate::parse::CALENDAR_SIDECAR_NAME],
            )
            .unwrap();
    }

    /// An attendee's reply to the event `uid`, sent at `stamp`.
    fn reply(uid: &str, sequence: u32, stamp: &str, from: &str, partstat: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nMETHOD:REPLY\r\n\
             BEGIN:VEVENT\r\nUID:{uid}\r\nSEQUENCE:{sequence}\r\nDTSTAMP:{stamp}\r\n\
             DTSTART:20261103T090000Z\r\nORGANIZER:mailto:sylvain@example.com\r\n\
             ATTENDEE;PARTSTAT={partstat}:mailto:{from}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    /// On a server that leaves the attendees' replies to the client (a
    /// CalDAV one without calendar-auto-schedule, PERSO-348), the newest
    /// reply of each attendee that came by mail is applied to the copy the
    /// user organizes when the cache shows that attendee otherwise, and the
    /// next pass, the cache synced, applies nothing again; the user's own
    /// reply in Sent, a reply about an event the user does not organize and
    /// a server that applies replies itself are left alone.
    #[tokio::test]
    async fn the_replies_that_came_by_mail_are_applied_once_where_the_server_leaves_them() {
        use crate::calendar_backend::fake::RecordedWrite;
        use crate::calendar_model::{Attendee, AttendeeRole, OwnResponse, ResponseStatus};
        let (dir, store) = open();
        let blobs = crate::store::BlobStore::new(dir.path().join("blobs"));
        let canned = FakeCalendarBackend::canned();
        let mut organized = event(&canned, "ev-meeting");
        organized.id = "ev-mine".into();
        organized.uid = "mine@x.org".into();
        organized.is_organizer = true;
        organized.own_response = OwnResponse::Organizer;
        organized.attendees = vec![Attendee {
            name: None,
            email: "ada@example.com".into(),
            role: AttendeeRole::Required,
            status: ResponseStatus::NeedsAction,
            proposed_time: None,
        }];
        canned.put_event(organized);
        let fake = canned.clone().not_scheduling();
        sync_account(&store, &fake, "evoqs", at(1, 8))
            .await
            .unwrap();

        store_invite(
            &store,
            &blobs,
            "inbox",
            1,
            &reply(
                "mine@x.org",
                0,
                "20261101T080000Z",
                "ada@example.com",
                "TENTATIVE",
            ),
        );
        store_invite(
            &store,
            &blobs,
            "inbox",
            2,
            &reply(
                "mine@x.org",
                0,
                "20261101T090000Z",
                "ada@example.com",
                "ACCEPTED",
            ),
        );
        store_invite(
            &store,
            &blobs,
            "sent",
            3,
            &reply(
                "mine@x.org",
                0,
                "20261101T100000Z",
                "ada@example.com",
                "DECLINED",
            ),
        );
        store_invite(
            &store,
            &blobs,
            "inbox",
            4,
            &reply(
                "meeting-1@example.com",
                0,
                "20261101T100000Z",
                "ada@example.com",
                "DECLINED",
            ),
        );

        assert_eq!(
            apply_mailed_replies(&store, &blobs, &canned, "evoqs")
                .await
                .unwrap(),
            0
        );
        assert!(
            canned.writes().is_empty(),
            "a server that schedules applies them itself"
        );

        assert_eq!(
            apply_mailed_replies(&store, &blobs, &fake, "evoqs")
                .await
                .unwrap(),
            1
        );
        let applied: Vec<RecordedWrite> = fake.writes();
        assert!(
            matches!(applied.as_slice(), [RecordedWrite::ApplyReply { event, attendee, status }]
                if event == "ev-mine" && attendee == "ada@example.com" && *status == ResponseStatus::Accepted),
            "{applied:?}"
        );
        sync_account(&store, &fake, "evoqs", at(1, 9))
            .await
            .unwrap();
        assert_eq!(
            apply_mailed_replies(&store, &blobs, &fake, "evoqs")
                .await
                .unwrap(),
            0
        );
        assert_eq!(fake.writes().len(), 1);
    }
}
