//! The sync orchestration, written once against [`SyncBackend`] (#0059).
//!
//! Everything here used to live inside `imap_client::store_sync::sync_mailboxes`
//! between the network calls, which is why none of it had a test: driving it
//! meant standing up an IMAP server. The transport is now a trait parameter, so
//! the loop below runs offline against a fake backend and the properties it is
//! responsible for, the arrival mark, the ingest-failure bound, the flag
//! application, the cursor, and the deferred prune pass, are pinned through the
//! real code path rather than re-walked by hand in a composition test.
//!
//! It drives both transports (PERSO-213): IMAP
//! ([`crate::imap_client::ImapBackend`]) and Microsoft Graph
//! ([`crate::graph::GraphBackend`]), which ran a loop of its own until then.
//! What differs between them is in the listing a backend hands over (the
//! cursor shape it observed, the flags it states, what counts as new mail)
//! rather than in a second copy of this loop.

use std::hash::{DefaultHasher, Hash, Hasher};

use anyhow::Result;
use log::{info, warn};

use super::{
    stops_at, BodyBatch, FetchedBody, Finish, FlagScope, FreshObservation, MailboxListing, NewMail,
    ObservationSink, Observed, ResumePoint, Stop, StopPoint, SyncBackend, SyncResult, SyncTarget,
};
use crate::ingest::{self, IngestInput, MailboxCursor, RebindPolicy};
use crate::parse::parse_rfc822_to_fetched_email;
use crate::store::{schema, BlobStore, Store};
use crate::timing::TimingSpan;
use crate::types::MailboxRole;

/// Prefix of the per-mailbox `meta` row the non-convergence detector keeps
/// (#0115). The store is per account (`config::store_path`), so the mailbox
/// role is the whole key, as it is for every other per-mailbox marker here.
const NONCONVERGING_PREFIX: &str = "nonconverging:";

fn nonconverging_key(role: &str) -> String {
    format!("{NONCONVERGING_PREFIX}{role}")
}

/// The identity of one pass's download: the UID set, order-independent, plus
/// its size so a hash collision still has to agree on the count.
fn fingerprint(uids: &[i64]) -> (u64, usize) {
    let mut sorted = uids.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut hasher = DefaultHasher::new();
    sorted.hash(&mut hasher);
    (hasher.finish(), sorted.len())
}

/// The whole state machine of #0115: how many consecutive qualifying passes
/// have now downloaded the same UID set.
///
/// `prev` is the persisted `(hash, count, streak)`, `now` this pass's
/// fingerprint. The same fingerprint continues the streak, anything else
/// starts a new one at 1. Pure, so the transition is testable without a store.
fn advance_streak(prev: Option<(u64, usize, u32)>, now: (u64, usize)) -> (u64, usize, u32) {
    match prev {
        Some((hash, count, streak)) if hash == now.0 && count == now.1 => {
            (now.0, now.1, streak.saturating_add(1))
        }
        _ => (now.0, now.1, 1),
    }
}

/// Which streak lengths get a log line: the first repeat, the second, then
/// every tenth. A bug that persists stays visible without one line per tick.
fn streak_is_loud(streak: u32) -> bool {
    streak == 2 || streak == 3 || (streak > 3 && streak.is_multiple_of(10))
}

fn parse_streak_row(value: &str) -> Option<(u64, usize, u32)> {
    let mut parts = value.split(':');
    let hash = parts.next()?.parse().ok()?;
    let count = parts.next()?.parse().ok()?;
    let streak = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((hash, count, streak))
}

fn clear_nonconverging(store: &Store, role: &str) {
    if let Err(e) = schema::clear_meta(store.conn(), &nonconverging_key(role)) {
        warn!("[sync] could not clear the convergence marker for {role}: {e:#}");
    }
}

/// Record what this pass downloaded for one mailbox and say whether the fetch
/// has stopped converging (#0115).
///
/// Returns the streak once it is at 2 or more, which is the state the status
/// line reports; the log line itself is throttled by [`streak_is_loud`].
///
/// A pass with nothing new clears the row: the fetch converged, which is the
/// whole point of the detector.
fn note_download_fingerprint(
    store: &Store,
    account: &str,
    target: &SyncTarget,
    uids: &[i64],
) -> Option<u32> {
    let key = nonconverging_key(target.role.as_str());
    if uids.is_empty() {
        clear_nonconverging(store, target.role.as_str());
        return None;
    }
    let prev = match schema::get_meta(store.conn(), &key) {
        Ok(v) => v.as_deref().and_then(parse_streak_row),
        Err(e) => {
            warn!("[sync] could not read the convergence marker for {key}: {e:#}");
            return None;
        }
    };
    let (hash, count, streak) = advance_streak(prev, fingerprint(uids));
    if let Err(e) = schema::set_meta(store.conn(), &key, &format!("{hash}:{count}:{streak}")) {
        warn!("[sync] could not record the convergence marker for {key}: {e:#}");
    }
    if streak < 2 {
        return None;
    }
    if streak_is_loud(streak) {
        let min = uids.iter().min().copied().unwrap_or(0);
        let max = uids.iter().max().copied().unwrap_or(0);
        warn!(
            "[sync] '{}' on account '{account}' downloaded the same {count} message(s) \
             (uids {min}..{max}) on {streak} consecutive passes; the fetch is not converging",
            target.server_name
        );
    }
    Some(streak)
}

/// Everything one sync pass needs that is not the transport: where to write,
/// what to sync and how much of it.
///
/// A struct rather than six parameters so [`run_sync`] stays readable and the
/// caller cannot swap `account` for `limit` silently.
pub struct SyncRun<'a> {
    pub store: &'a Store,
    pub blobs: &'a BlobStore,
    pub account: &'a str,
    pub targets: &'a [SyncTarget],
    /// How many of the newest UIDs per mailbox the pass may download.
    pub limit: usize,
    /// Count what would be ingested without touching the store or the blobs.
    pub dry_run: bool,
    /// Asked before the fetch and before each target's ingest (PERSO-127);
    /// `None` runs the pass to the end. A pass told to stop returns what it
    /// has done so far: the targets already ingested stay written, the rest
    /// and the prune pass are not touched.
    pub stop: Option<&'a Stop>,
    /// Where each inserted row's [`FreshObservation`] is recorded as it is
    /// inserted, the caller's own so it outlives a pass that fails
    /// (PERSO-234); the result's `fresh_observations` is this same sink.
    pub observations: &'a ObservationSink,
}

/// The store UIDs of `uids` an IMAP server could have issued, as the `u32`s
/// the departures watch compares: a negative move sentinel or a
/// [`ingest::graph_uid`] is no IMAP UID and is left out.
fn imap_uids(uids: &[i64]) -> impl Iterator<Item = u32> + '_ {
    uids.iter().filter_map(|&uid| u32::try_from(uid).ok())
}

/// The arrival mark a pass must persist once ingest is done, given the mark the
/// download reported and the UIDs the ingest failed to write (#0074).
///
/// The backend's own coverage measures what the pass *downloaded*, which is one
/// step short of what it owes the next pass: a message fetched and then not
/// written is as absent from the store as one never fetched, yet it reads as
/// covered, the pass reports itself complete, persists no mark, and the next
/// pass stands on a floor above a message the server still lists. The mark is
/// therefore lowered here to just under the lowest unwritten UID, which is what
/// makes that message an arrival again next pass and keeps the gate shut until
/// some pass writes it.
///
/// `unmet` holds only the failures still worth retrying;
/// [`ingest::note_ingest_failure`] drops a UID out of it once it has failed
/// [`ingest::MAX_INGEST_ATTEMPTS`] times, so a message the store rejects
/// deterministically cannot hold the mark down for good.
///
/// Saturating at 0 rather than wrapping: a UID of 1 that will not ingest leaves
/// a mark of 0, meaning every listed UID is an arrival, which is the correct
/// reading when the very bottom of the mailbox is missing.
pub(crate) fn mark_below_unmet(pending: Option<u32>, unmet: &[i64]) -> Option<u32> {
    let Some(lowest) = unmet.iter().copied().min() else {
        return pending;
    };
    let owed = u32::try_from(lowest.saturating_sub(1).max(0)).unwrap_or(u32::MAX);
    Some(pending.map_or(owed, |mark| mark.min(owed)))
}

/// Why a downloaded message has no row after its pass.
#[derive(Clone, Copy)]
enum Failure<'a> {
    /// The store would not write it, for this reason.
    Unwritable(&'a str),
    /// The server refused to send it when asked for alone, in its words.
    Refused(&'a str),
}

/// A downloaded message ingest can write, with what it writes it from: the
/// email, the raw bytes it keeps, the threading signals and the server's
/// handle on the copy. A raw message carries the first two and its threading
/// headers in its bytes, a parsed one beside its email (PERSO-213).
#[derive(Clone, Copy)]
struct Ready<'a> {
    email: &'a crate::parse::FetchedEmail,
    raw: Option<&'a [u8]>,
    hints: Option<&'a ingest::ThreadHints>,
    item: Option<&'a str>,
}

/// A raw message of a batch, parsed for ingest, with the conversation id the
/// server answered beside its bytes (PERSO-211).
struct FromRaw {
    email: crate::parse::FetchedEmail,
    hints: Option<ingest::ThreadHints>,
    #[cfg(test)]
    _held: held_parsed::Held,
}

/// How many bytes of parsed copies of raw messages ([`FromRaw`]) the current
/// thread holds, and the most it has held at once: the seam that shows a
/// pass parses a batch a stage at a time ([`ingest::STAGE_BYTES`]).
///
/// Per thread, as [`super::held_bodies`] is.
#[cfg(test)]
pub(crate) mod held_parsed {
    use std::cell::Cell;

    thread_local! {
        static LIVE: Cell<usize> = const { Cell::new(0) };
        static PEAK: Cell<usize> = const { Cell::new(0) };
    }

    /// The parsed bytes of one message, alive.
    pub(crate) struct Held(usize);

    impl Held {
        /// The parsed copy `email`, alive until this drops.
        pub(crate) fn of(email: &crate::parse::FetchedEmail) -> Held {
            let bytes = email.body_text.len()
                + email.html_body.as_ref().map_or(0, String::len)
                + email.calendar_ics.as_ref().map_or(0, Vec::len)
                + email
                    .attachments
                    .iter()
                    .map(|a| a.content.len())
                    .sum::<usize>();
            let live = LIVE.get() + bytes;
            LIVE.set(live);
            PEAK.set(PEAK.get().max(live));
            Held(bytes)
        }
    }

    impl Drop for Held {
        fn drop(&mut self) {
            LIVE.set(LIVE.get() - self.0);
        }
    }

    /// Start counting the peak from what the thread holds now.
    pub(crate) fn reset_peak() {
        PEAK.set(LIVE.get());
    }

    /// The most parsed bytes alive at once since [`reset_peak`].
    pub(crate) fn peak() -> usize {
        PEAK.get()
    }
}

/// What one target's pass did, as far as its cursor is concerned.
struct Closed<'a> {
    /// Every UID whose body came back, written or not.
    downloaded: &'a [i64],
    /// The UIDs downloaded and not written that a later pass still owes.
    unmet: &'a [i64],
    /// The body pass asked for every new UID.
    bodies_complete: bool,
    enumeration_complete: bool,
    /// Every flag the server reported is in the store (PERSO-202).
    flags_written: bool,
    /// A message the pass downloaded and did not write: one still owed, or a
    /// copy withheld as departing (PERSO-245).
    owes_write: bool,
    covered: super::MailboxCoverage,
}

/// Whether a pass has earned the right to store a delta link (#0042).
///
/// The link means "at this point the store held every message the folder
/// listed", and that is the whole safety argument for using it later: a delta
/// from a link with that property reports every subsequent change, so the
/// property survives. A pass that did not see the whole folder
/// (`covered`), left a message undownloaded (`download_incomplete`), or
/// downloaded one it did not write (`owes_write`) does not have the property
/// and must not mint the claim; the older link stays and the next pass replays
/// from it.
///
/// This is the rule #0041 wrote for the CONDSTORE resume point, for the same
/// reason, and it is what keeps the #0074 ingest bound honest: a message given
/// up on is no longer owed, so a message the store will never accept cannot
/// wedge the delta chain for good.
///
/// `flags_written` is the read-state write of the pass (PERSO-202): the link
/// vouches for the flags too, and a delta from a link minted over a dropped
/// flag change never reports that change again.
pub(crate) fn earns_delta_link(
    covered: bool,
    download_incomplete: bool,
    owes_write: bool,
    flags_written: bool,
) -> bool {
    covered && !download_incomplete && !owes_write && flags_written
}

/// Record the cursor of one target whose pass has ended, in the shape its
/// listing observed (PERSO-213).
fn record_target_cursor(
    store: &Store,
    account: &str,
    mailbox: &str,
    observed: Observed,
    closed: Closed<'_>,
) -> Result<()> {
    let Closed {
        downloaded,
        unmet,
        bodies_complete,
        enumeration_complete,
        flags_written,
        owes_write,
        covered,
    } = closed;
    let state = match observed {
        Observed::Selected(state) => state,
        Observed::Folder { identity, exists } => {
            let earned = earns_delta_link(
                enumeration_complete,
                covered.download_incomplete || !bodies_complete,
                owes_write,
                flags_written,
            );
            let link = delta_link(covered.resume);
            ingest::record_mailbox_cursor(
                store,
                account,
                mailbox,
                &MailboxCursor {
                    uidvalidity: identity,
                    last_uid: None,
                    uidnext: None,
                    exists: i64::try_from(exists).ok(),
                    highest_modseq: None,
                    // A link with no identity could never be validated again,
                    // and `None` keeps whatever is stored.
                    deltalink: link.clone().filter(|_| earned && identity.is_some()),
                    arrival_mark: None,
                },
            )?;
            // A pass that consumed the whole folder and could mint no link
            // leaves a stored one older than its listing: kept, it would
            // replay the same changes on every pass for good.
            if earned && link.is_none() {
                ingest::clear_mailbox_deltalink(store, account, mailbox);
            }
            return Ok(());
        }
        // A change set, or a listing cut short, observed no count: going
        // through the wide writer would null the last known-good, so only an
        // earned link is written, with the identity it is bound to.
        Observed::Partial { identity } => {
            let earned = earns_delta_link(
                enumeration_complete,
                covered.download_incomplete || !bodies_complete,
                owes_write,
                flags_written,
            );
            if let (true, Some(identity), Some(link)) =
                (earned, identity, delta_link(covered.resume))
            {
                ingest::record_delta_token(store, account, mailbox, identity, &link);
            }
            return Ok(());
        }
    };
    let highest_uid = downloaded.iter().copied().max();
    let modseq = match covered.resume {
        Some(ResumePoint::Modseq(mark)) => Some(mark),
        Some(ResumePoint::DeltaLink(_)) | None => None,
    };
    ingest::record_mailbox_cursor(
        store,
        account,
        mailbox,
        &MailboxCursor {
            uidvalidity: state.uid_validity.map(|v| v as i64),
            last_uid: highest_uid.or_else(|| state.uid_next.map(|n| n as i64 - 1)),
            uidnext: state.uid_next.map(|v| v as i64),
            exists: Some(state.exists as i64),
            // `None` here means "this pass has nothing to say about the
            // modseq", not "clear it": the UPSERT COALESCEs, so a
            // full-window pass leaves a CONDSTORE pass's resume point
            // alone (#0041).
            //
            // A body pass that ended short, at the pass's budget, at a
            // stop between two batches or at a failure, has nothing to say
            // either (#0113, PERSO-300): the stored mark, still true,
            // stays. So does a pass whose flag write did not all land
            // (PERSO-202 review): its flags may have come as a
            // `CHANGEDSINCE` delta, and recording its modseq would tell
            // the next pass never to ask about the change it dropped. The
            // old mark stays, so the next delta reports it again.
            highest_modseq: modseq.filter(|_| bodies_complete && flags_written),
            deltalink: None,
            // What this pass owes the next one: the mark below which the
            // gate must stay shut because an arrival the server lists is
            // still not in the store. Written even when it is None, which
            // is how a pass that caught up reopens the gate (#0072).
            arrival_mark: mark_below_unmet(covered.pending_arrival_mark, unmet).map(|m| m as i64),
        },
    )
}

/// Record each row a pass's repair of stored rows rewrote (an attachment
/// flag, the addresses) as an update of the mailbox it is in.
fn record_repaired(observations: &ObservationSink, rows: Vec<crate::store::write::MutatedRow>) {
    for row in rows {
        observations.push_listed(super::Listed {
            id: row.id,
            message_id: row.message_id,
            mailbox: row.mailbox,
            change: super::ListedChange::Updated,
            thread: None,
        });
    }
}

/// The delta link a resume point is, if it is one.
fn delta_link(resume: Option<ResumePoint>) -> Option<String> {
    match resume {
        Some(ResumePoint::DeltaLink(link)) => Some(link),
        Some(ResumePoint::Modseq(_)) | None => None,
    }
}

/// [`run_sync`] under the per-account engine lock: the entry point every live
/// caller uses (#0122).
///
/// `Ok(None)` means another process is this account's engine and this call did
/// nothing at all: no IMAP session, no ingest, no error. That is a success, the
/// same reading [`crate::outbox::drain_guarded`]'s `Ok(None)` gets (#0116): the
/// window this pass would have downloaded is downloaded by the holder, or on
/// the next tick once the holder is gone.
///
/// The refusal is decided before the transport is touched, because the engine's
/// first call into it is [`SyncBackend::list_targets`] below and the lock is
/// taken before this function delegates. A refused sync therefore costs no
/// login and no server traffic.
///
/// The account is already in [`SyncRun`], so this is a drop-in for [`run_sync`]
/// at every call site.
pub async fn run_sync_guarded(
    backend: &mut impl SyncBackend,
    run: &SyncRun<'_>,
    span: &mut TimingSpan,
) -> Result<Option<SyncResult>> {
    let lock_path = crate::config::account_dir(run.account).join("store.lock");
    run_sync_guarded_at(&lock_path, backend, run, span).await
}

/// The mechanism, split out so a test can point it at a tempdir, exactly as
/// [`crate::engine_lock::EngineLock::take_turn_at`] and
/// [`crate::outbox::drain_guarded_at`] are.
///
/// The lock is scoped to the call rather than to the process: it is released
/// when the pass returns, so the next process is the engine without waiting for
/// this one to exit.
pub async fn run_sync_guarded_at(
    lock_path: &std::path::Path,
    backend: &mut impl SyncBackend,
    run: &SyncRun<'_>,
    span: &mut TimingSpan,
) -> Result<Option<SyncResult>> {
    let Some(_lock) = crate::engine_lock::EngineLock::take_turn_at(lock_path, run.account)? else {
        info!(
            "[sync] another engine is syncing {}; leaving the ingest to it",
            run.account
        );
        return Ok(None);
    };
    run_sync(backend, run, span).await.map(Some)
}

/// Drive one sync pass: read the skip lists, hand them to the backend, ingest
/// what comes back in target order, then apply the prunes.
///
/// Lock-free: the guard lives in [`run_sync_guarded`], which wraps this rather
/// than changing it, so the fake-backend tests below drive the mechanism
/// without a lock file.
///
/// The phases and their order are load-bearing:
///
/// 1. every target's skip list is read from the store serially, before any
///    network call, so the fetch never races the single SQLite writer;
/// 2. the backend lists every target, in whatever order it likes, and hands
///    the listings back in target order;
/// 3. each target in turn, in target order, has its new bodies downloaded a
///    batch at a time, each batch ingested before the next is asked for
///    (PERSO-300), then its flags applied and its cursor recorded, so
///    per-mailbox writes cannot interleave and the prune ordering below holds;
/// 4. every prune runs after every target has been ingested, gated on the whole
///    pass's coverage.
///
/// Phase 3 is what bounds the pass's memory: the engine holds one batch of
/// bodies at a time, where until PERSO-300 every mailbox was downloaded whole
/// before the first was ingested, and a full sync of a 6,360-message folder
/// peaked at about 8 GB.
///
/// [`SyncRun::stop`] is asked before phase 2, before each target of phase 3
/// (PERSO-127) and between two batches of one target (PERSO-300). A stop
/// between batches closes the target as a pass cut by its deadline is closed:
/// the batches ingested stay, its flags and its cursor are written, and its
/// arrival mark holds the prune gate shut over what it did not reach. A pass
/// that stops skips the prune pass altogether: it has not ingested every
/// target, so the coverage gate would refuse it anyway.
pub async fn run_sync<B: SyncBackend>(
    backend: &mut B,
    run: &SyncRun<'_>,
    span: &mut TimingSpan,
) -> Result<SyncResult> {
    let mut result = run_pass(backend, run, span).await?;
    // The sync status's list (PERSO-334), from the store as the pass left it,
    // whichever way it ended, so the pass that brings a given-up message in
    // lists it no more.
    result.given_up = ingest::given_up_report(run.store, run.account, crate::outbox::unix_now());
    Ok(result)
}

/// [`run_sync`] without the sync status's list of given-up messages.
async fn run_pass<B: SyncBackend>(
    backend: &mut B,
    run: &SyncRun<'_>,
    span: &mut TimingSpan,
) -> Result<SyncResult> {
    let SyncRun {
        store,
        blobs,
        account,
        targets,
        limit,
        dry_run,
        stop,
        observations,
    } = *run;

    let mut result = SyncResult {
        fresh_observations: observations.clone(),
        ..SyncResult::default()
    };
    if stops_at(stop, StopPoint::Fetch) {
        info!("[sync] {account}: stopped before the fetch");
        return Ok(result);
    }
    // Every prune this run will apply, collected here and applied after the
    // loop: see the second pass below for why it cannot run per target.
    let mut prunes: Vec<(MailboxRole, Vec<i64>)> = Vec::new();
    // `(enumeration complete, download short)` per target, which decides
    // whether the prunes above may be applied at all (#0072). Mirrors the
    // Graph backend; the shared gate is `ingest::pass_may_prune`.
    let mut coverage: Vec<(bool, bool)> = Vec::with_capacity(targets.len());

    // Phase 1: read the store's skip list for every target, serially. These
    // are single-reader queries and cheap; holding them all in hand lets the
    // network fetch below run without touching the store (single-writer
    // discipline: nothing concurrent reads or writes SQLite).
    //
    // The skip list travels with the UIDVALIDITY it was recorded under, so the
    // fetch can throw it away when the server has renumbered; carrying it
    // across a reset would skip bodies that were never downloaded.
    //
    // The departures watch opens first (PERSO-240): the listing the transport
    // takes below can be older than a local move or delete of a message out
    // of the mailbox it lists, and ingest asks the watch before it writes a
    // listed UID as a new row.
    let departures = super::departures::Watch::open(store, account)?;
    let mut knowns = Vec::with_capacity(targets.len());
    for target in targets {
        knowns.push(B::known(store, account, target)?);
    }
    // What "new" means for the notification (#0009, PERSO-186), read once
    // before the pass so a target ingested earlier does not move the bar:
    // the top each mailbox's cursor recorded, for a backend whose UIDs grow
    // with arrival, and the newest date the account held, for one that
    // drains by id (PERSO-172). A mailbox with no cursor has no top, and an
    // account with no cursor takes no floor from its Sent mailbox, where a
    // rebuilt store's outbox files its copy before the first sync
    // (PERSO-368), so a first sync announces nothing under either.
    let new_mail = backend.new_mail();
    let prior_tops: Vec<Option<i64>> = match new_mail {
        NewMail::AboveTop => targets
            .iter()
            .map(|target| {
                Ok(
                    ingest::load_mailbox_cursor(store, account, target.role.as_str())?
                        .map(|cursor| cursor.last_uid.unwrap_or(0)),
                )
            })
            .collect::<Result<_>>()?,
        NewMail::NewerThanHeld => vec![None; targets.len()],
    };
    let newest_held = match new_mail {
        NewMail::AboveTop => None,
        NewMail::NewerThanHeld => ingest::newest_held_date(store, account),
    };

    // Phase 2: the listings. One per target, in target order, whatever order
    // the backend actually listed them in (see [`SyncBackend`]).
    let listings = backend.list_targets(targets, limit, knowns, stop).await;
    span.mark("list");

    // The resume points a listing found stale go before anything is ingested
    // (PERSO-213), so a pass that stops at its first mailbox does not leave
    // the next one a token to walk into the same doubt.
    if !dry_run {
        for (target, listing) in targets.iter().zip(&listings) {
            let stale = match listing {
                Ok(listing) => listing.resume_stale,
                Err(e) => e.downcast_ref::<super::ResumeStale>().is_some(),
            };
            if stale {
                ingest::clear_mailbox_deltalink(store, account, target.role.as_str());
                ingest::clear_mailbox_modseq(store, account, target.role.as_str());
            }
        }
    }

    // Phase 3: download and ingest serially, in target order.
    for (index, (target, listing)) in targets.iter().zip(listings).enumerate() {
        // The mailbox boundary (PERSO-127): what earlier targets wrote stays,
        // and this one is not downloaded.
        if stops_at(stop, StopPoint::Mailbox(index)) {
            info!(
                "[sync] {account}: stopped before '{}', {index} of {} mailbox(es) ingested",
                target.server_name,
                targets.len()
            );
            return Ok(result);
        }
        let listing: MailboxListing = match listing {
            Ok(v) => v,
            // A login the server refused ends the pass as its error
            // (PERSO-296): every later mailbox needs the same login, and a
            // pass that logged and skipped each one ended `ok` while no mail
            // could move. What earlier targets ingested stays.
            Err(e) if crate::login_gate::login_rejected(&e).is_some() => {
                warn!(
                    "[sync] {account}: the server refused the login at '{}'; ending the pass",
                    target.server_name
                );
                return Err(e);
            }
            // So does a server that went silent (PERSO-394): every later
            // mailbox would wait out the same silence, one limit each, and
            // the pass would still end `ok`.
            Err(e) if crate::imap_client::went_silent(&e).is_some() => {
                warn!(
                    "[sync] {account}: the server went silent at '{}'; ending the pass",
                    target.server_name
                );
                return Err(e);
            }
            Err(e) => {
                warn!(
                    "Failed to sync mailbox '{}': {}. Continuing with next.",
                    target.server_name, e
                );
                // A target that did not sync at all is the strongest form of
                // partial pass: the copy that would justify another target's
                // deletion may be exactly what this fetch failed to bring in.
                coverage.push((false, false));
                continue;
            }
        };
        let MailboxListing {
            skipped,
            known_flags,
            observed,
            resume_stale: _,
            flag_scope,
            vanished,
            listed,
            uidvalidity_reset,
            enumeration_complete,
            coverage: coverage_of,
        } = listing;
        result.skipped += skipped;
        // What a failure row of this mailbox may still name (PERSO-334
        // review), when the listing is whole and trusted, the prune's gate: an
        // IMAP `UID SEARCH ALL` that matched `EXISTS` under an unchanged
        // UIDVALIDITY, or a Graph enumeration of the whole folder, whose flags
        // are the folder's every message. A `status-only` folder's window is
        // its policy, so only its newest `window` UIDs are owed anything.
        let still_owed: Option<std::collections::HashSet<i64>> = match &observed {
            Observed::Selected(_) if enumeration_complete && !uidvalidity_reset => Some(
                listed
                    .iter()
                    .rev()
                    .take(target.window.unwrap_or(usize::MAX))
                    .copied()
                    .collect(),
            ),
            Observed::Folder { .. } if enumeration_complete => {
                Some(known_flags.iter().map(|(uid, _)| *uid).collect())
            }
            _ => None,
        };
        // New mail is what lands above the top the mailbox had before this
        // pass (PERSO-186). A mailbox with no cursor yet is all backlog, a
        // UID under the top is older mail a wider pass reached, and a
        // renumbered mailbox is a refetch whose UIDs say nothing about age.
        let announce_above = prior_tops[index].filter(|_| !uidvalidity_reset);
        // Whether a message of this mailbox is new mail by the backend's
        // rule, asked when it is written and when its write first fails
        // (PERSO-335). `None` is a message the rule cannot judge: one dated
        // by a header the pass does not hold, unparsable or refused.
        let is_new_mail = |uid: i64, date: Option<&str>| match new_mail {
            NewMail::AboveTop => Some(announce_above.is_some_and(|top| uid > top)),
            NewMail::NewerThanHeld => date.map(|date| ingest::arrived_after(newest_held, date)),
        };
        if uidvalidity_reset {
            result.uidvalidity_resets += 1;
            // The retry counters are keyed by UID, and the server has just
            // renumbered them: every recorded attempt now points at a message
            // that no longer holds that UID, so it is dropped with the mark and
            // the skip list the refetch already discards (#0074 review).
            ingest::clear_mailbox_ingest_failures(store, account, target.role.as_str());
            // The CONDSTORE resume point goes with them, and has to go from
            // here: the cursor UPSERT carries a modseq forward precisely so an
            // ordinary full-window pass cannot erase it (#0041), which leaves
            // this as the one path that may. A modseq recorded under the old
            // UIDVALIDITY describes a mailbox that no longer exists.
            ingest::clear_mailbox_modseq(store, account, target.role.as_str());
            // And so does the convergence marker (#0115): it fingerprints a
            // UID set the server has just renumbered, so the pass after this
            // one would compare two sets that never meant the same thing.
            if !dry_run {
                clear_nonconverging(store, target.role.as_str());
            }
        }

        // A message that was downloaded but not written is as absent from the
        // store as one that was never fetched, so it counts against this
        // target's coverage too.
        //
        // The failed UIDs are collected rather than reduced to a flag, because
        // the pass owes the next one a mark below them (#0074): a flag lives
        // for this pass only, and the next pass would stand on a floor above
        // the message this one downloaded and dropped. `note_ingest_failure`
        // is what keeps that from being permanent for a message the store
        // rejects every time; a UID it has given up on is left out of `unmet`,
        // so it neither lowers the mark nor reports the pass short.
        //
        // One poisoned message never stops the batch: every failure `continue`s
        // to the next message, so the rest of the window is ingested normally
        // and only the prune is held back.
        // The rebind gate (#0112). Ingest may move an existing row onto the UID
        // it is writing only when the server cannot still be holding the UID
        // that row is parked on; otherwise the two are separate server-side
        // copies of one message and each owes a row of its own.
        //
        // Two kinds of pass cannot supply a listing that decides it, and both
        // degrade to the unconditional rebind ingest always did. A UIDVALIDITY
        // reset renumbered the mailbox, so a listed UID says nothing about
        // which message wears it and a row whose old number was recycled must
        // still be allowed to follow its message (#0038). A short enumeration
        // listed fewer UIDs than the mailbox announced under EXISTS, a listing
        // already untrusted for pruning and no more trustworthy here.
        //
        // What survives the degradation is the set growing as the pass ingests:
        // a row this pass has already put on a UID is not moved off it again,
        // which is what keeps N copies of one Message-ID from collapsing back
        // onto the lowest-id row.
        let mut server_uids: std::collections::HashSet<i64> =
            if uidvalidity_reset || !enumeration_complete {
                std::collections::HashSet::new()
            } else {
                listed.iter().copied().collect()
            };
        // What the folder holds, for the departures watch to tell a departing
        // op's stale UID from a live one (PERSO-246), under the same
        // conditions: a reset or short listing cannot say.
        let folder: Option<std::collections::HashSet<u32>> =
            (!uidvalidity_reset && enumeration_complete && !listed.is_empty())
                .then(|| imap_uids(&listed).collect());
        // The UIDVALIDITY a departing op's UID is compared under: a folder
        // listed by id has none, and its copies are asked about by item.
        let uid_validity = match &observed {
            Observed::Selected(state) => state.uid_validity,
            Observed::Folder { .. } | Observed::Partial { .. } => None,
        };

        let mut unmet: Vec<i64> = Vec::new();
        // #0115: a UID the store has given up on drops out of `unmet`, which is
        // exactly what makes the pass look complete while the message still has
        // no row. The server keeps listing it, so every later pass downloads it
        // again under the same fingerprint: a permanent repeat over a state
        // #0074 declares expected. The flag is what keeps the detector off it.
        let mut gave_up = false;
        // A pass that refused a departed copy (PERSO-240) wrote less than it
        // downloaded on purpose, and the next pass may download the copy again
        // while its move is still owed, so it says nothing about convergence.
        let mut withheld = false;
        // A refused body is counted as a failed write is (PERSO-333), and
        // only its give-up warning differs. Whether the message was new mail
        // is noted before the count, at its first failure only, for the pass
        // that writes it to announce (PERSO-335): `date` is its `Date:`
        // header, where the pass holds one.
        let mut note_failure = |uid: i64, date: Option<&str>, failure: Failure<'_>| {
            let (role, location) = (target.role.as_str(), target.server_name.as_str());
            ingest::remember_failed_arrival(store, account, role, uid, is_new_mail(uid, date));
            let owed = match failure {
                Failure::Unwritable(error) => {
                    ingest::note_ingest_failure(store, account, role, location, uid, error)
                }
                Failure::Refused(words) => {
                    // A windowed (`status-only`) target never runs uncapped,
                    // so no full sync asks for it before its retry.
                    let full_sync_asks = target.window.is_none();
                    ingest::note_fetch_refusal(
                        store,
                        account,
                        role,
                        location,
                        uid,
                        words,
                        full_sync_asks,
                    )
                }
            };
            if owed {
                unmet.push(uid);
            } else {
                gave_up = true;
            }
        };
        // The body pass (PERSO-300): one batch in hand at a time, ingested
        // before the next is asked for, so the pass holds one batch of mail
        // whatever the size of the mailbox, and a stop asked between two
        // batches waits for one batch's ingest at most. The first batch is not
        // preceded by a question of its own: the mailbox boundary above has
        // just been asked.
        //
        // `downloaded` is every UID whose body came back, written or not: the
        // backend's coverage measures the download, and `unmet` above carries
        // what the ingest then failed to write.
        let mut downloaded: Vec<i64> = Vec::new();
        // The messages the store now holds a row for, inserted or not: what
        // tells a backlog window that moved the drain on (PERSO-172).
        let mut written = 0usize;
        let bodies_complete;
        let mut stopped = false;
        let mut failure: Option<anyhow::Error> = None;
        let mut batches = 0usize;
        loop {
            if batches > 0 && stops_at(stop, StopPoint::Chunk) {
                stopped = true;
                bodies_complete = false;
                break;
            }
            let batch = match backend.next_batch(index).await {
                Ok(BodyBatch::Bodies(batch)) => batch,
                Ok(BodyBatch::Done { complete }) => {
                    bodies_complete = complete;
                    break;
                }
                Err(e) => {
                    warn!(
                        "[sync] '{}': the body download failed after {} message(s): {e:#}",
                        target.server_name,
                        downloaded.len()
                    );
                    bodies_complete = false;
                    failure = Some(e);
                    break;
                }
            };
            batches += 1;
            // A refused message counts as handled here, as one downloaded and
            // not written does: what keeps it owed is `unmet`, until the
            // refusal has been counted as often as #0074 bounds a failed
            // write (PERSO-333).
            downloaded.extend(batch.iter().map(|message| message.uid));
            if dry_run {
                result.saved += batch
                    .iter()
                    .filter(|message| !matches!(message.body, FetchedBody::Refused(_)))
                    .count();
                continue;
            }
            // The batch is parsed a stage at a time, and the blob files of
            // every message of a stage ingest can write are staged together,
            // so their fsyncs wait on the disk at once instead of one
            // message's after the other's. The rows are then written one
            // transaction per message, in the batch's order, each once every
            // blob it references is synced and renamed into place
            // ([`ingest::stage_blobs`]). A stage holds at most
            // [`ingest::STAGE_BYTES`] of raw messages, or one larger message,
            // and its parsed copies drop before the next stage is parsed, so
            // a batch of large messages holds one parsed message at a time.
            let weights = batch.iter().map(|message| match &message.body {
                FetchedBody::Raw(raw) => raw.len(),
                // Parsed already, by the download: staging copies nothing.
                FetchedBody::Parsed(_) | FetchedBody::Refused(_) => 0,
            });
            for stage in ingest::stage_ranges(weights, ingest::STAGE_BYTES) {
                let batch = &batch[stage];
                let from_raw: Vec<Option<FromRaw>> = batch
                    .iter()
                    .map(|message| match &message.body {
                        FetchedBody::Raw(raw) => {
                            parse_rfc822_to_fetched_email(raw).map(|mut email| {
                                email.flags = message.flags;
                                // The headers are in the bytes; the conversation id
                                // the server answered beside them is not (PERSO-211).
                                let hints = ingest::ThreadHints::conversation(
                                    message.conversation_id.as_deref(),
                                );
                                FromRaw {
                                    #[cfg(test)]
                                    _held: held_parsed::Held::of(&email),
                                    email,
                                    hints,
                                }
                            })
                        }
                        FetchedBody::Parsed(_) | FetchedBody::Refused(_) => None,
                    })
                    .collect();
                let ready: Vec<Option<Ready<'_>>> = batch
                    .iter()
                    .zip(&from_raw)
                    .map(|(message, from_raw)| match (&message.body, from_raw) {
                        (FetchedBody::Raw(raw), Some(FromRaw { email, hints, .. })) => {
                            Some(Ready {
                                email,
                                raw: Some(raw.as_slice()),
                                hints: hints.as_ref(),
                                item: None,
                            })
                        }
                        (FetchedBody::Parsed(parsed), _) => Some(Ready {
                            email: &parsed.email,
                            raw: None,
                            hints: Some(&parsed.threading),
                            item: Some(parsed.item.as_str()),
                        }),
                        (FetchedBody::Raw(_), None) | (FetchedBody::Refused(_), _) => None,
                    })
                    .collect();
                let inputs: Vec<IngestInput<'_>> = batch
                    .iter()
                    .zip(&ready)
                    .filter_map(|(message, ready)| {
                        ready.map(|ready| IngestInput {
                            account,
                            mailbox: target.role.as_str(),
                            uid: message.uid,
                            email: ready.email,
                            raw: ready.raw,
                        })
                    })
                    .collect();
                let mut staged = ingest::stage_blobs(blobs, &inputs).into_iter();
                for (message, ready) in batch.iter().zip(&ready) {
                    let Some(Ready {
                        email, hints, item, ..
                    }) = *ready
                    else {
                        match &message.body {
                            FetchedBody::Refused(words) => {
                                warn!(
                                "Skipping UID {} in '{}': the server refused to send it: {words}",
                                message.uid, target.server_name
                            );
                                note_failure(message.uid, None, Failure::Refused(words));
                            }
                            FetchedBody::Raw(_) | FetchedBody::Parsed(_) => {
                                warn!(
                                    "Skipping UID {} in '{}': the message did not parse",
                                    message.uid, target.server_name
                                );
                                note_failure(
                                    message.uid,
                                    None,
                                    Failure::Unwritable("the message did not parse"),
                                );
                            }
                        }
                        continue;
                    };

                    let staged = staged.next().unwrap_or_else(|| {
                        Err(anyhow::anyhow!(
                            "no blobs were staged for UID {}",
                            message.uid
                        ))
                    });
                    let outcome = staged.and_then(|staged| {
                        ingest::ingest_listed_staged(
                            store,
                            blobs,
                            staged,
                            &RebindPolicy::UnlessListed(&server_uids),
                            hints,
                            // A copy with a handle of its own is asked about by it
                            // (PERSO-245); a UID no IMAP server issues names no copy
                            // the watch could have journalled.
                            &|message_id| match item {
                                Some(item) => {
                                    departures.departed_item(&target.server_name, message_id, item)
                                }
                                None => u32::try_from(message.uid).is_ok_and(|uid| {
                                    departures.departed(
                                        message_id,
                                        &super::departures::Listed {
                                            source: &target.server_name,
                                            uid,
                                            uidvalidity: uid_validity,
                                            folder: folder.as_ref(),
                                        },
                                    )
                                }),
                            },
                        )
                    });
                    match outcome {
                        Ok(outcome) => {
                            written += 1;
                            // Whatever row now holds this UID is off limits to the rest
                            // of the pass: see the gate's comment above.
                            server_uids.insert(message.uid);
                            // New mail an earlier pass could not write is new
                            // mail still, though the rule reads it as old by now
                            // (PERSO-335).
                            let was_arrival = ingest::clear_ingest_failure(
                                store,
                                account,
                                target.role.as_str(),
                                message.uid,
                            );
                            if outcome.inserted {
                                result.saved += 1;
                                result
                                    .fresh_observations
                                    .push(FreshObservation::of(&target.role, email));
                            }
                            if outcome.uid_rebound {
                                result.uid_rebound += 1;
                            }
                            for listed in outcome.listed(target.role.as_str()) {
                                result.fresh_observations.push_listed(listed);
                            }
                            let announced = was_arrival
                                || is_new_mail(message.uid, Some(&email.date)) == Some(true);
                            if outcome.inserted && target.role.is_inbox() && announced {
                                result
                                    .new_inbox_mail
                                    .push(super::InboxArrival::of(&outcome, email));
                            }
                        }
                        // The copy a local move or delete is taking off the server
                        // (PERSO-240). No failure: nothing is owed, so it neither
                        // counts against the retry budget nor holds the prune back,
                        // since the message's own row is where the user put it, or
                        // gone because the user deleted it. A copy that is still
                        // listed once the departure has landed is a second one, and
                        // the pass that sees it then ingests it.
                        Err(e) if e.downcast_ref::<ingest::Departed>().is_some() => {
                            withheld = true;
                            info!(
                                "[sync] '{}': not ingesting UID {}: {e}",
                                target.server_name, message.uid
                            );
                        }
                        Err(e) => {
                            // A parsed message's UID is a hash; its Message-ID is
                            // what a reader of the failure can look up.
                            let error = match &message.body {
                                FetchedBody::Raw(_) | FetchedBody::Refused(_) => format!("{e:#}"),
                                FetchedBody::Parsed(parsed) => format!(
                                    "{e:#} (message {})",
                                    ingest::resolve_message_id(&parsed.email, None)
                                ),
                            };
                            warn!(
                                "Failed to ingest UID {} from '{}': {error}",
                                message.uid, target.server_name
                            );
                            note_failure(
                                message.uid,
                                Some(&email.date),
                                Failure::Unwritable(&error),
                            );
                        }
                    }
                }
            }
        }
        if stopped {
            info!(
                "[sync] {account}: stopped in '{}' after {} batch(es), {} message(s)",
                target.server_name,
                batches,
                downloaded.len()
            );
        }
        // A body pass that ended before asking for every new UID, at the
        // backend's deadline (#0113), at a stop or at a failure, left new mail
        // on the server. The backend's coverage reports that through its
        // arithmetic and declines its own modseq; the flag is read here as
        // well, so the two consequences hold whatever a backend answers, and
        // so the status line can say which pass was cut.
        if !bodies_complete {
            result.bodies_truncated += 1;
        }
        let covered = coverage_of(&downloaded, bodies_complete);
        // What makes a body failure end the pass rather than the mailbox, the
        // same readings the listing's failure gets above: a refused login, or
        // a server that went silent mid-FETCH, whose connection is dead and
        // whose later mailboxes would each wait out the same silence.
        let ends_pass = failure.as_ref().and_then(|e| {
            if crate::login_gate::login_rejected(e).is_some() {
                Some("refused the login")
            } else if crate::imap_client::went_silent(e).is_some() {
                Some("went silent")
            } else {
                None
            }
        });

        if dry_run {
            coverage.push((
                enumeration_complete,
                failure.is_some()
                    || ((covered.download_incomplete || !bodies_complete)
                        && target.short_download_counts()),
            ));
            if ends_pass.is_some() {
                return Err(failure.expect("what ends the pass is a failure"));
            }
            if stopped {
                return Ok(result);
            }
            continue;
        }

        // After this pass's own failures were counted, so a UID it failed on
        // is, by being listed, kept.
        if let Some(listed) = &still_owed {
            let gone =
                ingest::forget_unlisted_failures(store, account, target.role.as_str(), listed);
            if gone > 0 {
                info!(
                    "[sync] '{}': forgot {gone} failed message(s) the server no longer lists",
                    target.server_name
                );
            }
        }

        // The degradation above is granted to the pass that detects the reset,
        // and until #0117 it died with it: the cursor records the new
        // UIDVALIDITY at the end of this pass, so no later pass reports a
        // reset, while the refetch was capped at the window (100 UIDs on a
        // quick tick, 50 on `mp sync`). Every row below that window kept its
        // old-validity UID into passes that trust their listing, where the gate
        // declined its rebind and the message was inserted a second time.
        //
        // The severe half is not the duplicate: the stale row keeps the
        // recycled UID in the skip list, so the message the server holds there
        // is never downloaded, and the server still lists that UID so no prune
        // clears the row either. Nothing converged it, a full sync included.
        //
        // So the pass says what it verified before it leaves: every UID it
        // ingested is a row the server vouched for, and every other listed UID
        // is a claim made under a numbering that no longer exists. The rows
        // holding those claims are unbound, which frees the UID for the message
        // that now wears it and leaves the row rebindable, so its own message
        // takes it back when a pass downloads it.
        //
        // That pass is a full sync, not the next tick. The fetch window is
        // positional (`listed.iter().rev().take(n)`), so it is the top of the
        // mailbox, and the rows unbound here are below it by construction: a
        // freed UID is not a requested one. What the unbind buys is that a
        // pass covering the whole listing is no longer blocked by a skip-list
        // entry, where before it was. Until such a pass runs, an unbound row
        // holds no server UID, so the prune and the flag pass pass over it.
        //
        // Rows on UIDs the server does not list are left alone: they block
        // nothing, and the prune is the path that answers for them.
        if uidvalidity_reset {
            let unverified: Vec<i64> = listed
                .iter()
                .copied()
                .filter(|uid| !server_uids.contains(uid))
                .collect();
            // An unbound row keeps every column a listing shows but the key
            // a twin of it in the same mailbox is listed under: rare enough
            // that the rows are not named, and the mailbox gets a `reset`.
            if ingest::unbind_rows_on_uids(store, account, target.role.as_str(), &unverified) > 0 {
                result.fresh_observations.push_reset(target.role.as_str());
            }
        }

        // A `status-only` target's window leaves the folder's history on the
        // server by design (#0141), so only what it failed to download or
        // write counts.
        coverage.push((
            enumeration_complete,
            !unmet.is_empty()
                || failure.is_some()
                || ((covered.download_incomplete || !bodies_complete)
                    && target.short_download_counts()),
        ));
        // One transaction for the mailbox's flags, written as far as the
        // listing states them (`FlagScope`).
        let flags = match flag_scope {
            FlagScope::Whole => {
                ingest::apply_flags(store, account, target.role.as_str(), known_flags)
            }
            FlagScope::ReadAndVerb => {
                ingest::apply_graph_flags(store, account, target.role.as_str(), known_flags)
            }
        };
        result.flags_updated += flags.changed.len();
        for row in flags.changed {
            result.fresh_observations.push_listed(super::Listed {
                id: row.id,
                message_id: row.message_id,
                mailbox: target.role.as_str().to_string(),
                change: super::ListedChange::Updated,
                thread: None,
            });
        }

        // PERSO-172: a window the cap alone cut short, that landed whole and
        // wrote something, leaves the next window for the next pass, which
        // the runtime runs at once. A message still owed a retry is the same
        // doubt as a short batch, and a window that wrote nothing (every
        // message given up on) would otherwise download the same bodies every
        // few seconds for ever: both wait for the interval.
        if covered.backlog && bodies_complete && unmet.is_empty() && written > 0 {
            info!(
                "[sync] '{}' left older new messages for the next pass",
                target.server_name
            );
            result.backlogged.push(target.server_name.clone());
        }

        // The other half of the same diff: the UIDs the store holds for this
        // mailbox that the server did not list. Held back until every target
        // has been ingested (see the second pass below).
        if !vanished.is_empty() {
            prunes.push((target.role.clone(), vanished));
        }

        // #0115: a pass that saw the whole mailbox, downloaded everything it
        // owed and wrote it all has, by construction, nothing left to download
        // next time. When the next such pass downloads the same UIDs again,
        // something upstream is refusing to converge (#0112 was the instance
        // that motivated this), and the streak says so out loud.
        //
        // Every other shape of pass is silent rather than reset: a truncated
        // or short pass is *expected* to leave work behind, so it neither
        // proves nor disproves convergence and leaves the row as it found it.
        // A pass that gave up on a message (#0074) is the same shape: it wrote
        // less than it downloaded, and the give-up is what makes that permanent
        // rather than a bug to report.
        let qualifies = enumeration_complete
            && !covered.download_incomplete
            && bodies_complete
            && !uidvalidity_reset
            && unmet.is_empty()
            && !gave_up
            && !withheld;
        if qualifies && note_download_fingerprint(store, account, target, &downloaded).is_some() {
            result.non_converging.push(target.server_name.clone());
        }

        record_target_cursor(
            store,
            account,
            target.role.as_str(),
            observed,
            Closed {
                downloaded: &downloaded,
                unmet: &unmet,
                bodies_complete,
                enumeration_complete,
                flags_written: flags.complete,
                owes_write: !unmet.is_empty() || withheld,
                covered,
            },
        )?;

        if let Some(why) = ends_pass {
            warn!(
                "[sync] {account}: the server {why} at '{}'; ending the pass",
                target.server_name
            );
            return Err(failure.expect("what ends the pass is a failure"));
        }
        backend
            .finish_target(
                index,
                &Finish {
                    store,
                    blobs,
                    account,
                    target,
                    stopped,
                },
            )
            .await;
        span.mark(&format!("finish:{}", target.role));
        // The mailbox the stop landed in is closed, rows, flags and cursor;
        // nothing after it is touched and the prune pass does not run.
        if stopped {
            return Ok(result);
        }
    }

    span.mark("ingest");

    // Second pass: every prune, after every target has been ingested.
    //
    // Targets are synced in order (inbox, archive, sent), so pruning inside
    // the loop deletes the inbox row of a message archived in another client
    // *before* the archive pass ingests it: a window in which the store holds
    // no row for that message at all, its blobs drop to refcount zero and are
    // unlinked, and a failed archive fetch (the `continue` above) loses it
    // locally until a later sync. Applying the prunes here means the
    // destination row already exists when the source row goes.
    //
    // Whether they run at all is the coverage gate (#0072): one mailbox that
    // came back short invalidates every target's diff, because the argument
    // that lets an inbox row go is that another target ingested the copy the
    // message moved to.
    if ingest::pass_may_prune(&coverage) {
        let now = crate::outbox::unix_now();
        for (role, vanished) in &prunes {
            // The age guard is the other half: a row this client has just
            // written locally (a Sent copy the server has not filed yet) is in
            // every vanished set until the server's own copy shows up.
            let prunable = ingest::prunable_uids(store, account, role.as_str(), vanished, now);
            let pruned =
                ingest::prune_vanished_rows(store, blobs, account, role.as_str(), &prunable);
            result.pruned += pruned.len();
            for pruned in pruned {
                result.fresh_observations.push_listed(super::Listed {
                    id: pruned.row.id,
                    message_id: pruned.row.message_id,
                    mailbox: role.as_str().to_string(),
                    change: super::ListedChange::Removed { ord: pruned.ord },
                    thread: Some(pruned.thread),
                });
            }
        }
    } else {
        result.prunes_deferred = prunes.iter().map(|(_, v)| v.len()).sum();
        if result.prunes_deferred > 0 {
            info!(
                "[sync] {account}: {} pending prune(s) deferred; this pass did not see every message",
                result.prunes_deferred,
            );
        }
    }
    span.mark("prune");

    // The attachments an older build stored without their inline mark
    // (PERSO-165), classified from the raw message every IMAP row keeps: local
    // only, a bounded batch per pass, so the set converges over a few passes.
    if !dry_run {
        match ingest::classify_inline_from_raw(
            store,
            blobs,
            account,
            ingest::INLINE_CLASSIFICATIONS_PER_PASS,
        ) {
            Ok(rows) => {
                if !rows.is_empty() {
                    info!(
                        "[sync] {account}: classified the attachments of {} stored message(s)",
                        rows.len()
                    );
                }
                record_repaired(&result.fresh_observations, rows);
            }
            Err(e) => warn!("[sync] {account}: could not classify stored attachments: {e:#}"),
        }
        span.mark("inline");
        // The address headers an older build stored decoded (PERSO-261),
        // stored again from the raw message: local only, a bounded batch
        // per pass.
        match ingest::rewrite_stored_addresses(store, blobs, ingest::ADDRESS_REWRITES_PER_PASS) {
            Ok(rows) => {
                if !rows.is_empty() {
                    info!(
                        "[sync] {account}: stored the addresses of {} message(s) again",
                        rows.len()
                    );
                }
                record_repaired(&result.fresh_observations, rows);
            }
            Err(e) => warn!("[sync] {account}: could not store the addresses again: {e:#}"),
        }
        span.mark("addresses");
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::ingest::ModseqMark;
    use crate::sync::{
        FetchedMessage, Finish, FlagScope, ListedChange, MailboxCoverage, MailboxState, NewMail,
        Observed, ParsedMessage, ResumePoint,
    };
    use crate::types::MessageFlags;

    /// A CONDSTORE mark: `modseq`, vouching for every UID from `from_uid` up.
    fn mark(modseq: u64, from_uid: u32) -> ModseqMark {
        ModseqMark { modseq, from_uid }
    }

    // -----------------------------------------------------------------------
    // The fake backend (#0059)
    // -----------------------------------------------------------------------

    /// How many bodies the fake backend hands over per batch, the IMAP
    /// backend's chunk size.
    const FAKE_BATCH: usize = 20;

    /// One mailbox's whole fetch as a test scripts it: the listing, every new
    /// body, and the coverage the backend reports once the bodies are in.
    struct MailboxFetch {
        messages: Vec<FetchedMessage>,
        skipped: usize,
        known_flags: Vec<(i64, MessageFlags)>,
        state: MailboxState,
        vanished: Vec<i64>,
        listed: Vec<i64>,
        uidvalidity_reset: bool,
        enumeration_complete: bool,
        download_incomplete: bool,
        pending_arrival_mark: Option<u32>,
        /// Whether the scripted body pass asks for every new UID, as a pass
        /// cut at its deadline does not (#0113).
        bodies_complete: bool,
        highest_modseq: Option<ModseqMark>,
        /// The cursor shape the listing observed; `None` is IMAP's `SELECT`
        /// over `state`.
        observed: Option<Observed>,
        /// A Graph delta link offered as the resume point (PERSO-213).
        delta_link: Option<String>,
        /// The stored resume point no longer describes the mailbox.
        resume_stale: bool,
        /// Which flags `known_flags` states.
        flag_scope: FlagScope,
        /// The cap alone left new mail behind (PERSO-172).
        backlog: bool,
    }

    /// What the store held for one target when the engine listed it: what the
    /// real backend's arrival arithmetic stands on.
    struct StoreHeld {
        /// The skip list, resolved against the scripted UIDVALIDITY.
        uids: std::collections::HashSet<i64>,
        /// The arrival mark the last pass left, `None` across a reset.
        carried: Option<u32>,
        /// The top the last pass recorded, `None` across a reset.
        prior: Option<u32>,
    }

    impl MailboxFetch {
        /// The listing the engine sees first, and the body pass behind it.
        ///
        /// The scripted coverage is what the backend reports once every
        /// scripted body has been handed over. A pass that ended before that
        /// (a stop between two batches) is answered with the real backend's
        /// arrival arithmetic over what was downloaded, so a test sees the
        /// mark production would write rather than one fixed in the script.
        fn split(self, held: StoreHeld) -> (MailboxListing, FakeBodies) {
            let covered = MailboxCoverage {
                download_incomplete: self.download_incomplete,
                pending_arrival_mark: self.pending_arrival_mark,
                resume: self
                    .highest_modseq
                    .map(ResumePoint::Modseq)
                    .or(self.delta_link.map(ResumePoint::DeltaLink)),
                backlog: self.backlog,
            };
            let scripted: Vec<i64> = self.messages.iter().map(|m| m.uid).collect();
            let listed: Vec<u32> = imap_uids(&self.listed).collect();
            let ceiling = crate::imap_client::ceiling(self.state.uid_next, &listed);
            let coverage: crate::sync::CoverageOf = Box::new(move |downloaded: &[i64], _| {
                if scripted.iter().all(|uid| downloaded.contains(uid)) {
                    return covered;
                }
                let downloaded: Vec<u32> = imap_uids(downloaded).collect();
                let arrivals = crate::imap_client::arrival_coverage(
                    &listed,
                    &held.uids,
                    ceiling,
                    &downloaded,
                    held.carried,
                    held.prior,
                );
                MailboxCoverage {
                    download_incomplete: covered.download_incomplete || arrivals.incomplete,
                    pending_arrival_mark: match (
                        arrivals.pending_mark,
                        covered.pending_arrival_mark,
                    ) {
                        (Some(computed), Some(scripted)) => Some(computed.min(scripted)),
                        (computed, scripted) => computed.or(scripted),
                    },
                    resume: covered.resume,
                    backlog: covered.backlog,
                }
            });
            let listing = MailboxListing {
                skipped: self.skipped,
                known_flags: self.known_flags,
                observed: self.observed.unwrap_or(Observed::Selected(self.state)),
                resume_stale: self.resume_stale,
                flag_scope: self.flag_scope,
                vanished: self.vanished,
                listed: self.listed,
                uidvalidity_reset: self.uidvalidity_reset,
                enumeration_complete: self.enumeration_complete,
                coverage,
            };
            let bodies = FakeBodies {
                messages: self.messages.into(),
                complete: self.bodies_complete,
            };
            (listing, bodies)
        }
    }

    /// One target's scripted body pass, handed over [`FAKE_BATCH`] at a time,
    /// newest first: a script lists a mailbox's messages oldest first, as the
    /// listing does, and the real backend takes its chunks off the end
    /// (`body_chunks`).
    struct FakeBodies {
        messages: std::collections::VecDeque<FetchedMessage>,
        complete: bool,
    }

    /// A [`SyncBackend`] that answers from a script instead of a server.
    ///
    /// One entry per pass per target, keyed by server name, popped in order, so
    /// a test can say "this is what the server hands back on pass 1, this on
    /// pass 2" and drive the real engine over both. A target with nothing left
    /// scripted gets an error result, which is the engine's "this mailbox did
    /// not sync at all" path.
    #[derive(Default)]
    struct FakeBackend {
        passes: HashMap<String, Vec<Result<MailboxFetch>>>,
        /// Every `(target, limit, skip-list size)` the engine asked for, in
        /// call order: what the engine handed the transport.
        seen: Vec<(String, usize, usize)>,
        /// The body pass of each target of the last listing, by index.
        bodies: Vec<Option<FakeBodies>>,
        /// How many batches of bodies the engine has been handed.
        batches: usize,
        /// The CONDSTORE mark the engine handed each fetch, in call order: the
        /// `CHANGEDSINCE` a real backend would have asked (PERSO-202).
        marks_asked: Vec<Option<ModseqMark>>,
        /// Opt-in fidelity: drop the scripted messages whose UID the store's
        /// skip list already holds, resolved against the scripted UIDVALIDITY
        /// exactly as [`crate::ingest::KnownUids::resolve`] does it.
        ///
        /// That is what the real backend's pass 2 does
        /// ([`crate::imap_client::ImapBackend`]): it downloads a
        /// UID only when the store does not hold it. Off by default, because
        /// the scripts here mostly say "this is what came back" rather than
        /// "this is what the mailbox holds", and a test that wants to state
        /// what a *stale skip-list entry* costs has to be handed the mailbox
        /// instead (#0117).
        honour_skip_list: bool,
        /// Run once at the start of the next fetch, after the engine has read
        /// its skip lists and before it ingests: what the daemon commits while
        /// the server is being listed (PERSO-240).
        during_fetch: Option<Box<dyn FnOnce() + Send>>,
        /// What counts as new mail: every insert unless set (PERSO-213).
        new_mail: Option<NewMail>,
        /// Every `(target index, stopped)` the engine finished, in order.
        finished: Vec<(usize, bool)>,
    }

    impl FakeBackend {
        fn script(&mut self, server_name: &str, fetches: Vec<Result<MailboxFetch>>) {
            self.passes.insert(server_name.to_string(), fetches);
        }
    }

    impl SyncBackend for FakeBackend {
        type Known = crate::ingest::KnownUids;

        fn known(
            store: &Store,
            account: &str,
            target: &SyncTarget,
        ) -> Result<crate::ingest::KnownUids> {
            ingest::known_uids_with_cursor(store, account, target.role.as_str())
        }

        async fn list_targets(
            &mut self,
            targets: &[SyncTarget],
            limit: usize,
            knowns: Vec<crate::ingest::KnownUids>,
            _stop: Option<&Stop>,
        ) -> Vec<Result<MailboxListing>> {
            if let Some(during_fetch) = self.during_fetch.take() {
                during_fetch();
            }
            self.bodies.clear();
            let mut out = Vec::with_capacity(targets.len());
            for (target, known) in targets.iter().zip(knowns) {
                self.seen
                    .push((target.server_name.clone(), limit, known.uids.len()));
                self.marks_asked.push(known.highest_modseq);
                let next = self
                    .passes
                    .get_mut(&target.server_name)
                    .and_then(|queue| {
                        if queue.is_empty() {
                            None
                        } else {
                            Some(queue.remove(0))
                        }
                    })
                    .unwrap_or_else(|| Err(anyhow::anyhow!("nothing scripted")));
                match next {
                    Ok(mut fetch) => {
                        let (carried, prior) = (known.arrival_mark, known.prior_high_water);
                        let (skip, reset) = known.resolve(fetch.state.uid_validity);
                        if self.honour_skip_list {
                            fetch.messages.retain(|m| !skip.contains(&m.uid));
                        }
                        let held = StoreHeld {
                            uids: skip,
                            carried: carried.filter(|_| !reset),
                            prior: prior.filter(|_| !reset),
                        };
                        let (listing, bodies) = fetch.split(held);
                        self.bodies.push(Some(bodies));
                        out.push(Ok(listing));
                    }
                    Err(e) => {
                        self.bodies.push(None);
                        out.push(Err(e));
                    }
                }
            }
            out
        }

        fn new_mail(&self) -> NewMail {
            self.new_mail.unwrap_or(NewMail::AboveTop)
        }

        async fn finish_target(&mut self, index: usize, finish: &Finish<'_>) {
            self.finished.push((index, finish.stopped));
        }

        async fn next_batch(&mut self, index: usize) -> Result<BodyBatch> {
            let Some(Some(bodies)) = self.bodies.get_mut(index) else {
                panic!("the engine asked for the bodies of a target without a listing");
            };
            if bodies.messages.is_empty() {
                return Ok(BodyBatch::Done {
                    complete: bodies.complete,
                });
            }
            let newest = bodies.messages.len().saturating_sub(FAKE_BATCH);
            self.batches += 1;
            Ok(BodyBatch::Bodies(bodies.messages.drain(newest..).collect()))
        }
    }

    fn raw(name: &str) -> Vec<u8> {
        format!(
            "From: a@example.com\r\nTo: b@example.com\r\nSubject: {name}\r\n\
             Message-ID: <{name}@example.com>\r\nDate: Thu, 7 Aug 2025 10:00:00 +0000\r\n\r\n\
             {name} body\r\n"
        )
        .into_bytes()
    }

    /// Bytes the ingest path refuses: a header block that opens with a
    /// continuation line, which is the one shape `mailparse` (and so
    /// [`parse_rfc822_to_fetched_email`]) rejects outright. It stands in for
    /// every "downloaded and not written" message in these tests.
    fn unparsable() -> Vec<u8> {
        b" not a header\r\nFrom: a@example.com\r\n\r\nbody\r\n".to_vec()
    }

    /// A fetch that saw the whole mailbox and downloaded everything it owed:
    /// the shape that opens the prune gate.
    ///
    /// `listed` is derived from the UIDs the caller scripts rather than left
    /// empty, because an empty listing is the #0112 gate's degradation path:
    /// defaulting to it would take every test here down the unconditional
    /// rebind and leave the gate itself unexercised. A test that wants the
    /// degradation says so by clearing the field, and
    /// `an_empty_listing_falls_back_to_the_unconditional_rebind` is where it is
    /// asserted on purpose.
    fn fetch(messages: Vec<(i64, Vec<u8>)>) -> MailboxFetch {
        let listed: Vec<i64> = {
            let mut uids: Vec<i64> = messages.iter().map(|(uid, _)| *uid).collect();
            uids.sort_unstable();
            uids
        };
        MailboxFetch {
            messages: messages
                .into_iter()
                .map(|(uid, raw)| FetchedMessage::raw(uid, raw, MessageFlags::default()))
                .collect(),
            skipped: 0,
            known_flags: Vec::new(),
            state: MailboxState {
                uid_validity: Some(7),
                uid_next: Some(200),
                exists: 2,
            },
            vanished: Vec::new(),
            listed,
            uidvalidity_reset: false,
            enumeration_complete: true,
            download_incomplete: false,
            pending_arrival_mark: None,
            // #0113: the scripted pass asked for every new UID it was given.
            // A test that wants a deadline-truncated pass clears this.
            bodies_complete: true,
            // #0041 added this field; the fake backend is a non-CONDSTORE
            // server, which is what every existing engine test assumed and
            // still asserts.
            highest_modseq: None,
            observed: None,
            delta_link: None,
            resume_stale: false,
            flag_scope: FlagScope::Whole,
            backlog: false,
        }
    }

    fn targets() -> Vec<SyncTarget> {
        vec![
            SyncTarget::new(MailboxRole::Inbox, "INBOX"),
            SyncTarget::new(MailboxRole::Archive, "Archive"),
        ]
    }

    /// [`raw`] with `attachments` files attached after its text.
    fn raw_with_attachments(name: &str, attachments: usize) -> Vec<u8> {
        let mut out = format!(
            "From: a@example.com\r\nTo: b@example.com\r\nSubject: {name}\r\n\
             Message-ID: <{name}@example.com>\r\nDate: Thu, 7 Aug 2025 10:00:00 +0000\r\n\
             MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\n{name} body\r\n"
        );
        for k in 0..attachments {
            out.push_str(&format!(
                "--b\r\nContent-Type: application/octet-stream\r\n\
                 Content-Disposition: attachment; filename=\"{name}-{k}.bin\"\r\n\r\n\
                 attachment {k} of {name}\r\n"
            ));
        }
        out.push_str("--b--\r\n");
        out.into_bytes()
    }

    /// A fixture whose blob store notes every sync and rename of its files.
    fn recording_fixture() -> (Fixture, crate::store::blobs::DurabilityLog) {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path().join("store.sqlite3")).unwrap();
        let (blobs, log) = BlobStore::recording(tmp.path().join("blobs"));
        let fx = Fixture {
            _tmp: tmp,
            store,
            blobs,
        };
        (fx, log)
    }

    /// Every blob rename of the log comes before its first row commit: the
    /// batch's blobs are staged together.
    fn assert_the_batch_is_staged_before_its_first_commit(
        log: &crate::store::blobs::DurabilityLog,
    ) {
        use crate::store::blobs::DurabilityEvent;
        let log = log.lock().unwrap();
        let last_rename = log
            .iter()
            .rposition(|e| matches!(e, DurabilityEvent::Renamed(_)))
            .unwrap();
        let first_row_commit = log
            .iter()
            .position(|e| matches!(e, DurabilityEvent::Committed(_)))
            .unwrap();
        assert!(last_rename < first_row_commit, "{log:?}");
    }

    /// Ingest's rule, through the engine's batched path: for every message of
    /// a batch, each blob its row references is synced, then renamed into
    /// place, before the transaction that writes the row commits. The syncs
    /// and renames are the process's own `fsync` and `rename` calls
    /// ([`crate::store::blobs::durability`]), so a write that skipped one
    /// fails here. The batch's blobs are staged together, so all of them are
    /// durable before the first row commits.
    #[test]
    fn every_row_of_a_batch_commits_after_its_blobs_are_durable() {
        use crate::store::blobs::durability;
        let (fx, log) = recording_fixture();
        let messages = [("one", 0), ("two", 2), ("three", 0), ("four", 3)];
        let mut backend = FakeBackend::default();
        backend.script(
            "INBOX",
            vec![Ok(fetch(
                messages
                    .iter()
                    .zip(1..)
                    .map(|((name, attachments), uid)| {
                        (uid, raw_with_attachments(name, *attachments))
                    })
                    .collect(),
            ))],
        );
        durability::watching_commits(&fx.store, &log, || {
            fx.run(&mut backend, &targets());
        });
        assert_eq!(fx.rows("inbox"), vec![1, 2, 3, 4]);

        let checked = durability::assert_rows_commit_after_their_blobs(&fx.store, &log);
        let blobs_per_row: Vec<usize> = checked.iter().map(|(_, blobs)| *blobs).collect();
        // The body and the raw message, and each attachment.
        assert_eq!(blobs_per_row, vec![2, 4, 2, 5]);
        assert_the_batch_is_staged_before_its_first_commit(&log);
    }

    /// A batch in which one message's blob cannot be written: that message
    /// is not written, and every other row still commits only after each of
    /// its blobs is synced and renamed.
    #[test]
    fn a_batch_with_an_unwritable_blob_commits_the_other_rows_after_their_blobs() {
        use crate::store::blobs::durability;
        let (fx, log) = recording_fixture();
        let messages: Vec<Vec<u8>> = ["one", "two", "three", "four"]
            .iter()
            .map(|name| raw_with_attachments(name, 1))
            .collect();
        // A directory with an entry where the third message's raw blob goes:
        // its rename into place fails.
        let blocked = fx.blobs.path_for(&crate::store::BlobHash::of(&messages[2]));
        std::fs::create_dir_all(blocked.join("occupied")).unwrap();
        let mut backend = FakeBackend::default();
        backend.script(
            "INBOX",
            vec![Ok(fetch(
                messages
                    .into_iter()
                    .zip(1..)
                    .map(|(raw, uid)| (uid, raw))
                    .collect(),
            ))],
        );
        durability::watching_commits(&fx.store, &log, || {
            fx.run(&mut backend, &targets());
        });
        assert_eq!(fx.rows("inbox"), vec![1, 2, 4]);

        let checked = durability::assert_rows_commit_after_their_blobs(&fx.store, &log);
        assert_eq!(checked.len(), 3);
        assert!(checked.iter().all(|(_, blobs)| *blobs == 3), "{checked:?}");
        assert_the_batch_is_staged_before_its_first_commit(&log);
    }

    /// A batch of messages each larger than a stage is parsed and staged one
    /// message at a time: beside the batch's raw bytes, the pass holds one
    /// message's parsed copy at most, as when each message was parsed and
    /// written on its own, and not the batch's.
    #[test]
    fn a_batch_of_large_messages_holds_one_parsed_message_at_a_time() {
        let fx = Fixture::new();
        let line = format!("{}\r\n", "x".repeat(74));
        let attachment = line.repeat(ingest::STAGE_BYTES / line.len() + 1);
        assert!(attachment.len() > ingest::STAGE_BYTES);
        let large = |name: &str| {
            format!(
                "From: a@example.com\r\nTo: b@example.com\r\nSubject: {name}\r\n\
                 Message-ID: <{name}@example.com>\r\nDate: Thu, 7 Aug 2025 10:00:00 +0000\r\n\
                 MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
                 --b\r\nContent-Type: text/plain\r\n\r\n{name} body\r\n\
                 --b\r\nContent-Type: application/octet-stream\r\n\
                 Content-Disposition: attachment; filename=\"{name}.bin\"\r\n\r\n\
                 {name}{attachment}--b--\r\n"
            )
            .into_bytes()
        };
        let mut backend = FakeBackend::default();
        backend.script(
            "INBOX",
            vec![Ok(fetch(vec![
                (1, large("one")),
                (2, large("two")),
                (3, large("three")),
            ]))],
        );
        held_parsed::reset_peak();
        fx.run(&mut backend, &targets());
        assert_eq!(fx.rows("inbox"), vec![1, 2, 3]);
        let peak = held_parsed::peak();
        assert!(
            peak > attachment.len() && peak < 2 * attachment.len(),
            "{peak} parsed bytes held at once, for attachments of {}",
            attachment.len()
        );
    }

    struct Fixture {
        _tmp: tempfile::TempDir,
        store: Store,
        blobs: BlobStore,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let store = Store::open(tmp.path().join("store.sqlite3")).unwrap();
            let blobs = BlobStore::new(tmp.path().join("blobs"));
            Self {
                _tmp: tmp,
                store,
                blobs,
            }
        }

        fn run(&self, backend: &mut FakeBackend, targets: &[SyncTarget]) -> SyncResult {
            self.run_with(backend, targets, usize::MAX, false)
        }

        fn run_with(
            &self,
            backend: &mut FakeBackend,
            targets: &[SyncTarget],
            limit: usize,
            dry_run: bool,
        ) -> SyncResult {
            self.run_until(backend, targets, limit, dry_run, None)
        }

        fn run_until(
            &self,
            backend: &mut FakeBackend,
            targets: &[SyncTarget],
            limit: usize,
            dry_run: bool,
            stop: Option<&Stop>,
        ) -> SyncResult {
            let run = SyncRun {
                store: &self.store,
                blobs: &self.blobs,
                account: "acct",
                targets,
                limit,
                dry_run,
                stop,
                observations: &ObservationSink::default(),
            };
            let mut span = TimingSpan::new("test");
            futures::executor::block_on(run_sync(backend, &run, &mut span)).unwrap()
        }

        fn rows(&self, mailbox: &str) -> Vec<i64> {
            let conn = self.store.conn();
            let mut stmt = conn
                .prepare(
                    "SELECT uid FROM messages WHERE account = 'acct' AND mailbox = ?1 \
                     ORDER BY uid",
                )
                .unwrap();
            let out = stmt
                .query_map([mailbox], |row| row.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            out
        }

        /// `(row id, uid)` for the mailbox, lowest UID first: what `rows`
        /// cannot say, which is whether a message kept the row it had or was
        /// written into a new one.
        fn row_ids(&self, mailbox: &str) -> Vec<(i64, i64)> {
            let conn = self.store.conn();
            let mut stmt = conn
                .prepare(
                    "SELECT id, uid FROM messages WHERE account = 'acct' AND mailbox = ?1 \
                     ORDER BY uid",
                )
                .unwrap();
            let out = stmt
                .query_map([mailbox], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            out
        }

        /// `(row id, uid)` of every row in the mailbox carrying `message_id`,
        /// which is what says whether a message ended on one row and which row
        /// that is: `rows` alone cannot tell a message that followed its row
        /// from one written into a fresh one beside it.
        fn rows_for(&self, mailbox: &str, message_id: &str) -> Vec<(i64, i64)> {
            let conn = self.store.conn();
            let mut stmt = conn
                .prepare(
                    "SELECT id, uid FROM messages WHERE account = 'acct' AND mailbox = ?1 \
                     AND message_id = ?2 ORDER BY uid",
                )
                .unwrap();
            let out = stmt
                .query_map((mailbox, message_id), |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            out
        }

        fn modseq(&self, mailbox: &str) -> Option<ModseqMark> {
            ingest::load_mailbox_cursor(&self.store, "acct", mailbox)
                .unwrap()
                .and_then(|c| c.highest_modseq)
        }

        fn cursor_mark(&self, mailbox: &str) -> Option<u32> {
            ingest::known_uids_with_cursor(&self.store, "acct", mailbox)
                .unwrap()
                .arrival_mark
        }

        /// The persisted `(hash, count, streak)` of the #0115 detector, or
        /// `None` when the mailbox has no marker row.
        fn streak(&self, mailbox: &str) -> Option<(u64, usize, u32)> {
            schema::get_meta(self.store.conn(), &nonconverging_key(mailbox))
                .unwrap()
                .as_deref()
                .and_then(parse_streak_row)
        }
    }

    // -----------------------------------------------------------------------
    // Engine tests: the loop itself, driven by the fake backend
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // PERSO-213: the cursor shapes of a backend that is not positional
    // -----------------------------------------------------------------------

    const OLD_LINK: &str =
        "https://graph.microsoft.com/v1.0/me/mailFolders('A')/messages/delta?$deltatoken=t1";
    const LINK: &str =
        "https://graph.microsoft.com/v1.0/me/mailFolders('A')/messages/delta?$deltatoken=t2";

    /// A message as Graph hands it over: parsed, under the hash of its
    /// Message-ID.
    fn parsed(name: &str) -> FetchedMessage {
        let email = parse_rfc822_to_fetched_email(&raw(name)).unwrap();
        FetchedMessage::parsed(
            ingest::graph_uid(&format!("<{name}@example.com>")),
            ParsedMessage {
                email,
                threading: ingest::ThreadHints::default(),
                item: format!("item-{name}"),
            },
        )
    }

    /// A Graph folder over `messages`: no UID listing, the cursor shape
    /// `observed`.
    fn folder_fetch(messages: Vec<FetchedMessage>, observed: Observed) -> MailboxFetch {
        let mut fetch = fetch(Vec::new());
        fetch.messages = messages;
        fetch.listed = Vec::new();
        fetch.observed = Some(observed);
        fetch
    }

    fn inbox_only() -> Vec<SyncTarget> {
        vec![SyncTarget::new(MailboxRole::Inbox, "Inbox")]
    }

    impl Fixture {
        fn delta_link(&self, mailbox: &str) -> Option<String> {
            ingest::load_mailbox_cursor(&self.store, "acct", mailbox)
                .unwrap()
                .and_then(|c| c.deltalink)
        }

        fn exists(&self, mailbox: &str) -> Option<i64> {
            self.store
                .conn()
                .query_row(
                    "SELECT exists_count FROM mailboxes WHERE account = 'acct' AND name = ?1",
                    [mailbox],
                    |r| r.get(0),
                )
                .unwrap()
        }
    }

    /// A whole Graph enumeration records the folder's identity where IMAP
    /// keeps UIDVALIDITY, its count, and the link it earned, and no
    /// positional column: a folder listed by id has no top and no arrival
    /// mark.
    #[test]
    fn a_whole_folder_listing_records_its_identity_count_and_earned_link() {
        let fx = Fixture::new();
        let mut inbox = folder_fetch(
            vec![parsed("a"), parsed("b")],
            Observed::Folder {
                identity: Some(77),
                exists: 5,
            },
        );
        inbox.delta_link = Some(LINK.into());
        let mut backend = FakeBackend::default();
        backend.script("Inbox", vec![Ok(inbox)]);
        let result = fx.run(&mut backend, &inbox_only());

        assert_eq!(result.saved, 2);
        let cursor = ingest::load_mailbox_cursor(&fx.store, "acct", "inbox")
            .unwrap()
            .unwrap();
        assert_eq!(cursor.uidvalidity, Some(77));
        assert_eq!(cursor.deltalink.as_deref(), Some(LINK));
        assert_eq!((cursor.last_uid, cursor.arrival_mark), (None, None));
        assert_eq!(fx.exists("inbox"), Some(5));
    }

    /// A link claims the store held the whole folder: a pass that left mail
    /// behind keeps the stored one and still records what it observed, and a
    /// pass that earned its claim but offers no link drops the stored one,
    /// which is older than a listing it has just consumed whole.
    #[test]
    fn a_folder_pass_keeps_or_drops_the_stored_link_by_what_it_earned() {
        let fx = Fixture::new();
        ingest::record_delta_token(&fx.store, "acct", "inbox", 77, OLD_LINK);
        let folder = Observed::Folder {
            identity: Some(77),
            exists: 1,
        };

        let mut short = folder_fetch(vec![parsed("a")], folder.clone());
        short.delta_link = Some(LINK.into());
        short.download_incomplete = true;
        let mut backend = FakeBackend::default();
        backend.script("Inbox", vec![Ok(short)]);
        fx.run(&mut backend, &inbox_only());
        assert_eq!(fx.delta_link("inbox").as_deref(), Some(OLD_LINK));
        assert_eq!(fx.exists("inbox"), Some(1));

        let mut backend = FakeBackend::default();
        backend.script("Inbox", vec![Ok(folder_fetch(Vec::new(), folder))]);
        fx.run(&mut backend, &inbox_only());
        assert_eq!(fx.delta_link("inbox"), None);
    }

    /// A change set observes no count, so it writes its link and nothing else,
    /// and only when it earned it.
    #[test]
    fn a_change_set_records_only_the_link_it_earned() {
        let fx = Fixture::new();
        ingest::record_mailbox_cursor(
            &fx.store,
            "acct",
            "inbox",
            &ingest::MailboxCursor {
                uidvalidity: Some(77),
                exists: Some(42),
                deltalink: Some(OLD_LINK.into()),
                ..Default::default()
            },
        )
        .unwrap();
        let changes = Observed::Partial { identity: Some(77) };

        let mut short = folder_fetch(vec![parsed("a")], changes.clone());
        short.delta_link = Some(LINK.into());
        short.bodies_complete = false;
        let mut backend = FakeBackend::default();
        backend.script("Inbox", vec![Ok(short)]);
        fx.run(&mut backend, &inbox_only());
        assert_eq!(fx.delta_link("inbox").as_deref(), Some(OLD_LINK));

        let mut whole = folder_fetch(vec![parsed("b")], changes);
        whole.delta_link = Some(LINK.into());
        let mut backend = FakeBackend::default();
        backend.script("Inbox", vec![Ok(whole)]);
        fx.run(&mut backend, &inbox_only());
        assert_eq!(fx.delta_link("inbox").as_deref(), Some(LINK));
        assert_eq!(fx.exists("inbox"), Some(42), "the last known count stays");
    }

    /// A resume point the listing found stale is dropped before the first
    /// mailbox is ingested, so a pass stopped there does not leave it for the
    /// next one to walk again.
    #[test]
    fn a_stale_resume_point_is_dropped_before_any_mailbox_is_ingested() {
        let fx = Fixture::new();
        ingest::record_delta_token(&fx.store, "acct", "inbox", 77, OLD_LINK);
        let mut stale = folder_fetch(vec![parsed("a")], Observed::Partial { identity: None });
        stale.resume_stale = true;
        let mut backend = FakeBackend::default();
        backend.script("Inbox", vec![Ok(stale)]);
        let (stop, _) = stop_from(StopPoint::Mailbox(0));
        fx.run_until(&mut backend, &inbox_only(), 100, false, Some(&stop));
        assert_eq!(fx.delta_link("inbox"), None);
        assert!(fx.rows("inbox").is_empty());
    }

    /// The link's claim, as the four facts of a pass that decide it (#0042,
    /// PERSO-202).
    #[test]
    fn a_delta_link_is_only_earned_by_a_pass_that_covered_the_folder() {
        // covered, nothing left behind, everything written.
        assert!(earns_delta_link(true, false, false, true));
        // A read state the store failed to write (PERSO-202).
        assert!(!earns_delta_link(true, false, false, false));
        // An enumeration that did not see the whole folder.
        assert!(!earns_delta_link(false, false, false, true));
        // A pass that left new messages undownloaded.
        assert!(!earns_delta_link(true, true, false, true));
        // A message downloaded and not written is as absent as one never
        // fetched, so the link would over-claim.
        assert!(!earns_delta_link(true, false, true, true));
    }

    fn raw_dated(name: &str, date: &str) -> Vec<u8> {
        format!(
            "From: a@example.com\r\nTo: b@example.com\r\nSubject: {name}\r\n\
             Message-ID: <{name}@example.com>\r\nDate: {date}\r\n\r\n{name} body\r\n"
        )
        .into_bytes()
    }

    /// The flags the store holds for the row on `uid`.
    fn flags_of(fx: &Fixture, uid: i64) -> MessageFlags {
        let flags: Option<String> = fx
            .store
            .conn()
            .query_row("SELECT flags FROM messages WHERE uid = ?1", [uid], |r| {
                r.get(0)
            })
            .unwrap();
        MessageFlags::parse(flags.as_deref().unwrap_or_default())
    }

    /// A listing that states only the read state and the last verb (Graph's)
    /// merges them: the server's read state replaces the row's, and an
    /// answered bit it does not state is kept, where IMAP's whole flag set
    /// replaces all three bits (#TKT-0051, PERSO-171).
    #[test]
    fn a_listing_that_states_only_the_read_state_keeps_the_answered_bit() {
        for (scope, answered) in [(FlagScope::Whole, false), (FlagScope::ReadAndVerb, true)] {
            let fx = Fixture::new();
            let mut first = FakeBackend::default();
            first.script("Inbox", vec![Ok(fetch(vec![(5, raw("held"))]))]);
            fx.run(&mut first, &inbox_only());
            let replied = MessageFlags {
                answered: true,
                ..MessageFlags::default()
            };
            fx.store
                .conn()
                .execute(
                    "UPDATE messages SET flags = ?1 WHERE uid = 5",
                    [replied.to_flag_string()],
                )
                .unwrap();

            let mut listed = fetch(Vec::new());
            listed.listed = vec![5];
            listed.known_flags = vec![(5, MessageFlags::seen(true))];
            listed.flag_scope = scope;
            let mut second = FakeBackend::default();
            second.script("Inbox", vec![Ok(listed)]);
            let result = fx.run(&mut second, &inbox_only());

            assert_eq!(result.flags_updated, 1, "{scope:?}");
            let flags = flags_of(&fx, 5);
            assert!(flags.seen, "{scope:?}");
            assert_eq!(flags.answered, answered, "{scope:?}");
        }
    }

    /// PERSO-172: a backend that drains a backlog by id, newest first, inserts
    /// mail that is old to its owner, so it announces only an inbox row dated
    /// after everything the account held when the pass began. A backend whose
    /// UIDs grow with arrival announces every inbox row above the mailbox's
    /// previous top, whatever its date (PERSO-186). A first sync announces
    /// nothing under either.
    #[test]
    fn a_backend_that_drains_by_id_announces_only_mail_newer_than_the_store() {
        let old = "Wed, 6 Aug 2025 10:00:00 +0000";
        let held = "Thu, 7 Aug 2025 10:00:00 +0000";
        let fresh = "Fri, 8 Aug 2025 10:00:00 +0000";
        for (new_mail, announced) in [
            (NewMail::AboveTop, vec!["old", "fresh"]),
            (NewMail::NewerThanHeld, vec!["fresh"]),
        ] {
            let fx = Fixture::new();
            let mut first = FakeBackend {
                new_mail: Some(new_mail),
                ..FakeBackend::default()
            };
            first.script("Inbox", vec![Ok(fetch(vec![(5, raw_dated("held", held))]))]);
            let result = fx.run(&mut first, &inbox_only());
            assert!(
                result.new_inbox_mail.is_empty(),
                "a first sync announces nothing under {new_mail:?}"
            );

            let mut second = FakeBackend {
                new_mail: Some(new_mail),
                ..FakeBackend::default()
            };
            let mut drain = fetch(vec![
                (6, raw_dated("old", old)),
                (7, raw_dated("fresh", fresh)),
            ]);
            drain.listed = vec![5, 6, 7];
            second.script("Inbox", vec![Ok(drain)]);
            let result = fx.run(&mut second, &inbox_only());
            assert_eq!(result.saved, 2);
            let mut subjects: Vec<&str> = result
                .new_inbox_mail
                .iter()
                .map(|m| m.subject.as_str())
                .collect();
            subjects.sort_unstable();
            let mut announced = announced;
            announced.sort_unstable();
            assert_eq!(subjects, announced, "{new_mail:?}");
        }
    }

    /// PERSO-172: a window the cap alone cut short owes the next one at once,
    /// but only when it landed whole and moved the drain on: a window whose
    /// every message failed, or one cut by its own body pass, waits for the
    /// interval.
    #[test]
    fn only_a_capped_window_that_moved_the_drain_on_owes_a_follow_up() {
        let window = |messages: Vec<(i64, Vec<u8>)>, complete: bool| {
            let mut f = fetch(messages);
            f.backlog = true;
            f.download_incomplete = true;
            f.bodies_complete = complete;
            f
        };
        let cases = [
            (vec![(1, raw("a")), (2, raw("b"))], true, true),
            (vec![(1, unparsable()), (2, unparsable())], true, false),
            (vec![(1, raw("a")), (2, unparsable())], true, false),
            (vec![(1, raw("a"))], false, false),
        ];
        for (messages, complete, owed) in cases {
            let fx = Fixture::new();
            let mut backend = FakeBackend::default();
            backend.script("Inbox", vec![Ok(window(messages, complete))]);
            let result = fx.run(&mut backend, &inbox_only());
            assert_eq!(
                result.backlogged,
                if owed {
                    vec!["Inbox".to_string()]
                } else {
                    Vec::new()
                }
            );
        }
    }

    /// PERSO-213: the backend finishes every target whose pass the engine
    /// closed, telling it whether the pass stops there, and none on a dry run
    /// or whose listing failed.
    #[test]
    fn the_backend_finishes_each_closed_target() {
        let fx = Fixture::new();
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![(1, raw("a"))]))]);
        fx.run(&mut backend, &targets());
        assert_eq!(backend.finished, vec![(0, false)], "Archive did not list");

        let mut dry = FakeBackend::default();
        dry.script("INBOX", vec![Ok(fetch(vec![(2, raw("b"))]))]);
        fx.run_with(&mut dry, &targets(), usize::MAX, true);
        assert!(dry.finished.is_empty());

        let mut stopped = FakeBackend::default();
        stopped.script(
            "INBOX",
            vec![Ok(fetch(
                (10..60).map(|uid| (uid, raw(&format!("m{uid}")))).collect(),
            ))],
        );
        stopped.script("Archive", vec![Ok(fetch(vec![(3, raw("c"))]))]);
        let (stop, _) = stop_from(StopPoint::Chunk);
        fx.run_until(&mut stopped, &targets(), usize::MAX, false, Some(&stop));
        assert_eq!(stopped.finished, vec![(0, true)]);
    }

    /// PERSO-213: a message a backend hands over already parsed, as Graph
    /// does since it never returns the original MIME, is ingested under the
    /// UID the backend derived, with its flags and the threading signals it
    /// carries, and with no raw blob.
    #[test]
    fn a_parsed_message_is_ingested_with_its_threading_signals_and_no_raw() {
        let fx = Fixture::new();
        let mut email = parse_rfc822_to_fetched_email(&raw("parsed")).unwrap();
        email.flags = MessageFlags::seen(true);
        let uid = ingest::graph_uid("<parsed@example.com>");
        let mut inbox = fetch(Vec::new());
        inbox.messages.push(FetchedMessage::parsed(
            uid,
            ParsedMessage {
                email,
                threading: ingest::ThreadHints {
                    in_reply_to: None,
                    references: None,
                    conversation_id: Some("C1".into()),
                },
                item: "AAMk1".into(),
            },
        ));
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(inbox)]);
        let result = fx.run(
            &mut backend,
            &[SyncTarget::new(MailboxRole::Inbox, "INBOX")],
        );

        assert_eq!(result.saved, 1);
        assert_eq!(fx.rows("inbox"), vec![uid]);
        let (flags, conversation): (Option<String>, Option<String>) = fx
            .store
            .conn()
            .query_row(
                "SELECT flags, conversation_id FROM messages WHERE uid = ?1",
                [uid],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(MessageFlags::parse(flags.as_deref().unwrap_or_default()).seen);
        assert_eq!(conversation.as_deref(), Some("C1"));
        let raws: i64 = fx
            .store
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM message_blobs WHERE kind = 'raw'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(raws, 0, "a parsed message has no raw to keep");
    }

    /// A `Stop` that answers yes from `from` on, recording every point it was
    /// asked at.
    fn stop_from(from: StopPoint) -> (Stop, std::sync::Arc<std::sync::Mutex<Vec<StopPoint>>>) {
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = std::sync::Arc::clone(&asked);
        let stop = Stop::new(move |point| {
            let mut log = log.lock().unwrap();
            log.push(point);
            log.contains(&from)
        });
        (stop, asked)
    }

    /// PERSO-127: a pass told to stop at the second mailbox keeps what the
    /// first one wrote, rows and cursor, and leaves the second untouched,
    /// downloaded or not. Nothing is asked after the stop, and the prune pass
    /// does not run.
    #[test]
    fn a_pass_stopped_at_a_mailbox_boundary_keeps_the_mailboxes_before_it() {
        let fx = Fixture::new();
        // A row the server no longer lists, which a finished pass would prune.
        let mut first = FakeBackend::default();
        // Archive is left unscripted, so it fails and records no cursor.
        first.script("INBOX", vec![Ok(fetch(vec![(90, raw("gone"))]))]);
        fx.run(&mut first, &targets());
        assert_eq!(fx.rows("inbox"), vec![90]);

        let mut backend = FakeBackend::default();
        let mut inbox = fetch(vec![(101, raw("in"))]);
        inbox.vanished = vec![90];
        backend.script("INBOX", vec![Ok(inbox)]);
        backend.script("Archive", vec![Ok(fetch(vec![(201, raw("arch"))]))]);
        let (stop, asked) = stop_from(StopPoint::Mailbox(1));
        let result = fx.run_until(&mut backend, &targets(), usize::MAX, false, Some(&stop));

        assert_eq!(fx.rows("inbox"), vec![90, 101], "the first mailbox stays");
        assert!(fx.rows("archive").is_empty(), "the second is not written");
        assert!(
            ingest::load_mailbox_cursor(&fx.store, "acct", "archive")
                .unwrap()
                .is_none(),
            "a mailbox the pass stopped before records no cursor"
        );
        assert_eq!(result.saved, 1);
        assert_eq!(result.pruned, 0, "a stopped pass prunes nothing");
        assert_eq!(
            *asked.lock().unwrap(),
            vec![
                StopPoint::Fetch,
                StopPoint::Mailbox(0),
                StopPoint::Chunk,
                StopPoint::Mailbox(1)
            ],
            "the stop is the last question the pass asks"
        );
    }

    /// PERSO-300: a stop that lands while a mailbox's ingest is under way
    /// ends the pass once the batch in hand is ingested. No further batch is
    /// downloaded, the mailbox is closed with what it wrote, its cursor
    /// included, and nothing after it is touched.
    ///
    /// The batch in hand is the newest, so the cursor's top is the top of the
    /// mailbox, and what keeps the older arrivals the stop left on the server
    /// from passing for backlog is the arrival mark: it stays below them
    /// until a pass brings them in.
    ///
    /// Before PERSO-300 a mailbox's ingest was never interrupted, and the
    /// daemon kept writing a 6,360-message folder for about three minutes
    /// after the cancel was acknowledged.
    #[test]
    fn a_stop_during_a_mailbox_ingest_ends_the_pass_after_the_batch_in_hand() {
        let fx = Fixture::new();
        let message = |uid: i64| (uid, raw(&format!("m{uid}")));
        // History: the mailbox's first ten messages, so the arrivals below
        // have a recorded top to arrive above.
        let mut first = FakeBackend::default();
        first.script("INBOX", vec![Ok(fetch((1..=10).map(message).collect()))]);
        fx.run(&mut first, &targets());
        assert_eq!(fx.cursor_mark("inbox"), None, "the history pass caught up");

        let top = 10 + 5 * FAKE_BATCH as i64;
        let arrivals = || {
            let mut inbox = fetch((11..=top).map(message).collect());
            inbox.listed = (1..=top).collect();
            inbox
        };
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(arrivals())]);
        backend.script("Archive", vec![Ok(fetch(vec![(201, raw("arch"))]))]);
        // The cancel lands while the first batch is being ingested: the
        // first question the engine asks after it is the next batch's.
        let (stop, asked) = stop_from(StopPoint::Chunk);
        let result = fx.run_until(&mut backend, &targets(), usize::MAX, false, Some(&stop));

        assert_eq!(backend.batches, 1, "no batch is downloaded after the stop");
        let newest = top - FAKE_BATCH as i64 + 1;
        assert_eq!(
            fx.rows("inbox"),
            (1..=10).chain(newest..=top).collect::<Vec<_>>(),
            "the batch in hand, the newest, is written, and nothing after it"
        );
        assert_eq!(result.saved, FAKE_BATCH);
        assert_eq!(result.bodies_truncated, 1, "the mailbox is closed short");
        let cursor = ingest::load_mailbox_cursor(&fx.store, "acct", "inbox")
            .unwrap()
            .expect("the mailbox the stop landed in records its cursor");
        assert_eq!(cursor.last_uid, Some(top));
        assert_eq!(
            fx.cursor_mark("inbox"),
            Some(10),
            "the mark stays below the arrivals the stop left on the server"
        );
        assert!(
            fx.rows("archive").is_empty(),
            "the next mailbox is untouched"
        );
        assert_eq!(
            *asked.lock().unwrap(),
            vec![StopPoint::Fetch, StopPoint::Mailbox(0), StopPoint::Chunk],
            "the stop is the last question the pass asks"
        );

        // The next pass downloads what the stop left, and the mark lets go.
        let mut resumed = FakeBackend {
            honour_skip_list: true,
            ..FakeBackend::default()
        };
        resumed.script("INBOX", vec![Ok(arrivals())]);
        resumed.script("Archive", vec![Ok(fetch(vec![(201, raw("arch"))]))]);
        fx.run(&mut resumed, &targets());
        assert_eq!(fx.rows("inbox"), (1..=top).collect::<Vec<_>>());
        assert_eq!(fx.cursor_mark("inbox"), None);
    }

    /// A mailbox closed short after a batch keeps the CONDSTORE mark it
    /// resumed from (PERSO-202, PERSO-300).
    ///
    /// Since PERSO-300 a mailbox can end its pass after any batch: a stop asked
    /// between two batches, or the pass's body budget spent, which the backend
    /// answers with `Done { complete: false }`. Either leaves bodies on the
    /// server, and the mark the pass would record vouches for flags it read
    /// off a listing whose new mail it never finished, so the engine keeps the
    /// stored one, as it does on a deadline cut (#0113). The next complete
    /// pass records its own.
    #[test]
    fn a_mailbox_closed_short_after_a_batch_keeps_the_mark_it_resumed_from() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let message = |uid: i64| (uid, raw(&format!("m{uid}")));
        let mut first = FakeBackend::default();
        let mut history = fetch((1..=10).map(message).collect());
        history.highest_modseq = Some(mark(100, 1));
        first.script("INBOX", vec![Ok(history)]);
        fx.run(&mut first, &targets);
        assert_eq!(fx.modseq("inbox"), Some(mark(100, 1)));

        let top = 10 + 3 * FAKE_BATCH as i64;
        let arrivals = |modseq: u64| {
            let mut inbox = fetch((11..=top).map(message).collect());
            inbox.listed = (1..=top).collect();
            inbox.highest_modseq = Some(mark(modseq, 1));
            inbox
        };

        // A stop lands while the first batch is ingested.
        let mut stopped = FakeBackend::default();
        stopped.script("INBOX", vec![Ok(arrivals(200))]);
        let (stop, _) = stop_from(StopPoint::Chunk);
        let result = fx.run_until(&mut stopped, &targets, usize::MAX, false, Some(&stop));
        assert_eq!(stopped.batches, 1);
        assert_eq!(result.bodies_truncated, 1);
        assert_eq!(
            fx.modseq("inbox"),
            Some(mark(100, 1)),
            "a mailbox stopped after a batch keeps the stored mark"
        );

        // The pass's budget runs out after one batch: the backend hands over
        // the newest batch and then ends the body pass short.
        let mut budget = FakeBackend {
            honour_skip_list: true,
            ..FakeBackend::default()
        };
        let mut cut = arrivals(300);
        cut.messages.truncate(2 * FAKE_BATCH);
        cut.messages.drain(..FAKE_BATCH);
        cut.bodies_complete = false;
        budget.script("INBOX", vec![Ok(cut)]);
        let result = fx.run(&mut budget, &targets);
        assert_eq!(budget.batches, 1);
        assert_eq!(result.bodies_truncated, 1);
        assert_eq!(
            fx.modseq("inbox"),
            Some(mark(100, 1)),
            "so does one whose body budget ran out"
        );

        // The pass that brings the rest in records its own.
        let mut resumed = FakeBackend {
            honour_skip_list: true,
            ..FakeBackend::default()
        };
        resumed.script("INBOX", vec![Ok(arrivals(400))]);
        let result = fx.run(&mut resumed, &targets);
        assert_eq!(result.bodies_truncated, 0);
        assert_eq!(fx.rows("inbox"), (1..=top).collect::<Vec<_>>());
        assert_eq!(fx.modseq("inbox"), Some(mark(400, 1)));
    }

    /// A pass told to stop before its fetch asks the transport for nothing
    /// and writes nothing.
    #[test]
    fn a_pass_stopped_before_its_fetch_asks_the_transport_for_nothing() {
        let fx = Fixture::new();
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![(101, raw("in"))]))]);
        let (stop, _) = stop_from(StopPoint::Fetch);
        fx.run_until(&mut backend, &targets(), usize::MAX, false, Some(&stop));

        assert!(
            backend.seen.is_empty(),
            "the transport was asked: {:?}",
            backend.seen
        );
        assert!(fx.rows("inbox").is_empty());
    }

    /// #0115, the pure half: only an identical fingerprint continues a streak,
    /// and the log line is throttled to 2, 3, then every tenth.
    #[test]
    fn a_streak_continues_only_on_an_identical_fingerprint() {
        let first = fingerprint(&[102, 101]);
        assert_eq!(
            first,
            fingerprint(&[101, 102]),
            "the UID set is order-independent"
        );
        assert_ne!(first, fingerprint(&[101, 103]));

        assert_eq!(advance_streak(None, first), (first.0, first.1, 1));
        assert_eq!(
            advance_streak(Some((first.0, first.1, 1)), first),
            (first.0, first.1, 2)
        );
        assert_eq!(
            advance_streak(Some((first.0, first.1, 9)), first),
            (first.0, first.1, 10)
        );

        let other = fingerprint(&[101, 103]);
        assert_eq!(
            advance_streak(Some((first.0, first.1, 7)), other),
            (other.0, other.1, 1),
            "a different set starts over"
        );
        // A count that disagrees is a new fingerprint even if the hash did not.
        assert_eq!(
            advance_streak(Some((first.0, first.1 + 1, 4)), first),
            (first.0, first.1, 1)
        );

        let loud: Vec<u32> = (1..=32).filter(|&s| streak_is_loud(s)).collect();
        assert_eq!(loud, vec![2, 3, 10, 20, 30]);

        assert_eq!(parse_streak_row("7:2:3"), Some((7, 2, 3)));
        assert_eq!(
            parse_streak_row("7:2"),
            None,
            "a malformed row starts the streak over"
        );
        assert_eq!(parse_streak_row("7:2:3:4"), None);
    }

    /// #0115: two complete passes that download the same UIDs are the #0112
    /// shape, and the pass that sees the repeat says so. A third repeat keeps
    /// saying it; a pass with a different set is the fetch converging again.
    #[test]
    fn a_pass_that_downloads_the_same_uids_again_reports_a_fetch_that_is_not_converging() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        let same = || Ok(fetch(vec![(101, raw("one")), (102, raw("two"))]));
        backend.script(
            "INBOX",
            vec![same(), same(), same(), Ok(fetch(vec![(103, raw("three"))]))],
        );

        let first = fx.run(&mut backend, &targets);
        assert!(
            first.non_converging.is_empty(),
            "one download of a UID set proves nothing"
        );
        assert_eq!(fx.streak("inbox").map(|s| s.2), Some(1));

        let second = fx.run(&mut backend, &targets);
        assert_eq!(second.non_converging, vec!["INBOX".to_string()]);
        assert_eq!(fx.streak("inbox").map(|s| s.2), Some(2));

        let third = fx.run(&mut backend, &targets);
        assert_eq!(
            third.non_converging,
            vec!["INBOX".to_string()],
            "and keeps saying it"
        );
        assert_eq!(fx.streak("inbox").map(|s| s.2), Some(3));

        let moved_on = fx.run(&mut backend, &targets);
        assert!(
            moved_on.non_converging.is_empty(),
            "a different set is a fetch making progress"
        );
        assert_eq!(fx.streak("inbox").map(|s| s.2), Some(1));
    }

    /// #0115: a pass that is short by design is expected to leave work behind,
    /// so it neither counts as a repeat nor clears the streak the passes before
    /// it built up.
    #[test]
    fn a_short_repeat_pass_neither_counts_nor_resets_the_streak() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        let same = || fetch(vec![(101, raw("one")), (102, raw("two"))]);
        let truncated = || {
            let mut f = same();
            f.bodies_complete = false;
            f.download_incomplete = true;
            Ok(f)
        };
        backend.script("INBOX", vec![Ok(same()), truncated(), truncated()]);

        fx.run(&mut backend, &targets);
        assert_eq!(fx.streak("inbox").map(|s| s.2), Some(1));

        let cut = fx.run(&mut backend, &targets);
        assert!(
            cut.non_converging.is_empty(),
            "a truncated pass may repeat itself"
        );
        assert_eq!(
            fx.streak("inbox").map(|s| s.2),
            Some(1),
            "and leaves the marker alone"
        );

        let cut_again = fx.run(&mut backend, &targets);
        assert!(cut_again.non_converging.is_empty());
        assert_eq!(fx.streak("inbox").map(|s| s.2), Some(1));
    }

    /// PERSO-186: an inbox message is announced as new mail only when it lands
    /// above the top the mailbox's cursor recorded before the pass. The first
    /// pass has no top and is backlog, a UID under the top is older mail a
    /// wider pass reached, a renumbered mailbox is a refetch, and an archive
    /// arrival is never announced; each announcement names the row it wrote.
    #[test]
    fn only_inbox_mail_above_the_previous_top_is_announced() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        let mut renumbered = fetch(vec![(1, raw("r1")), (2, raw("r2"))]);
        renumbered.uidvalidity_reset = true;
        renumbered.state.uid_validity = Some(8);
        backend.script(
            "INBOX",
            vec![
                Ok(fetch(vec![(101, raw("one")), (102, raw("two"))])),
                Ok(fetch(vec![(90, raw("older")), (103, raw("three"))])),
                Ok(renumbered),
            ],
        );
        backend.script(
            "Archive",
            vec![
                Ok(fetch(vec![(55, raw("old"))])),
                Ok(fetch(vec![(56, raw("filed"))])),
                Ok(fetch(vec![])),
            ],
        );

        let first = fx.run(&mut backend, &targets);
        assert_eq!(first.saved, 3);
        assert!(first.new_inbox_mail.is_empty(), "the first pass is backlog");

        let second = fx.run(&mut backend, &targets);
        assert_eq!(second.saved, 3);
        let announced: Vec<(&str, i64)> = second
            .new_inbox_mail
            .iter()
            .map(|mail| (mail.subject.as_str(), mail.row_id))
            .collect();
        let row_of_103 = fx
            .row_ids("inbox")
            .into_iter()
            .find(|(_, uid)| *uid == 103)
            .map(|(id, _)| id)
            .unwrap();
        assert_eq!(announced, vec![("three", row_of_103)]);

        let reset = fx.run(&mut backend, &targets);
        assert_eq!(reset.uidvalidity_resets, 1);
        assert!(reset.saved > 0);
        assert!(
            reset.new_inbox_mail.is_empty(),
            "a renumbered mailbox is a refetch"
        );
    }

    /// The subjects a pass announced as new mail, in the order it wrote them.
    fn announced(result: &SyncResult) -> Vec<&str> {
        result
            .new_inbox_mail
            .iter()
            .map(|mail| mail.subject.as_str())
            .collect()
    }

    /// `ingest_failures.was_arrival` of `uid` in the inbox; `None` when the
    /// message has no failure row.
    fn was_arrival(fx: &Fixture, uid: i64) -> Option<Option<bool>> {
        use rusqlite::OptionalExtension as _;
        fx.store
            .conn()
            .query_row(
                "SELECT was_arrival FROM ingest_failures
                 WHERE account = 'acct' AND mailbox = 'inbox' AND uid = ?1",
                [uid],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    }

    /// A pass over an INBOX that lists 101, 102 and 103 and hands `messages`
    /// over.
    fn of_three(messages: Vec<FetchedMessage>) -> Result<MailboxFetch> {
        let mut fetch = fetch(Vec::new());
        fetch.messages = messages;
        fetch.listed = vec![101, 102, 103];
        Ok(fetch)
    }

    fn message(uid: i64, name: &str) -> FetchedMessage {
        FetchedMessage::raw(uid, raw(name), MessageFlags::default())
    }

    /// PERSO-335: an inbox message above the mailbox's top that its pass
    /// could not write, unwritable or refused by the server, is announced by
    /// the pass that writes it, although the top has moved past it by then:
    /// once, naming the row it wrote, and by no pass after that.
    #[test]
    fn an_arrival_written_on_a_later_pass_is_announced_once() {
        for refused in [false, true] {
            let fx = Fixture::new();
            let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
            let failing = if refused {
                FetchedMessage::refused(102, "the server answered NO".to_string())
            } else {
                FetchedMessage::raw(102, unparsable(), MessageFlags::default())
            };
            let mut backend = FakeBackend::default();
            backend.script(
                "INBOX",
                vec![
                    Ok(fetch(vec![(101, raw("one"))])),
                    of_three(vec![failing, message(103, "three")]),
                    of_three(vec![message(102, "late")]),
                    // Handed over again: written and announced already.
                    of_three(vec![message(102, "late")]),
                ],
            );

            assert!(announced(&fx.run(&mut backend, &targets)).is_empty());
            let failed = fx.run(&mut backend, &targets);
            assert_eq!(announced(&failed), vec!["three"], "refused: {refused}");
            assert_eq!(
                ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 102),
                1
            );

            let written = fx.run(&mut backend, &targets);
            assert_eq!(written.saved, 1);
            let row_of_102 = fx.rows_for("inbox", "<late@example.com>")[0].0;
            let named: Vec<(&str, i64)> = written
                .new_inbox_mail
                .iter()
                .map(|mail| (mail.subject.as_str(), mail.row_id))
                .collect();
            assert_eq!(named, vec![("late", row_of_102)], "refused: {refused}");
            assert_eq!(was_arrival(&fx, 102), None, "its failure row is gone");

            assert!(announced(&fx.run(&mut backend, &targets)).is_empty());
        }
    }

    /// PERSO-335: the answer is the first failure's. An arrival that fails on
    /// pass after pass, until it is given up on, while newer mail keeps
    /// landing above it, is still announced by the pass that writes it.
    #[test]
    fn an_arrival_that_fails_on_several_passes_keeps_its_first_answer() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let poisoned = || FetchedMessage::raw(102, unparsable(), MessageFlags::default());
        let mut backend = FakeBackend::default();
        backend.script(
            "INBOX",
            vec![
                Ok(fetch(vec![(101, raw("one"))])),
                of_three(vec![poisoned()]),
                of_three(vec![poisoned(), message(103, "three")]),
                of_three(vec![poisoned()]),
                of_three(vec![message(102, "late")]),
            ],
        );

        fx.run(&mut backend, &targets);
        for pass in 1..=ingest::MAX_INGEST_ATTEMPTS {
            // Passes an hour apart, so each counts (PERSO-333 review).
            ingest::space_ingest_failures(&fx.store);
            fx.run(&mut backend, &targets);
            assert_eq!(was_arrival(&fx, 102), Some(Some(true)), "pass {pass}");
        }
        assert_eq!(
            ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 102),
            ingest::MAX_INGEST_ATTEMPTS,
            "given up on"
        );

        assert_eq!(announced(&fx.run(&mut backend, &targets)), vec!["late"]);
    }

    /// PERSO-335: a message that was no new mail at the pass that first
    /// failed to write it is not announced when a later pass writes it: older
    /// mail under the top that a wider pass reached, the backlog of a first
    /// sync, the refetch of a renumbered mailbox, and an arrival in another
    /// mailbox than the inbox.
    #[test]
    fn mail_that_was_no_arrival_when_it_first_failed_is_not_announced_late() {
        let inbox = || vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut renumbered = fetch(vec![(1, raw("r1")), (2, unparsable())]);
        renumbered.uidvalidity_reset = true;
        renumbered.state.uid_validity = Some(8);
        let mut refetched = fetch(vec![(2, raw("late"))]);
        refetched.state.uid_validity = Some(8);
        refetched.listed = vec![1, 2];
        let mut wider = fetch(vec![(90, unparsable())]);
        wider.listed = vec![90, 101];
        let mut reached = fetch(vec![(90, raw("late"))]);
        reached.listed = vec![90, 101];
        let mut second = fetch(vec![(102, raw("late"))]);
        second.listed = vec![101, 102];
        let cases: [(&str, i64, Vec<Result<MailboxFetch>>); 3] = [
            (
                "under the top",
                90,
                vec![Ok(fetch(vec![(101, raw("one"))])), Ok(wider), Ok(reached)],
            ),
            (
                "a first sync",
                102,
                vec![
                    Ok(fetch(vec![(101, raw("one")), (102, unparsable())])),
                    Ok(second),
                ],
            ),
            (
                "a renumbered mailbox",
                2,
                vec![
                    Ok(fetch(vec![(101, raw("one"))])),
                    Ok(renumbered),
                    Ok(refetched),
                ],
            ),
        ];
        for (case, uid, passes) in cases {
            let fx = Fixture::new();
            let count = passes.len();
            let mut backend = FakeBackend::default();
            backend.script("INBOX", passes);
            for _ in 1..count {
                assert!(
                    announced(&fx.run(&mut backend, &inbox())).is_empty(),
                    "{case}"
                );
            }
            assert_eq!(was_arrival(&fx, uid), Some(Some(false)), "{case}");
            let written = fx.run(&mut backend, &inbox());
            assert_eq!(written.saved, 1, "{case}: the late pass writes it");
            assert!(announced(&written).is_empty(), "{case}");
        }

        // An arrival above the archive's top is new mail there and announced
        // by nobody, late or not: only the inbox announces.
        let fx = Fixture::new();
        let mut backend = FakeBackend::default();
        backend.script(
            "INBOX",
            vec![
                Ok(fetch(vec![(101, raw("one"))])),
                Ok(fetch(vec![])),
                Ok(fetch(vec![])),
            ],
        );
        let mut failing = fetch(vec![(56, unparsable())]);
        failing.listed = vec![55, 56];
        let mut filed = fetch(vec![(56, raw("late"))]);
        filed.listed = vec![55, 56];
        backend.script(
            "Archive",
            vec![Ok(fetch(vec![(55, raw("old"))])), Ok(failing), Ok(filed)],
        );
        fx.run(&mut backend, &targets());
        fx.run(&mut backend, &targets());
        let written = fx.run(&mut backend, &targets());
        assert_eq!(fx.rows("archive"), vec![55, 56]);
        assert!(announced(&written).is_empty(), "an archive arrival");
    }

    /// PERSO-335: a failure row a build before `was_arrival` wrote holds no
    /// answer, and keeps none however often the message fails again: the pass
    /// that writes it announces nothing, as every pass did before the column.
    #[test]
    fn a_failure_row_from_before_the_arrival_column_is_not_announced() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let poisoned = || FetchedMessage::raw(102, unparsable(), MessageFlags::default());
        let mut backend = FakeBackend::default();
        backend.script(
            "INBOX",
            vec![
                Ok(fetch(vec![(101, raw("one"))])),
                of_three(vec![poisoned(), message(103, "three")]),
                of_three(vec![poisoned()]),
                of_three(vec![message(102, "late")]),
            ],
        );
        fx.run(&mut backend, &targets);
        fx.run(&mut backend, &targets);
        // The row as the earlier build left it.
        fx.store
            .conn()
            .execute("UPDATE ingest_failures SET was_arrival = NULL", [])
            .unwrap();

        ingest::space_ingest_failures(&fx.store);
        fx.run(&mut backend, &targets);
        assert_eq!(
            ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 102),
            2
        );
        assert_eq!(was_arrival(&fx, 102), Some(None), "still no answer");

        let written = fx.run(&mut backend, &targets);
        assert_eq!(written.saved, 1);
        assert!(announced(&written).is_empty());
    }

    /// PERSO-335: a backend that tells new mail by its date cannot judge a
    /// message whose pass held no `Date:` header, one the server refused or
    /// one that did not parse. Its failure row holds no answer, and once a
    /// newer message has landed beside it, the pass that writes it announces
    /// nothing: the quiet side, since nobody knows what it was.
    #[test]
    fn a_failure_no_date_could_judge_holds_no_answer_and_is_not_announced() {
        let held = "Thu, 7 Aug 2025 10:00:00 +0000";
        let late = "Fri, 8 Aug 2025 10:00:00 +0000";
        let newer = "Sat, 9 Aug 2025 10:00:00 +0000";
        for refused in [false, true] {
            let fx = Fixture::new();
            let failing = if refused {
                FetchedMessage::refused(6, "the server answered NO".to_string())
            } else {
                FetchedMessage::raw(6, unparsable(), MessageFlags::default())
            };
            let newer = FetchedMessage::raw(7, raw_dated("newer", newer), MessageFlags::default());
            let of_three = |messages: Vec<FetchedMessage>| {
                let mut fetch = fetch(Vec::new());
                fetch.messages = messages;
                fetch.listed = vec![5, 6, 7];
                Ok(fetch)
            };
            let mut backend = FakeBackend {
                new_mail: Some(NewMail::NewerThanHeld),
                ..FakeBackend::default()
            };
            backend.script(
                "Inbox",
                vec![
                    Ok(fetch(vec![(5, raw_dated("held", held))])),
                    of_three(vec![failing, newer]),
                    of_three(vec![FetchedMessage::raw(
                        6,
                        raw_dated("late", late),
                        MessageFlags::default(),
                    )]),
                ],
            );

            fx.run(&mut backend, &inbox_only());
            let failed = fx.run(&mut backend, &inbox_only());
            assert_eq!(announced(&failed), vec!["newer"], "refused: {refused}");
            assert_eq!(was_arrival(&fx, 6), Some(None), "refused: {refused}");

            let written = fx.run(&mut backend, &inbox_only());
            assert_eq!(written.saved, 1);
            assert!(announced(&written).is_empty(), "refused: {refused}");
        }
    }

    /// #0115: a UIDVALIDITY reset renumbered the mailbox, so the fingerprint
    /// the marker holds describes UIDs that no longer mean anything.
    #[test]
    fn a_uidvalidity_reset_clears_the_convergence_marker() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        let same = || Ok(fetch(vec![(101, raw("one")), (102, raw("two"))]));
        let mut reset = fetch(vec![(1, raw("one")), (2, raw("two"))]);
        reset.uidvalidity_reset = true;
        reset.state.uid_validity = Some(8);
        backend.script("INBOX", vec![same(), same(), Ok(reset)]);

        fx.run(&mut backend, &targets);
        let repeat = fx.run(&mut backend, &targets);
        assert_eq!(repeat.non_converging, vec!["INBOX".to_string()]);

        let after = fx.run(&mut backend, &targets);
        assert!(after.non_converging.is_empty());
        assert_eq!(
            fx.streak("inbox"),
            None,
            "the marker is dropped with the modseq"
        );
    }

    /// #0115: a pass with nothing new is the fetch converging, which is what
    /// the detector is watching for, so it drops the marker.
    #[test]
    fn a_pass_with_nothing_new_clears_the_convergence_marker() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        let same = || Ok(fetch(vec![(101, raw("one")), (102, raw("two"))]));
        backend.script("INBOX", vec![same(), same(), Ok(fetch(vec![]))]);

        fx.run(&mut backend, &targets);
        assert_eq!(
            fx.run(&mut backend, &targets).non_converging,
            vec!["INBOX".to_string()]
        );

        let quiet = fx.run(&mut backend, &targets);
        assert!(quiet.non_converging.is_empty());
        assert_eq!(fx.streak("inbox"), None);
    }

    /// #0115 review: the give-up (#0074) must not read as a bug. A message the
    /// store rejects every pass is dropped from `unmet` once it has burned
    /// [`ingest::MAX_INGEST_ATTEMPTS`], so from then on every pass looks
    /// complete while still downloading that UID under an unchanging
    /// fingerprint. Without the `gave_up` gate the detector would fire forever
    /// on a state #0074 declares expected.
    #[test]
    fn a_message_the_store_gave_up_on_is_not_a_fetch_that_fails_to_converge() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        let poisoned = || Ok(fetch(vec![(105, unparsable())]));
        let passes = ingest::MAX_INGEST_ATTEMPTS + 2;
        backend.script("INBOX", (0..passes).map(|_| poisoned()).collect());

        for pass in 1..=passes {
            // Passes an hour apart, so each counts (PERSO-333 review).
            ingest::space_ingest_failures(&fx.store);
            let result = fx.run(&mut backend, &targets);
            assert!(
                result.non_converging.is_empty(),
                "pass {pass} downloaded a message it cannot write, which is not a repeat"
            );
            assert_eq!(
                fx.streak("inbox"),
                None,
                "pass {pass} leaves no marker behind"
            );
        }

        assert!(
            ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 105)
                >= ingest::MAX_INGEST_ATTEMPTS,
            "the store did give up, so the silence is the gave-up path and not a retry"
        );
        assert!(
            fx.rows("inbox").is_empty(),
            "and the message still has no row"
        );
    }

    /// The baseline: what the backend hands back is ingested, counted and
    /// cursored, and the next pass's skip list is what the first pass wrote.
    #[test]
    fn the_engine_ingests_what_the_backend_returns_and_advances_the_cursor() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script(
            "INBOX",
            vec![Ok(fetch(vec![(101, raw("one")), (102, raw("two"))]))],
        );
        backend.script("Archive", vec![Ok(fetch(vec![(55, raw("old"))]))]);

        let result = fx.run(&mut backend, &targets);

        assert_eq!(result.saved, 3);
        assert!(
            result.new_inbox_mail.is_empty(),
            "a first pass is backlog, not arrivals"
        );
        assert_eq!(
            result.fresh_observations.len(),
            3,
            "every inserted row feeds the contacts hook"
        );
        assert_eq!(fx.rows("inbox"), vec![101, 102]);
        assert_eq!(fx.rows("archive"), vec![55]);
        // The cursor is the highest UID this pass ingested, and the next pass
        // is handed exactly the UIDs the store now holds.
        let known = ingest::known_uids_with_cursor(&fx.store, "acct", "inbox").unwrap();
        assert_eq!(known.prior_high_water, Some(102));
        assert_eq!(known.uidvalidity, Some(7));

        backend.script("INBOX", vec![Ok(fetch(vec![]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        fx.run(&mut backend, &targets);
        let asked = &backend.seen[2..];
        assert_eq!(
            asked,
            &[
                ("INBOX".to_string(), usize::MAX, 2),
                ("Archive".to_string(), usize::MAX, 1)
            ],
            "pass 2 hands the backend the skip list pass 1 wrote, in target order"
        );
    }

    /// #0074, through the real loop this time: a message the engine downloads
    /// and cannot write pulls the persisted arrival mark under itself, holds
    /// this pass's prune back, and is retried on the next pass, which writes it
    /// exactly once and reopens the gate.
    ///
    /// The pre-#0059 version of this test re-walked `note_ingest_failure`,
    /// `mark_below_unmet` and `record_mailbox_cursor` by hand and could only
    /// claim that the loop called them in that order; here the loop does.
    #[test]
    fn an_unwritable_message_holds_the_mark_down_and_the_retry_writes_it_once() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();

        // Pass 0 seeds the row a later prune will delete, so `pruned` is
        // observable. Pass 1: UID 105 does not parse and cannot be written,
        // UID 104 lands beside it, and UID 90 is offered as vanished to show
        // the write failure holds the prune back too. Pass 2 hands 105 back
        // (it is not in the store, so a real backend re-downloads it) parsable.
        let mut poisoned = fetch(vec![(104, raw("below")), (105, unparsable())]);
        poisoned.vanished = vec![90];
        let mut good = fetch(vec![(105, raw("retried"))]);
        good.vanished = vec![90];
        backend.script(
            "INBOX",
            vec![Ok(fetch(vec![(90, raw("doomed"))])), Ok(poisoned), Ok(good)],
        );

        let seed = fx.run(&mut backend, &targets);
        assert_eq!(seed.saved, 1);

        let result = fx.run(&mut backend, &targets);

        assert_eq!(
            result.saved, 1,
            "the poisoned message does not stop the one beside it"
        );
        assert_eq!(
            fx.rows("inbox"),
            vec![90, 104],
            "and 105 is simply not there"
        );
        assert_eq!(
            fx.cursor_mark("inbox"),
            Some(104),
            "the mark sits below the message that was not written"
        );
        assert_eq!(
            result.pruned, 0,
            "and the same failure suspends this pass's prune"
        );
        assert_eq!(result.prunes_deferred, 1);
        assert_eq!(
            ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 105),
            1
        );

        let result = fx.run(&mut backend, &targets);

        assert_eq!(result.saved, 1);
        assert_eq!(
            fx.cursor_mark("inbox"),
            None,
            "a pass that wrote what it owed reopens the gate"
        );
        assert_eq!(
            ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 105),
            0
        );
        assert_eq!(
            result.pruned, 1,
            "and the reopened gate applies the prune it deferred"
        );
        assert_eq!(
            fx.rows("inbox"),
            vec![104, 105],
            "written once, and the vanished row is gone"
        );
    }

    /// #0113: a body pass that stopped at its deadline is a short pass, and
    /// the engine treats it as one all the way through.
    ///
    /// The three consequences are the whole reason the truncation is safe. The
    /// prune is suspended, because the copy that would justify a deletion may
    /// be exactly the body this pass did not ask for. No modseq is recorded,
    /// because a `CHANGEDSINCE` resuming from it would skip every later flag
    /// change on the messages left behind. And the pass is counted, so the
    /// status line can say the tick was cut rather than reporting it clean.
    ///
    /// The fourth is the point of the ticket: the next pass picks up the
    /// backlog from the same cursor and converges, no full sync required.
    #[test]
    fn a_pass_cut_by_the_body_deadline_defers_the_prune_records_no_modseq_and_resumes() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();

        // Pass 0 seeds the row the prune will want to delete, so `pruned` is
        // observable. Pass 1 is the truncated one: the server lists 90, 91 and
        // 92, the deadline stopped the body fetch after the newest (92), and 91
        // was never asked for. Pass 2 downloads the backlog and completes.
        let mut truncated = fetch(vec![(92, raw("newest"))]);
        truncated.bodies_complete = false;
        truncated.download_incomplete = true;
        truncated.listed = vec![90, 91, 92];
        truncated.vanished = vec![90];
        truncated.highest_modseq = Some(mark(4_000, 90));
        let mut rest = fetch(vec![(91, raw("older"))]);
        rest.listed = vec![91, 92];
        rest.vanished = vec![90];
        rest.highest_modseq = Some(mark(4_100, 91));
        backend.script(
            "INBOX",
            vec![
                Ok(fetch(vec![(90, raw("doomed"))])),
                Ok(truncated),
                Ok(rest),
            ],
        );

        let seed = fx.run(&mut backend, &targets);
        assert_eq!(seed.saved, 1);

        let cut = fx.run(&mut backend, &targets);

        assert_eq!(
            cut.saved, 1,
            "a stopped pass still ingests every body it did collect"
        );
        assert_eq!(cut.bodies_truncated, 1, "and says which mailbox was cut");
        assert_eq!(
            cut.pruned, 0,
            "a pass that skipped a body may not delete a row"
        );
        assert_eq!(cut.prunes_deferred, 1);
        assert_eq!(
            fx.modseq("inbox"),
            None,
            "and vouches for no flag it did not look at"
        );
        assert_eq!(fx.rows("inbox"), vec![90, 92]);

        let done = fx.run(&mut backend, &targets);

        assert_eq!(
            done.saved, 1,
            "the backlog resumes on the next pass, from the same cursor"
        );
        assert_eq!(done.bodies_truncated, 0);
        assert_eq!(
            done.pruned, 1,
            "which reopens the gate and applies the prune it held"
        );
        assert_eq!(fx.rows("inbox"), vec![91, 92]);
        assert_eq!(
            fx.modseq("inbox"),
            Some(mark(4_100, 91)),
            "a complete pass records its resume point"
        );
    }

    /// #0074: the mark may not become a deadlock. A message the store rejects
    /// every pass is given up on after [`ingest::MAX_INGEST_ATTEMPTS`], and the
    /// pass after that stops reporting itself short, which is what stops one
    /// unwritable message from suspending the prune for the account for good.
    #[test]
    fn a_permanently_unwritable_message_stops_holding_the_prune_after_three_passes() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        let poisoned = || {
            let mut f = fetch(vec![(105, unparsable())]);
            f.vanished = vec![90];
            Ok(f)
        };
        backend.script(
            "INBOX",
            vec![poisoned(), poisoned(), poisoned(), poisoned()],
        );

        for pass in 1..ingest::MAX_INGEST_ATTEMPTS {
            // Passes an hour apart, so each counts (PERSO-333 review).
            ingest::space_ingest_failures(&fx.store);
            let result = fx.run(&mut backend, &targets);
            assert_eq!(
                fx.cursor_mark("inbox"),
                Some(104),
                "pass {pass} still owes the message"
            );
            assert_eq!(result.pruned, 0, "pass {pass} keeps the prune suspended");
        }

        // The last attempt is the give-up: the UID drops out of `unmet`, so it
        // neither lowers the mark nor reports the pass short from here on.
        ingest::space_ingest_failures(&fx.store);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(
            fx.cursor_mark("inbox"),
            None,
            "a given-up UID leaves no mark behind"
        );
        assert_eq!(
            result.prunes_deferred, 0,
            "and no longer reports the pass short"
        );
        assert_eq!(
            ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 105),
            3
        );
    }

    /// PERSO-334 review: a failure row whose UID the server still lists stays,
    /// and one whose UID has slid below a `status-only` folder's window goes:
    /// no pass asks for it again there, by that folder's policy, so the sync
    /// status may not say mp will.
    #[test]
    fn a_failure_row_below_a_status_only_window_is_forgotten() {
        for (window, kept) in [(None, 1), (Some(1), 0)] {
            let fx = Fixture::new();
            let targets = vec![SyncTarget {
                window,
                ..SyncTarget::new(MailboxRole::Inbox, "INBOX")
            }];
            let mut backend = FakeBackend::default();
            let mut later = fetch(vec![(106, raw("six"))]);
            later.listed = vec![105, 106];
            backend.script(
                "INBOX",
                vec![Ok(fetch(vec![(105, unparsable())])), Ok(later)],
            );
            fx.run(&mut backend, &targets);
            assert_eq!(
                ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 105),
                1
            );
            fx.run(&mut backend, &targets);
            assert_eq!(
                ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 105),
                kept,
                "window {window:?}"
            );
        }
    }

    /// #0074 review, through the loop: a UIDVALIDITY reset clears the mailbox's
    /// failure counts, because they are keyed by UID and the server has just
    /// renumbered them. The message that lands on the recycled UID gets its
    /// full three attempts rather than inheriting a give-up.
    #[test]
    fn a_uidvalidity_reset_clears_the_mailboxs_failure_counts() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        let poisoned = || Ok(fetch(vec![(105, unparsable())]));
        let mut after_reset = fetch(vec![(105, unparsable())]);
        after_reset.uidvalidity_reset = true;
        backend.script(
            "INBOX",
            vec![poisoned(), poisoned(), Ok(after_reset), poisoned()],
        );

        fx.run(&mut backend, &targets);
        // Passes an hour apart, so each counts (PERSO-333 review).
        ingest::space_ingest_failures(&fx.store);
        fx.run(&mut backend, &targets);
        assert_eq!(
            ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 105),
            2
        );

        let result = fx.run(&mut backend, &targets);
        assert_eq!(result.uidvalidity_resets, 1);
        assert_eq!(
            ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 105),
            1,
            "the reset wiped the count and this pass's own failure is the first again"
        );
        ingest::space_ingest_failures(&fx.store);
        fx.run(&mut backend, &targets);
        assert_eq!(
            ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 105),
            2
        );
        assert_eq!(
            fx.cursor_mark("inbox"),
            Some(104),
            "still retrying, so still owed"
        );
    }

    /// #0072/#0055: prunes run after *every* target is ingested, so a message
    /// archived in another client has its archive row before its inbox row
    /// goes, and never spends a window with no row anywhere.
    #[test]
    fn a_message_moved_between_mailboxes_is_ingested_before_its_old_row_is_pruned() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![(101, raw("moved"))]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        fx.run(&mut backend, &targets);
        assert_eq!(fx.rows("inbox"), vec![101]);

        // Now the server says: gone from INBOX, present in Archive.
        let mut gone = fetch(vec![]);
        gone.vanished = vec![101];
        backend.script("INBOX", vec![Ok(gone)]);
        backend.script("Archive", vec![Ok(fetch(vec![(7, raw("moved"))]))]);
        let result = fx.run(&mut backend, &targets);

        assert_eq!(result.pruned, 1);
        assert!(fx.rows("inbox").is_empty(), "the inbox row goes");
        assert_eq!(
            fx.rows("archive"),
            vec![7],
            "and the archive row is already there"
        );
    }

    /// The coverage gate is account-wide: one target that came back short
    /// suspends every target's prune, because the argument that lets an inbox
    /// row go is that another target ingested the copy it moved to.
    #[test]
    fn a_short_target_defers_every_targets_prune() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![(101, raw("one"))]))]);
        backend.script("Archive", vec![Ok(fetch(vec![(55, raw("two"))]))]);
        fx.run(&mut backend, &targets);

        let mut inbox_gone = fetch(vec![]);
        inbox_gone.vanished = vec![101];
        backend.script("INBOX", vec![Ok(inbox_gone)]);
        // The archive fetch failed outright, which is the strongest partial
        // pass: the engine keeps going and prunes nothing.
        backend.script("Archive", vec![Err(anyhow::anyhow!("connection reset"))]);
        let result = fx.run(&mut backend, &targets);

        assert_eq!(result.pruned, 0);
        assert_eq!(result.prunes_deferred, 1);
        assert_eq!(
            fx.rows("inbox"),
            vec![101],
            "the row stays until a pass sees everything"
        );
        assert_eq!(
            fx.rows("archive"),
            vec![55],
            "and the failed target is left untouched"
        );
    }

    /// A login the server refused is not one mailbox's failure but the pass's
    /// (PERSO-296): the pass ends at it with its error, rather than logging it
    /// per mailbox and recording a pass that moved nothing as `ok`, and no
    /// later target is ingested.
    #[test]
    fn a_refused_login_ends_the_pass_as_its_error() {
        use crate::login_gate::{login_rejected, LoginRejected};

        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script(
            "INBOX",
            vec![Err(LoginRejected::new(
                mp_protocol::account::RejectedLogin::Imap,
                "no response: LOGIN failed.".into(),
            )
            .into())],
        );
        backend.script("Archive", vec![Ok(fetch(vec![(55, raw("two"))]))]);
        let run = SyncRun {
            store: &fx.store,
            blobs: &fx.blobs,
            account: "acct",
            targets: &targets,
            limit: usize::MAX,
            dry_run: false,
            stop: None,
            observations: &ObservationSink::default(),
        };
        let mut span = TimingSpan::new("test");
        let err = match futures::executor::block_on(run_sync(&mut backend, &run, &mut span)) {
            Ok(result) => panic!("a refused login is the pass's error, not {result:?}"),
            Err(e) => e,
        };
        assert!(login_rejected(&err).is_some(), "{err:#}");
        assert!(
            fx.rows("archive").is_empty(),
            "the pass stopped at the refusal"
        );
    }

    /// A `status-only` folder's tail window leaves the folder's history on
    /// the server by policy (#0141), so its short download does not suspend
    /// the account's prune: the message another client moved into Junk lands
    /// there in the same pass that prunes its inbox row, and the row is never
    /// missing. A short download of a full target still gates everything.
    #[test]
    fn a_windowed_targets_short_download_does_not_defer_the_prune() {
        let fx = Fixture::new();
        let junk = SyncTarget {
            window: Some(crate::catalogue::STATUS_ONLY_WINDOW),
            ..SyncTarget::new(MailboxRole::Other("Junk Email".into()), "Junk Email")
        };
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX"), junk];
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![(101, raw("spam"))]))]);
        backend.script("Junk Email", vec![Ok(fetch(vec![]))]);
        fx.run(&mut backend, &targets);

        let mut gone = fetch(vec![]);
        gone.vanished = vec![101];
        backend.script("INBOX", vec![Ok(gone)]);
        // The newest message in Junk is the one moved there; older ones the
        // window does not reach are what makes the download short.
        let mut tail = fetch(vec![(9, raw("spam"))]);
        tail.download_incomplete = true;
        backend.script("Junk Email", vec![Ok(tail)]);
        let result = fx.run(&mut backend, &targets);

        assert_eq!(result.prunes_deferred, 0);
        assert_eq!(result.pruned, 1);
        assert!(fx.rows("inbox").is_empty());
        assert_eq!(
            fx.rows("Junk Email"),
            vec![9],
            "the moved message kept a row"
        );
        assert_eq!(targets[1].limit(100), crate::catalogue::STATUS_ONLY_WINDOW);
        assert_eq!(targets[0].limit(100), 100);
    }

    /// `dry_run` counts and writes nothing: no rows, no cursor, no prune.
    #[test]
    fn a_dry_run_touches_neither_the_store_nor_the_blobs() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        let mut f = fetch(vec![(101, raw("one")), (102, raw("two"))]);
        f.vanished = vec![90];
        backend.script("INBOX", vec![Ok(f)]);

        let result = fx.run_with(&mut backend, &targets, 50, true);

        assert_eq!(
            result.saved, 2,
            "it still reports what it would have ingested"
        );
        assert!(fx.rows("inbox").is_empty());
        assert_eq!(result.pruned, 0);
        assert!(
            result.fresh_observations.is_empty(),
            "and feeds the contacts hook nothing"
        );
        assert_eq!(
            backend.seen[0].1, 50,
            "the limit reaches the transport verbatim"
        );
    }

    /// Flags are the second status axis (#TKT-0051) and arrive only on rows the
    /// store already holds, via `known_flags`.
    #[test]
    fn known_flags_from_the_backend_are_applied_to_rows_the_store_already_holds() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![(101, raw("one"))]))]);
        fx.run(&mut backend, &targets);

        let mut flagged = fetch(vec![]);
        flagged.known_flags = vec![(
            101,
            MessageFlags {
                seen: true,
                answered: true,
                ..Default::default()
            },
        )];
        flagged.skipped = 1;
        backend.script("INBOX", vec![Ok(flagged)]);
        let result = fx.run(&mut backend, &targets);

        assert_eq!(result.flags_updated, 1);
        assert_eq!(result.skipped, 1);
        let flags: String = fx
            .store
            .conn()
            .query_row(
                "SELECT flags FROM messages WHERE account = 'acct' AND mailbox = 'inbox' AND uid = 101",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(flags.contains("\\Seen") && flags.contains("\\Answered"));
    }

    /// The listed rows a pass changed, as `(mailbox, uid, change)`.
    fn listed_changes(fx: &Fixture, result: &SyncResult) -> Vec<(String, i64, ListedChange)> {
        let changes = result.fresh_observations.take_listed();
        assert!(changes.resets.is_empty(), "{changes:?}");
        changes
            .rows
            .into_iter()
            .map(|listed| {
                let uid: i64 = fx
                    .store
                    .conn()
                    .query_row(
                        "SELECT COALESCE((SELECT uid FROM messages WHERE id = ?1), -1)",
                        [listed.id],
                        |row| row.get(0),
                    )
                    .unwrap();
                (listed.mailbox, uid, listed.change)
            })
            .collect()
    }

    /// D3e: every row a pass inserts, every row whose flags it rewrites and
    /// every row it prunes is recorded once it committed, in commit order and
    /// under the store key of its mailbox, for the pass's `list.patch`.
    #[test]
    fn a_pass_records_the_rows_it_inserts_reflags_and_prunes() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script(
            "INBOX",
            vec![Ok(fetch(vec![(101, raw("one")), (102, raw("two"))]))],
        );
        backend.script("Archive", vec![Ok(fetch(vec![(55, raw("old"))]))]);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(
            listed_changes(&fx, &result),
            vec![
                ("inbox".to_string(), 101, ListedChange::Inserted),
                ("inbox".to_string(), 102, ListedChange::Inserted),
                ("archive".to_string(), 55, ListedChange::Inserted),
            ]
        );

        let ord_of_102: [i64; 2] = fx
            .store
            .conn()
            .query_row(
                "SELECT date_sort, id FROM messages WHERE mailbox = 'inbox' AND uid = 102",
                [],
                |row| Ok([row.get(0)?, row.get(1)?]),
            )
            .unwrap();
        let mut second = fetch(vec![]);
        second.known_flags = vec![(
            101,
            MessageFlags {
                seen: true,
                ..Default::default()
            },
        )];
        second.vanished = vec![102];
        backend.script("INBOX", vec![Ok(second)]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);
        let changes = result.fresh_observations.take_listed();
        let summary: Vec<(&str, ListedChange)> = changes
            .rows
            .iter()
            .map(|listed| (listed.mailbox.as_str(), listed.change))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("inbox", ListedChange::Updated),
                ("inbox", ListedChange::Removed { ord: ord_of_102 }),
            ],
            "{changes:?}"
        );
        assert_eq!(changes.rows[1].id, ord_of_102[1]);
        assert!(changes.resets.is_empty());

        // A pass that changes nothing records nothing.
        backend.script("INBOX", vec![Ok(fetch(vec![]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);
        assert!(result.fresh_observations.take_listed().is_empty());
    }

    /// D3i: a pass whose listing predates a row another pass of the same
    /// mailbox wrote (the push ingest of a message delivered to INBOX, then
    /// the guarded pass) fetches that row again; rewritten unchanged, it is
    /// not recorded, so the message is published once. A refetch that does
    /// change what the list shows is recorded as an update.
    #[test]
    fn a_pass_that_fetches_a_stored_row_again_unchanged_records_nothing() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![(101, raw("one"))]))]);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(
            listed_changes(&fx, &result),
            vec![("inbox".to_string(), 101, ListedChange::Inserted)]
        );

        backend.script("INBOX", vec![Ok(fetch(vec![(101, raw("one"))]))]);
        let result = fx.run(&mut backend, &targets);
        let changes = result.fresh_observations.take_listed();
        assert!(changes.is_empty(), "{changes:?}");

        let mut read = fetch(vec![]);
        read.messages = vec![FetchedMessage::raw(
            101,
            raw("one"),
            MessageFlags {
                seen: true,
                ..Default::default()
            },
        )];
        read.listed = vec![101];
        backend.script("INBOX", vec![Ok(read)]);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(
            listed_changes(&fx, &result),
            vec![("inbox".to_string(), 101, ListedChange::Updated)]
        );
    }

    /// D3i: a refetch that rewrites a stored row in place records an update
    /// when the only listed column it changes is the subject, or the
    /// paperclip: each is a term of what the list shows of the row.
    #[test]
    fn a_pass_that_refetches_a_stored_row_with_another_listed_column_records_an_update() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![(101, raw("one"))]))]);
        fx.run(&mut backend, &targets);

        let retitled = String::from_utf8(raw("one"))
            .unwrap()
            .replace("Subject: one\r\n", "Subject: one, corrected\r\n");
        backend.script(
            "INBOX",
            vec![Ok(fetch(vec![(101, retitled.clone().into_bytes())]))],
        );
        let result = fx.run(&mut backend, &targets);
        assert_eq!(
            listed_changes(&fx, &result),
            vec![("inbox".to_string(), 101, ListedChange::Updated)],
            "a new subject"
        );

        let attached = retitled.replace(
            "\r\n\r\none body\r\n",
            "\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\none body\r\n\
             --b\r\nContent-Type: application/pdf\r\n\
             Content-Disposition: attachment; filename=\"a.pdf\"\r\n\r\n%PDF-1.4\r\n--b--\r\n",
        );
        backend.script("INBOX", vec![Ok(fetch(vec![(101, attached.into_bytes())]))]);
        let result = fx.run(&mut backend, &targets);
        let has_attachments: bool = fx
            .store
            .conn()
            .query_row(
                "SELECT has_attachments FROM messages WHERE uid = 101",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(has_attachments, "the refetch lands the paperclip");
        assert_eq!(
            listed_changes(&fx, &result),
            vec![("inbox".to_string(), 101, ListedChange::Updated)],
            "a new paperclip"
        );
    }

    /// D3i: a UID that comes back holding another message unbinds the row
    /// that held it (row 14b of the D3e table), whose list key changes with
    /// its UID: the pass records that row as an update beside the insert of
    /// the newcomer.
    #[test]
    fn a_pass_records_the_row_a_reused_uid_unbinds() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![(101, raw("one"))]))]);
        fx.run(&mut backend, &targets);
        let one: i64 = fx
            .store
            .conn()
            .query_row(
                "SELECT id FROM messages WHERE message_id = '<one@example.com>'",
                [],
                |row| row.get(0),
            )
            .unwrap();

        backend.script("INBOX", vec![Ok(fetch(vec![(101, raw("two"))]))]);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(
            listed_changes(&fx, &result),
            vec![
                ("inbox".to_string(), -one, ListedChange::Updated),
                ("inbox".to_string(), 101, ListedChange::Inserted),
            ]
        );
    }

    /// D3e: a UIDVALIDITY reset that unbinds rows it does not name records a
    /// `reset` of the mailbox, and its rebinds as updates.
    #[test]
    fn a_uidvalidity_reset_records_the_rebinds_and_a_reset_of_its_mailbox() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Sent, "Sent Items")];
        let mut backend = FakeBackend::default();
        // The new numbering lists 6542 without this pass fetching it: `b`'s
        // claim on it is unverified, so its row is unbound.
        let mut renumbered = fetch(vec![(11, raw("a"))]);
        renumbered.listed = vec![11, 6542];
        renumbered.uidvalidity_reset = true;
        renumbered.state.uid_validity = Some(8);
        backend.script(
            "Sent Items",
            vec![
                Ok(fetch(vec![(6540, raw("a")), (6542, raw("b"))])),
                Ok(renumbered),
            ],
        );
        fx.run(&mut backend, &targets);
        let result = fx.run_with(&mut backend, &targets, 1, false);
        let changes = result.fresh_observations.take_listed();
        assert_eq!(changes.resets, vec!["sent".to_string()], "{changes:?}");
        assert!(
            changes
                .rows
                .iter()
                .all(|listed| listed.mailbox == "sent" && listed.change == ListedChange::Updated),
            "{changes:?}"
        );
    }

    /// D3e: a pass that changes more rows of one mailbox than a patch carries
    /// records that mailbox as a `reset` and none of its rows, so a first
    /// sync of a large mailbox holds a bounded record; a mailbox under the
    /// limit keeps its rows.
    #[test]
    fn a_pass_past_the_patch_limit_records_a_reset_of_that_mailbox_only() {
        use mp_protocol::listing::LIST_PATCH_MAX_OPS;
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        let bulk: Vec<(i64, Vec<u8>)> = (1..=LIST_PATCH_MAX_OPS as i64 + 5)
            .map(|uid| (uid, raw(&format!("bulk{uid}"))))
            .collect();
        backend.script("INBOX", vec![Ok(fetch(bulk))]);
        backend.script(
            "Archive",
            vec![Ok(fetch(vec![(55, raw("old")), (56, raw("older"))]))],
        );
        let result = fx.run(&mut backend, &targets);
        assert_eq!(result.saved, LIST_PATCH_MAX_OPS + 7);
        let changes = result.fresh_observations.take_listed();
        assert_eq!(changes.resets, vec!["inbox".to_string()]);
        let rows: Vec<(&str, ListedChange)> = changes
            .rows
            .iter()
            .map(|listed| (listed.mailbox.as_str(), listed.change))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("archive", ListedChange::Inserted),
                ("archive", ListedChange::Inserted),
            ]
        );
    }

    /// D3e: the repairs a pass runs on stored rows, the inline marks of
    /// PERSO-165 (the attachment flag) and the addresses of PERSO-261, record
    /// each row they rewrote as an update.
    #[test]
    fn a_pass_records_the_rows_its_repairs_rewrite() {
        use crate::store::schema::{clear_meta, META_ADDRESSES_REWRITTEN_BELOW};
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        let attached = b"From: a@example.com\r\nTo: b@example.com\r\nSubject: att\r\n\
            Message-ID: <att@example.com>\r\nDate: Thu, 7 Aug 2025 10:00:00 +0000\r\n\
            MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
            --b\r\nContent-Type: text/plain\r\n\r\nbody\r\n\
            --b\r\nContent-Type: application/pdf\r\n\
            Content-Disposition: attachment; filename=\"a.pdf\"\r\n\
            Content-Transfer-Encoding: base64\r\n\r\nJVBERi0=\r\n--b--\r\n"
            .to_vec();
        let encoded = b"From: =?utf-8?q?=28?= <x@blocked.example> (=?utf-8?q?=29?=)\r\n\
            To: b@example.com\r\nSubject: enc\r\nMessage-ID: <enc@example.com>\r\n\
            Date: Thu, 7 Aug 2025 10:00:00 +0000\r\n\r\nbody\r\n"
            .to_vec();
        backend.script("INBOX", vec![Ok(fetch(vec![(1, attached), (2, encoded)]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(listed_changes(&fx, &result).len(), 2);

        // As an older build left them: no inline mark, the From decoded.
        let conn = fx.store.conn();
        conn.execute(
            "UPDATE message_blobs SET is_inline = NULL WHERE kind = 'attachment'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE messages SET from_ = '( <x@blocked.example> ())' WHERE uid = 2",
            [],
        )
        .unwrap();
        clear_meta(conn, META_ADDRESSES_REWRITTEN_BELOW).unwrap();
        let script = |backend: &mut FakeBackend| {
            backend.script("INBOX", vec![Ok(fetch(vec![]))]);
            backend.script("Archive", vec![Ok(fetch(vec![]))]);
        };
        script(&mut backend);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(
            listed_changes(&fx, &result),
            vec![
                ("inbox".to_string(), 1, ListedChange::Updated),
                ("inbox".to_string(), 2, ListedChange::Updated),
            ]
        );

        // Repaired, the rows owe nothing more.
        script(&mut backend);
        let result = fx.run(&mut backend, &targets);
        assert!(result.fresh_observations.take_listed().is_empty());
    }

    /// The conversations of `mailboxes` as `message.list_conversations`
    /// lists them for the fixture's account.
    fn fresh_conversations(
        fx: &Fixture,
        mailboxes: &[&str],
    ) -> crate::daemon::list_patch::tests::Held {
        let marks = crate::daemon::notes::NoteMarks::load(&fx._tmp.path().join("notes"));
        mailboxes
            .iter()
            .map(|mb| {
                let rows = crate::daemon::methods::message::listed_conversation_rows(
                    &fx.store, "acct", mb, &marks,
                );
                (mb.to_string(), rows)
            })
            .collect()
    }

    /// D3h: a pass whose parent gathers a reply the store already holds
    /// records the gathered reply as rethreaded, so a held conversation list
    /// with the pass's `conversation.patch` applied drops the reply's old
    /// conversation and equals a fresh listing, in every mailbox.
    #[test]
    fn a_pass_whose_parent_gathers_a_stored_reply_patches_every_conversation_list() {
        use crate::daemon::list_patch::{
            listed_jobs, read_conversations, tests::apply_conversations,
        };
        let fx = Fixture::new();
        let targets = targets();
        let mailboxes = ["inbox", "archive"];
        let reply = "From: c@example.com\r\nTo: a@example.com\r\nSubject: Re: root\r\n\
             Message-ID: <reply@example.com>\r\nIn-Reply-To: <root@example.com>\r\n\
             References: <root@example.com>\r\nDate: Fri, 8 Aug 2025 10:00:00 +0000\r\n\r\n\
             reply body\r\n"
            .to_string();
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![]))]);
        backend.script(
            "Archive",
            vec![Ok(fetch(vec![
                (55, raw("other")),
                (56, reply.into_bytes()),
            ]))],
        );
        fx.run(&mut backend, &targets);
        let mut held = fresh_conversations(&fx, &mailboxes);

        backend.script("INBOX", vec![Ok(fetch(vec![(101, raw("root"))]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);
        let changes = result.fresh_observations.take_listed();
        let gathered = changes
            .rows
            .iter()
            .any(|c| c.mailbox == "archive" && c.change == super::super::ListedChange::Rethreaded);
        let jobs = listed_jobs(
            fx._tmp.path().join("store.sqlite3"),
            fx._tmp.path().join("notes"),
            "acct",
            changes,
        );
        let patches = read_conversations(&fx.store, &jobs).unwrap();
        assert_eq!(apply_conversations(&mut held, patches), 0);
        assert_eq!(held, fresh_conversations(&fx, &mailboxes));
        assert_eq!(held["inbox"][0].count, 2, "{held:#?}");
        assert!(gathered, "the stored reply is recorded as rethreaded");
    }

    /// D3h: a pruned row is recorded with its conversation, so the pass's
    /// `conversation.patch` sets or removes that conversation alone and
    /// resets no mailbox.
    #[test]
    fn a_pass_that_prunes_patches_the_pruned_conversation_without_a_reset() {
        use crate::daemon::list_patch::{
            listed_jobs, read_conversations, tests::apply_conversations,
        };
        let fx = Fixture::new();
        let targets = targets();
        let mailboxes = ["inbox", "archive"];
        let reply = "From: c@example.com\r\nTo: a@example.com\r\nSubject: Re: root\r\n\
             Message-ID: <reply@example.com>\r\nIn-Reply-To: <root@example.com>\r\n\
             References: <root@example.com>\r\nDate: Fri, 8 Aug 2025 10:00:00 +0000\r\n\r\n\
             reply body\r\n"
            .to_string();
        let mut backend = FakeBackend::default();
        backend.script(
            "INBOX",
            vec![Ok(fetch(vec![
                (101, raw("root")),
                (102, reply.into_bytes()),
                (103, raw("lone")),
            ]))],
        );
        backend.script("Archive", vec![Ok(fetch(vec![(55, raw("other"))]))]);
        fx.run(&mut backend, &targets);
        let mut held = fresh_conversations(&fx, &mailboxes);

        let mut pruning = fetch(vec![]);
        pruning.vanished = vec![102, 103];
        backend.script("INBOX", vec![Ok(pruning)]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(result.pruned, 2);
        let jobs = listed_jobs(
            fx._tmp.path().join("store.sqlite3"),
            fx._tmp.path().join("notes"),
            "acct",
            result.fresh_observations.take_listed(),
        );
        let patches = read_conversations(&fx.store, &jobs).unwrap();
        assert_eq!(apply_conversations(&mut held, patches), 0, "no reset");
        assert_eq!(held, fresh_conversations(&fx, &mailboxes));
        assert_eq!(held["inbox"].len(), 1, "{held:#?}");
    }

    /// #0041, end to end through the engine: the CONDSTORE resume point
    /// survives the passes that know nothing about it, and dies with a
    /// UIDVALIDITY reset.
    ///
    /// This is the loop's half of the carry-forward hazard. The engine writes
    /// whatever the fetch reported, `None` included, and `None` has to mean
    /// "nothing to say" rather than "clear it": a pass that cannot vouch for a
    /// mark (`mp sync -n 0`, a server without CONDSTORE) reports `None`, so the
    /// unconditional write would have erased the resume point on the very next
    /// pass and the delta would have flapped in and out of use forever,
    /// silently.
    ///
    /// The mark is one claim, the modseq and its lowest UID (PERSO-202): a
    /// capped pass replaces both, and a pass with nothing to say keeps both.
    #[test]
    fn a_condstore_modseq_survives_the_passes_that_cannot_vouch_for_one() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();

        // Pass 1 is a full pass over a CONDSTORE server: it records a mark
        // over the whole mailbox.
        let mut condstore = fetch(vec![(101, raw("one"))]);
        condstore.highest_modseq = Some(mark(90_060_115_205_545_359, 1));
        // Pass 2 is a capped pass whose window started at 102 and whose
        // delta did not reach below it: its mark covers from 102.
        let mut capped = fetch(vec![(102, raw("two"))]);
        capped.highest_modseq = Some(mark(90_060_115_205_545_400, 102));
        // Pass 3 has nothing to say about the modseq at all.
        let quiet = fetch(vec![(103, raw("three"))]);
        // Pass 4 is the renumbering.
        let mut renumbered = fetch(vec![(1, raw("four"))]);
        renumbered.uidvalidity_reset = true;
        backend.script(
            "INBOX",
            vec![Ok(condstore), Ok(capped), Ok(quiet), Ok(renumbered)],
        );

        fx.run(&mut backend, &targets);
        assert_eq!(
            fx.modseq("inbox"),
            Some(mark(90_060_115_205_545_359, 1)),
            "the CONDSTORE pass records its resume point"
        );

        fx.run(&mut backend, &targets);
        assert_eq!(
            fx.modseq("inbox"),
            Some(mark(90_060_115_205_545_400, 102)),
            "a capped pass replaces the modseq and its lower bound together"
        );

        fx.run(&mut backend, &targets);
        assert_eq!(
            fx.modseq("inbox"),
            Some(mark(90_060_115_205_545_400, 102)),
            "and a pass with nothing to say about it must not erase either"
        );
        // ...and the next fetch is handed it back as its resume point.
        let known = ingest::known_uids_with_cursor(&fx.store, "acct", "inbox").unwrap();
        assert_eq!(
            known.highest_modseq,
            Some(mark(90_060_115_205_545_400, 102))
        );

        fx.run(&mut backend, &targets);
        assert_eq!(
            fx.modseq("inbox"),
            None,
            "a UIDVALIDITY reset is the one thing that clears it: the modseq \
             described a mailbox that no longer exists"
        );
        assert!(
            ingest::known_uids_with_cursor(&fx.store, "acct", "inbox")
                .unwrap()
                .highest_modseq
                .is_none(),
            "so the next pass does the full window rather than a delta"
        );
    }

    /// A flag change the server reported once and the store failed to write
    /// is asked about again (PERSO-202 review).
    ///
    /// The mark is the resume point of every quick sync, and a pass that
    /// recorded its own modseq after a failed flag write would tell the next
    /// one to ask `CHANGEDSINCE` a sequence above the change it dropped: the
    /// server never reports it again and the store keeps the old flag for
    /// good, which is #0004. So the pass keeps the old mark, as a pass whose
    /// bodies were cut short does.
    #[test]
    fn a_pass_whose_flag_write_fails_keeps_the_old_mark_and_the_next_asks_again() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Inbox, "INBOX")];
        let mut backend = FakeBackend::default();
        let seen = MessageFlags {
            seen: true,
            ..Default::default()
        };

        let mut first = fetch(vec![(40, raw("forty"))]);
        first.highest_modseq = Some(mark(100, 1));
        // Another client marks UID 40 read, and the delta from 100 reports it.
        let delta = |modseq| {
            let mut f = fetch(vec![]);
            f.listed = vec![40];
            f.known_flags = vec![(40, seen)];
            f.highest_modseq = Some(mark(modseq, 1));
            f
        };
        let (dropped, again) = (delta(150), delta(160));
        backend.script("INBOX", vec![Ok(first), Ok(dropped), Ok(again)]);

        fx.run(&mut backend, &targets);
        assert_eq!(fx.modseq("inbox"), Some(mark(100, 1)));

        // The store refuses the flag write of UID 40 for one pass.
        fx.store
            .conn()
            .execute_batch(
                "CREATE TEMP TRIGGER refuse_flags BEFORE UPDATE OF flags ON messages
                 WHEN NEW.uid = 40 BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END;",
            )
            .unwrap();
        fx.run(&mut backend, &targets);
        let flags = |fx: &Fixture| -> String {
            fx.store
                .conn()
                .query_row(
                    "SELECT IFNULL(flags, '') FROM messages
                     WHERE account = 'acct' AND mailbox = 'inbox' AND uid = 40",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        assert!(!flags(&fx).contains("\\Seen"), "the write did fail");
        assert_eq!(
            fx.modseq("inbox"),
            Some(mark(100, 1)),
            "a pass that dropped a flag change keeps the mark below it"
        );

        fx.store
            .conn()
            .execute_batch("DROP TRIGGER refuse_flags;")
            .unwrap();
        fx.run(&mut backend, &targets);
        assert_eq!(
            backend.marks_asked[2],
            Some(mark(100, 1)),
            "the next pass asks CHANGEDSINCE the old modseq again"
        );
        assert!(flags(&fx).contains("\\Seen"), "and applies the change");
        assert_eq!(fx.modseq("inbox"), Some(mark(160, 1)));
    }

    // -----------------------------------------------------------------------
    // The rebind gate (#0112)
    // -----------------------------------------------------------------------

    /// The reported loop, through the real engine. The server lists three UIDs
    /// carrying one `Message-ID`, which is three messages in that mailbox and
    /// owes three rows. Collapsing them onto one row is what kept the other two
    /// out of the skip list, so every pass reported them new, downloaded them
    /// in full and rebound the row back, forever.
    ///
    /// The second pass is the regression assertion: the skip list the engine
    /// hands the transport holds all three UIDs, which under the bug held one.
    #[test]
    fn n_listed_copies_of_one_message_id_get_n_rows_and_the_next_pass_skips_them_all() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Sent, "Sent Items")];
        let mut backend = FakeBackend::default();
        let copy = || raw("dup");
        backend.script(
            "Sent Items",
            vec![
                Ok(fetch(vec![(6540, copy()), (6542, copy()), (6543, copy())])),
                Ok({
                    // Pass 2: the server lists the same three UIDs and the
                    // store holds them all, so nothing is new.
                    let mut f = fetch(vec![]);
                    f.listed = vec![6540, 6542, 6543];
                    f.skipped = 3;
                    f
                }),
            ],
        );

        let first = fx.run(&mut backend, &targets);

        assert_eq!(first.saved, 3, "three listed copies, three rows");
        assert_eq!(first.uid_rebound, 0, "a listed UID is not a renumbering");
        assert_eq!(fx.rows("sent"), vec![6540, 6542, 6543]);

        let second = fx.run(&mut backend, &targets);

        assert_eq!(
            second.saved, 0,
            "an unchanged mailbox has nothing new on the next pass"
        );
        assert_eq!(second.uid_rebound, 0);
        assert_eq!(
            fx.rows("sent"),
            vec![6540, 6542, 6543],
            "and no row's uid moved"
        );
        assert_eq!(
            backend.seen[1].2, 3,
            "the skip list pass 2 is handed holds every copy the server lists"
        );
    }

    /// Finding A, through the engine: two rows parked on the `-id` move
    /// sentinel with one `Message-ID`. The destination pass must rebind both,
    /// not rebind the first and strand the second on a negative UID that
    /// nothing prunes and nothing rebinds again.
    #[test]
    fn both_rows_on_the_move_sentinel_are_rebound_when_the_destination_syncs() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        let copy = || raw("dup");
        backend.script("INBOX", vec![Ok(fetch(vec![(101, copy()), (102, copy())]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        fx.run(&mut backend, &targets);
        assert_eq!(fx.rows("inbox"), vec![101, 102]);

        // The user archives both copies. Each row parks on `uid = -id`.
        let ids: Vec<i64> = {
            let conn = fx.store.conn();
            let mut stmt = conn
                .prepare("SELECT id FROM messages WHERE mailbox = 'inbox' ORDER BY id")
                .unwrap();
            let out = stmt
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(|r| r.unwrap())
                .collect();
            out
        };
        for id in &ids {
            crate::store::write::move_row(&fx.store, *id, "archive").unwrap();
        }
        assert_eq!(
            fx.rows("archive"),
            vec![-ids[1], -ids[0]],
            "both wait on the sentinel"
        );

        // The server acknowledges: gone from INBOX, two copies in Archive.
        let mut gone = fetch(vec![]);
        gone.vanished = vec![101, 102];
        backend.script("INBOX", vec![Ok(gone)]);
        backend.script("Archive", vec![Ok(fetch(vec![(7, copy()), (8, copy())]))]);
        let result = fx.run(&mut backend, &targets);

        assert_eq!(
            result.uid_rebound, 2,
            "both sentinel rows follow their message"
        );
        assert_eq!(
            result.saved, 0,
            "and neither copy is invented as a third row"
        );
        assert!(
            result.fresh_observations.is_empty(),
            "a row that followed its message is no new sighting: the contacts \
             index counted it when it was inserted, as a rebuild counts it once \
             (PERSO-234)"
        );
        assert_eq!(fx.rows("archive"), vec![7, 8]);
        assert_eq!(
            fx.store
                .conn()
                .query_row("SELECT COUNT(*) FROM messages WHERE uid < 0", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0,
            "no row is stranded on a negative UID"
        );
    }

    /// The degradation, stated explicitly (#0112, review finding E and G). A
    /// backend that cannot list, and a pass whose enumeration came back short,
    /// both hand the engine a listing it may not decline a rebind with, so the
    /// rebind is taken unconditionally as it always was. Every other test here
    /// derives `listed` from the UIDs it scripts precisely so it does *not*
    /// come down this path.
    #[test]
    fn an_empty_listing_falls_back_to_the_unconditional_rebind() {
        for short_enumeration in [false, true] {
            let fx = Fixture::new();
            let targets = vec![SyncTarget::new(MailboxRole::Sent, "Sent Items")];
            let mut backend = FakeBackend::default();
            let blind = |uid: i64| {
                let mut f = fetch(vec![(uid, raw("dup"))]);
                if short_enumeration {
                    // The server listed fewer UIDs than it announced under
                    // EXISTS: a listing already untrusted for pruning.
                    f.enumeration_complete = false;
                } else {
                    // A backend with no listing at all, which is what the Graph
                    // path is: its synthetic uid is a content hash that never
                    // renumbers.
                    f.listed = Vec::new();
                }
                Ok(f)
            };
            backend.script("Sent Items", vec![blind(6540), blind(6542)]);

            let first = fx.run(&mut backend, &targets);
            assert_eq!(first.saved, 1);
            let second = fx.run(&mut backend, &targets);

            assert_eq!(second.saved, 0, "short_enumeration={short_enumeration}");
            assert_eq!(
                second.uid_rebound, 1,
                "the rebind is taken with no listing to decline it"
            );
            assert_eq!(
                fx.rows("sent"),
                vec![6542],
                "one row, moved onto the newer UID"
            );
        }
    }

    /// A UIDVALIDITY reset renumbers the mailbox, so its listing says nothing
    /// about which message wears which UID and the rebind must be taken even
    /// onto a listed one. What survives the degradation is that the pass does
    /// not rebind twice onto one row: N copies come out of a reset as N rows.
    #[test]
    fn a_reset_rebinds_every_copy_onto_its_own_row() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Sent, "Sent Items")];
        let mut backend = FakeBackend::default();
        let copy = || raw("dup");
        let mut renumbered = fetch(vec![(11, copy()), (12, copy())]);
        renumbered.uidvalidity_reset = true;
        backend.script(
            "Sent Items",
            vec![
                Ok(fetch(vec![(6540, copy()), (6542, copy())])),
                Ok(renumbered),
            ],
        );

        fx.run(&mut backend, &targets);
        assert_eq!(fx.rows("sent"), vec![6540, 6542]);

        let result = fx.run(&mut backend, &targets);

        assert_eq!(result.uidvalidity_resets, 1);
        assert_eq!(result.uid_rebound, 2, "each copy follows the row it was on");
        assert_eq!(
            result.saved, 0,
            "a renumbering must not duplicate the mailbox"
        );
        assert_eq!(fx.rows("sent"), vec![11, 12]);
    }

    /// The `fetched.uidvalidity_reset` half of the seeding guard, on the shape
    /// that makes it load-bearing: a pass-2 listing that still holds the UIDs
    /// the store's rows are parked on.
    ///
    /// `a_reset_rebinds_every_copy_onto_its_own_row` above cannot see the guard
    /// at all, because the UIDs it renumbers onto (11, 12) do not overlap the
    /// ones the rows sit on (6540, 6542), so membership never discriminates.
    /// The overlap is the realistic reset: a recreated mailbox restarts its
    /// numbering low over a store that still holds those same low numbers, and
    /// here the two messages shift down by one, from 11 and 12 onto 10 and 11.
    ///
    /// Seeded with that listing the gate declines both rebinds, so the pass
    /// inserts a second row for the message on 10, overwrites the row on 11
    /// with the other message's envelope through the identity lookup, and
    /// strands the original row on 12: three rows for a two-message mailbox,
    /// one of them holding a UID the server no longer lists.
    #[test]
    fn a_reset_rebinds_a_row_parked_on_a_uid_its_own_listing_still_holds() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Sent, "Sent Items")];
        let mut backend = FakeBackend::default();
        let mut renumbered = fetch(vec![(10, raw("one")), (11, raw("two"))]);
        renumbered.uidvalidity_reset = true;
        backend.script(
            "Sent Items",
            vec![
                Ok(fetch(vec![(11, raw("one")), (12, raw("two"))])),
                Ok(renumbered),
            ],
        );

        fx.run(&mut backend, &targets);
        assert_eq!(fx.rows("sent"), vec![11, 12]);
        let before = fx.row_ids("sent");

        let result = fx.run(&mut backend, &targets);

        assert_eq!(result.uidvalidity_resets, 1);
        assert_eq!(
            result.uid_rebound, 2,
            "the reset's own listing may not decline a rebind: both rows follow their message"
        );
        assert_eq!(
            result.saved, 0,
            "so neither message is inserted a second time"
        );
        assert_eq!(
            fx.rows("sent"),
            vec![10, 11],
            "and no row is stranded on the old numbering"
        );
        assert_eq!(
            fx.row_ids("sent"),
            vec![(before[0].0, 10), (before[1].0, 11)],
            "each message keeps the row id it had, which is what carries the thread and the blobs"
        );
    }

    /// The `!fetched.enumeration_complete` half of the same guard, on the same
    /// overlapping shape. A listing the server came back short on is already
    /// untrusted for pruning and is no more trustworthy for declining a rebind,
    /// so pass 2 must take both rebinds even though it lists 11, which one of
    /// the rows is parked on.
    ///
    /// The existing short-enumeration case in
    /// `an_empty_listing_falls_back_to_the_unconditional_rebind` cannot see
    /// this half either: its pass-2 listing is `[6542]` while the candidate row
    /// sits on 6540, so the membership test never fires.
    #[test]
    fn a_short_enumeration_rebinds_a_row_parked_on_a_uid_its_listing_holds() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Sent, "Sent Items")];
        let mut backend = FakeBackend::default();
        let mut short = fetch(vec![(10, raw("one")), (11, raw("two"))]);
        short.enumeration_complete = false;
        backend.script(
            "Sent Items",
            vec![
                Ok(fetch(vec![(11, raw("one")), (12, raw("two"))])),
                Ok(short),
            ],
        );

        fx.run(&mut backend, &targets);
        assert_eq!(fx.rows("sent"), vec![11, 12]);
        let before = fx.row_ids("sent");

        let result = fx.run(&mut backend, &targets);

        assert_eq!(
            result.uid_rebound, 2,
            "a listing that came back short may not decline a rebind either"
        );
        assert_eq!(
            result.saved, 0,
            "so neither message is inserted a second time"
        );
        assert_eq!(
            fx.rows("sent"),
            vec![10, 11],
            "and no row is stranded on the old numbering"
        );
        assert_eq!(
            fx.row_ids("sent"),
            vec![(before[0].0, 10), (before[1].0, 11)],
            "each message keeps the row id it had"
        );
    }

    /// #0117: a UIDVALIDITY reset whose detecting pass covered only part of the
    /// listing converges on the next *full* sync, one row per message and
    /// nobody parked on a recycled UID.
    ///
    /// Full sync, not next tick, and the difference is the fetch window rather
    /// than the skip list: `list_mailbox_on_session` builds it positionally
    /// (`listed.iter().rev().take(n)`), so it is the top of the mailbox, and
    /// the rows this repairs are below it by construction. Freeing their UIDs
    /// does not get them asked for on the next ordinary tick; it gets them
    /// asked for by the first pass whose window reaches them, which is a pass
    /// covering the whole listing. That is still the whole fix: before it, the
    /// recycled UID sat in the skip list and a full sync was blocked with
    /// everything else.
    ///
    /// The guard above degrades the gate on the pass that *detects* the reset,
    /// and that pass is the only one that sees it: `record_mailbox_cursor`
    /// writes the new UIDVALIDITY at the end of it, so `known.resolve` reports
    /// no reset from the next pass onward, while the refetch was capped at the
    /// window (100 UIDs on a quick tick, 50 on `mp sync`). Every row below that
    /// window used to keep its old-validity UID into a pass with the full
    /// listing trusted and no degradation, which is the case the guard exists
    /// for running without the guard.
    ///
    /// Here the recreated mailbox holds `three` on 11, `one` on 12 and `two` on
    /// 13, over a store holding `one` on 11 and `two` on 12. The reset pass has
    /// a window of one UID, so it can only rebind `two`. What it must not leave
    /// behind is `one` still claiming 11, which the new numbering has given to
    /// `three`: the claim goes into the next pass's skip list and hides
    /// `three` for good. The row is unbound instead, and the pass that
    /// downloads `one` on 12 gives it back the row it always had.
    ///
    /// The window is modelled by hand, as everywhere else here
    /// (`FakeBackend::list_targets` records `limit` and does not apply it),
    /// and so is pass 3's download set, which is scripted as the whole
    /// remaining listing because that is what a full sync asks for. What that set *would* be under a stale
    /// skip list is the other half, and
    /// `the_message_on_a_recycled_uid_is_downloaded_after_a_windowed_reset`
    /// derives it from the store rather than scripting it.
    #[test]
    fn a_reset_wider_than_the_window_converges_on_the_next_full_sync() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Sent, "Sent Items")];
        let mut backend = FakeBackend::default();

        // Pass 2, the detecting pass: the mailbox was recreated under a new
        // UIDVALIDITY and lists three UIDs, of which a quick tick's window
        // covers only the top one.
        let mut renumbered = fetch(vec![(13, raw("two"))]);
        renumbered.listed = vec![11, 12, 13];
        renumbered.uidvalidity_reset = true;
        renumbered.state.uid_validity = Some(8);
        // Pass 3, a full sync: no reset left to report and the whole listing
        // trusted, and its window covers every UID. Both remaining UIDs come
        // back, because neither is claimed by a row any more. A windowed tick
        // here would still only reach the top of the mailbox: what the unbind
        // buys is that this pass is no longer blocked, not that a tick
        // suffices.
        let mut rest = fetch(vec![(11, raw("three")), (12, raw("one"))]);
        rest.listed = vec![11, 12, 13];
        rest.state.uid_validity = Some(8);
        backend.script(
            "Sent Items",
            vec![
                Ok(fetch(vec![(11, raw("one")), (12, raw("two"))])),
                Ok(renumbered),
                Ok(rest),
            ],
        );

        fx.run(&mut backend, &targets);
        assert_eq!(fx.rows("sent"), vec![11, 12]);
        let before = fx.row_ids("sent");
        let (one_row, two_row) = (before[0].0, before[1].0);

        let reset = fx.run_with(&mut backend, &targets, 1, false);

        assert_eq!(reset.uidvalidity_resets, 1);
        assert_eq!(
            reset.uid_rebound, 1,
            "the window covered one of the two rows"
        );
        assert_eq!(
            fx.row_ids("sent"),
            vec![(one_row, -one_row), (two_row, 13)],
            "`two` follows its message, and `one`, which the window did not reach, is unbound \
             rather than left claiming a UID the new numbering gave to another message"
        );
        assert_eq!(
            ingest::known_uids_with_cursor(&fx.store, "acct", "sent")
                .unwrap()
                .uidvalidity,
            Some(8),
            "the detecting pass still records the new UIDVALIDITY, so no later pass reports a \
             reset and the fix may not depend on one"
        );
        let known = ingest::known_uids_with_cursor(&fx.store, "acct", "sent").unwrap();
        assert!(
            !known.uids.contains(&11),
            "and 11 is out of the skip list, so a pass whose window reaches it downloads what \
             the server actually holds there"
        );

        let after = fx.run(&mut backend, &targets);

        assert_eq!(
            after.uid_rebound, 1,
            "`one` follows its own row onto its new UID"
        );
        assert_eq!(
            after.saved, 1,
            "and only `three`, which is genuinely new, is inserted"
        );
        assert_eq!(fx.rows("sent"), vec![11, 12, 13]);
        assert_eq!(
            fx.rows_for("sent", "<one@example.com>"),
            vec![(one_row, 12)],
            "one message, one row, and the row it started on: the thread assignment and the \
             blob references ride on that id"
        );
        assert_eq!(
            fx.rows_for("sent", "<two@example.com>"),
            vec![(two_row, 13)]
        );
        let three = fx.rows_for("sent", "<three@example.com>");
        assert_eq!(
            three.len(),
            1,
            "and the message on the recycled UID has a row of its own"
        );
        assert_eq!(three[0].1, 11);
    }

    /// The severe half of #0117, pinned where it actually bites: not the
    /// duplicate row, but the message that becomes undownloadable behind it.
    ///
    /// `known_uids` is `SELECT uid FROM messages`, so a row still claiming a
    /// recycled UID puts that UID in the skip list, pass 2 of the fetch never
    /// asks for it, and the server keeps listing it so `vanished_uids` never
    /// prunes the row either. The message the server holds there is then
    /// permanently missing, and a full sync does not clear it: the window is
    /// not what is wrong, the skip list is.
    ///
    /// This is the one test that hands the backend the *mailbox* and lets it
    /// derive its download set from the store's skip list, which is what makes
    /// "`three` was never asked for" observable rather than scripted away.
    ///
    /// The pass that does the downloading is a full sync: the backend is
    /// offered the whole recreated listing, which is what a window covering
    /// the mailbox asks for. A windowed tick would not reach 11, because the
    /// window is the top of the listing; what the unbind changes is that the
    /// skip list no longer hides 11 from the pass that does reach it.
    #[test]
    fn the_message_on_a_recycled_uid_is_downloaded_after_a_windowed_reset() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Sent, "Sent Items")];
        let mut backend = FakeBackend {
            honour_skip_list: true,
            ..Default::default()
        };

        let mut renumbered = fetch(vec![(13, raw("two"))]);
        renumbered.listed = vec![11, 12, 13];
        renumbered.uidvalidity_reset = true;
        renumbered.state.uid_validity = Some(8);
        // The whole recreated mailbox, offered to every later pass: what comes
        // back is what the skip list does not already hold.
        let mut whole = fetch(vec![(11, raw("three")), (12, raw("one")), (13, raw("two"))]);
        whole.listed = vec![11, 12, 13];
        whole.state.uid_validity = Some(8);
        backend.script(
            "Sent Items",
            vec![
                Ok(fetch(vec![(11, raw("one")), (12, raw("two"))])),
                Ok(renumbered),
                Ok(whole),
            ],
        );

        fx.run(&mut backend, &targets);
        fx.run_with(&mut backend, &targets, 1, false);
        fx.run(&mut backend, &targets);

        let three = fx.rows_for("sent", "<three@example.com>");
        assert_eq!(
            three.len(),
            1,
            "the message the new numbering put on the recycled UID is downloaded, not left \
             behind a stale skip-list entry"
        );
        assert_eq!(three[0].1, 11);
        assert_eq!(
            fx.rows_for("sent", "<one@example.com>").len(),
            1,
            "and the message that was parked on that UID is not duplicated"
        );
        assert_eq!(
            fx.rows("sent"),
            vec![11, 12, 13],
            "three messages, three rows"
        );
    }

    /// The other edge of the same unbinding: a row is taken off its UID only
    /// when the new listing holds that UID, because that is the only case where
    /// the claim hides a message.
    ///
    /// A row whose UID the server does not list blocks nothing, and unbinding
    /// it would park it on the move sentinel that no prune touches
    /// (`vanished_uids` skips `uid <= 0`), stranding a row whose message the
    /// recreated mailbox simply no longer holds.
    #[test]
    fn a_reset_leaves_a_row_alone_when_the_new_listing_has_no_uid_for_it() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Sent, "Sent Items")];
        let mut backend = FakeBackend::default();

        // The recreated mailbox lists 12 and 13 only: 11, which `one` sits on,
        // is below its numbering.
        let mut renumbered = fetch(vec![(13, raw("two"))]);
        renumbered.listed = vec![12, 13];
        renumbered.uidvalidity_reset = true;
        renumbered.state.uid_validity = Some(8);
        backend.script(
            "Sent Items",
            vec![
                Ok(fetch(vec![(11, raw("one")), (12, raw("two"))])),
                Ok(renumbered),
            ],
        );

        fx.run(&mut backend, &targets);
        let before = fx.row_ids("sent");
        let (one_row, two_row) = (before[0].0, before[1].0);

        fx.run_with(&mut backend, &targets, 1, false);

        assert_eq!(
            fx.row_ids("sent"),
            vec![(one_row, 11), (two_row, 13)],
            "`two` was unbound off 12, which the listing holds, and rebound onto 13; `one` \
             keeps 11, which the listing does not hold, so the prune can still reach it"
        );
    }

    /// The collision twin of the resets above: the new numbering hands a UID
    /// the store already holds to a *different* message. Old UIDs 5 and 6 carry
    /// `e` and `f`; after the reset `f` sits on 5. Ingesting `f` on 5 must not
    /// overwrite `e`'s row and inherit its thread: `e`'s row is unbound and `f`
    /// follows its own row onto 5.
    #[test]
    fn a_reset_that_hands_a_held_uid_to_another_message_keeps_each_row_its_own() {
        let fx = Fixture::new();
        let targets = vec![SyncTarget::new(MailboxRole::Sent, "Sent Items")];
        let mut backend = FakeBackend::default();

        let mut renumbered = fetch(vec![(5, raw("f"))]);
        renumbered.listed = vec![4, 5];
        renumbered.uidvalidity_reset = true;
        renumbered.state.uid_validity = Some(8);
        backend.script(
            "Sent Items",
            vec![
                Ok(fetch(vec![(5, raw("e")), (6, raw("f"))])),
                Ok(renumbered),
            ],
        );

        fx.run(&mut backend, &targets);
        let e_row = fx.rows_for("sent", "<e@example.com>")[0].0;
        let f_row = fx.rows_for("sent", "<f@example.com>")[0].0;
        let thread = |id: i64| -> String {
            fx.store
                .conn()
                .query_row("SELECT thread_id FROM messages WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .unwrap()
        };
        let e_thread = thread(e_row);

        fx.run_with(&mut backend, &targets, 1, false);

        let f = fx.rows_for("sent", "<f@example.com>");
        assert_eq!(f, vec![(f_row, 5)], "`f` keeps its own row, now on 5");
        assert_ne!(f[0].0, e_row, "`f` did not take over `e`'s row");
        assert_ne!(
            thread(f_row),
            e_thread,
            "`f` is not filed in `e`'s conversation"
        );
        assert_eq!(
            fx.rows_for("sent", "<e@example.com>"),
            vec![(e_row, -e_row)],
            "`e` keeps its row, unbound until its own message is refetched"
        );
    }

    // -----------------------------------------------------------------------
    // The arrival-mark arithmetic itself
    // -----------------------------------------------------------------------

    /// #0074: what the download covered is not what the pass wrote. A UID that
    /// was fetched and not ingested pulls the persisted mark under itself, even
    /// when the download reported the pass complete.
    #[test]
    fn an_unwritten_uid_pulls_the_mark_below_itself() {
        // The complete-looking case the bug lived in: no mark, so the next pass
        // would have derived a floor above the message it never wrote.
        assert_eq!(mark_below_unmet(None, &[105]), Some(104));
        // The lowest one wins; everything above it is an arrival again too.
        assert_eq!(mark_below_unmet(None, &[110, 105, 107]), Some(104));
        // A mark the download already reported can only be lowered.
        assert_eq!(mark_below_unmet(Some(100), &[105]), Some(100));
        assert_eq!(mark_below_unmet(Some(200), &[105]), Some(104));
        // Nothing unwritten changes nothing, which is how the gate reopens.
        assert_eq!(mark_below_unmet(None, &[]), None);
        assert_eq!(mark_below_unmet(Some(100), &[]), Some(100));
        // The bottom of the mailbox: every listed UID is an arrival.
        assert_eq!(mark_below_unmet(None, &[1]), Some(0));
    }

    // -----------------------------------------------------------------------
    // PERSO-240: a listing older than a local move or delete
    // -----------------------------------------------------------------------

    /// The `Message-ID` [`raw`] gives `name`.
    fn mid(name: &str) -> String {
        format!("<{name}@example.com>")
    }

    /// The id of the one row carrying `name`'s message, wherever it is.
    fn row_of(fx: &Fixture, name: &str) -> i64 {
        fx.store
            .conn()
            .query_row(
                "SELECT id FROM messages WHERE message_id = ?1",
                [mid(name)],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// The copy an op on `row` names, as `mutations::queue_move` builds it:
    /// none while the row waits on its move sentinel.
    fn copy_of(store: &Store, row: i64) -> Option<crate::ops::ServerCopy> {
        let uid: i64 = store
            .conn()
            .query_row("SELECT uid FROM messages WHERE id = ?1", [row], |r| {
                r.get(0)
            })
            .unwrap();
        crate::ops::ServerCopy::of_row(uid, Some(7))
    }

    /// What `mp mail move` commits locally: the row moves into `dest` and its
    /// server move is owed, `queued` for the drain. Returns the op's id.
    fn local_move(store: &Store, row: i64, name: &str, from: (&str, &str), dest: &str) -> i64 {
        let op = crate::ops::ServerOp::Move {
            message_id: mid(name),
            source_mailbox: from.1.to_string(),
            dest_mailbox: dest.to_string(),
            copy: copy_of(store, row),
            graph_copy: None,
        };
        let (previous, op_id) = crate::pending_ops::apply_move(
            store,
            "acct",
            row,
            dest,
            op,
            crate::pending_ops::Runner::Drain,
        )
        .unwrap()
        .unwrap();
        assert_eq!(previous.mailbox, from.0);
        op_id
    }

    /// The server half of an op landed and the op retired, which deletes its
    /// row: from here on the queue holds no trace of the move.
    fn retire(store: &Store, op_id: i64) {
        store
            .conn()
            .execute("DELETE FROM pending_ops WHERE id = ?1", [op_id])
            .unwrap();
    }

    /// A second connection to the fixture's store, the way the daemon's
    /// request handler holds one beside the engine's.
    fn second_handle(fx: &Fixture) -> Store {
        Store::open(fx.store.path()).unwrap()
    }

    /// The reported case: two `mp mail move` legs back to back. Leg one took the
    /// message from Archive to INBOX, where the server gave it UID 90; leg two
    /// has moved the row back to archive and its server move is still on the
    /// wire when the pass lists INBOX, which therefore still shows UID 90. The
    /// move lands (and its op retires) before ingest. The pass must not write
    /// UID 90 as a new inbox row beside the moved one.
    #[test]
    fn a_copy_whose_move_out_was_owed_when_the_pass_started_is_not_ingested() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![]))]);
        backend.script("Archive", vec![Ok(fetch(vec![(50, raw("m"))]))]);
        fx.run(&mut backend, &targets);
        let row = row_of(&fx, "m");

        // Leg one, landed: the row waits on its sentinel in inbox.
        let leg_one = local_move(&fx.store, row, "m", ("archive", "Archive"), "inbox");
        retire(&fx.store, leg_one);
        // Leg two, committed and still owed when the pass starts.
        let leg_two = local_move(&fx.store, row, "m", ("inbox", "INBOX"), "archive");
        let handle = second_handle(&fx);
        backend.during_fetch = Some(Box::new(move || retire(&handle, leg_two)));

        backend.script("INBOX", vec![Ok(fetch(vec![(90, raw("m"))]))]);
        backend.script("Archive", vec![Ok(fetch(vec![(91, raw("m"))]))]);
        let result = fx.run(&mut backend, &targets);

        assert_eq!(
            fx.rows_for("inbox", &mid("m")),
            Vec::<(i64, i64)>::new(),
            "the copy leg two was taking off INBOX left no row behind"
        );
        assert_eq!(
            fx.rows_for("archive", &mid("m")),
            vec![(row, 91)],
            "the moved row follows its message onto Archive's new UID"
        );
        assert_eq!(result.saved, 0, "nothing new arrived");
        assert!(result.new_inbox_mail.is_empty(), "and nothing is announced");
        assert_eq!(
            ingest::ingest_failure_attempts(&fx.store, "acct", "inbox", 90),
            0,
            "a withheld copy is no ingest failure"
        );
    }

    /// The same race with both legs committed while the server is being
    /// listed, and both retired before ingest: nothing in the queue says where
    /// the message was by then, and the departure journal has to.
    #[test]
    fn a_copy_moved_out_while_the_server_was_listed_is_not_ingested() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![]))]);
        backend.script("Archive", vec![Ok(fetch(vec![(50, raw("m"))]))]);
        fx.run(&mut backend, &targets);
        let row = row_of(&fx, "m");

        let handle = second_handle(&fx);
        backend.during_fetch = Some(Box::new(move || {
            let leg_one = local_move(&handle, row, "m", ("archive", "Archive"), "inbox");
            retire(&handle, leg_one);
            let leg_two = local_move(&handle, row, "m", ("inbox", "INBOX"), "archive");
            retire(&handle, leg_two);
        }));
        // Archive was listed after leg two's copy had not landed yet either.
        backend.script("INBOX", vec![Ok(fetch(vec![(90, raw("m"))]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);

        assert_eq!(
            fx.rows_for("inbox", &mid("m")),
            Vec::<(i64, i64)>::new(),
            "no inbox row for the copy the second leg took away"
        );
        assert_eq!(fx.rows_for("archive", &mid("m")), vec![(row, -row)]);
        assert_eq!(result.saved, 0);
    }

    /// A delete committed while the server is being listed: the listed copy is
    /// the one being deleted, and writing it would bring the message back.
    #[test]
    fn a_copy_deleted_while_the_server_was_listed_is_not_ingested() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![]))]);
        backend.script("Archive", vec![Ok(fetch(vec![(50, raw("m"))]))]);
        fx.run(&mut backend, &targets);
        let row = row_of(&fx, "m");
        // The row is in inbox on its sentinel, so the pass's skip list does not
        // hold the UID the server gave it there.
        let moved = local_move(&fx.store, row, "m", ("archive", "Archive"), "inbox");
        retire(&fx.store, moved);

        let handle = second_handle(&fx);
        let blobs = BlobStore::new(fx._tmp.path().join("blobs"));
        backend.during_fetch = Some(Box::new(move || {
            let op = crate::ops::ServerOp::Delete {
                message_id: mid("m"),
                source_mailbox: "INBOX".to_string(),
                copy: copy_of(&handle, row),
                graph_copy: None,
            };
            let (_, op_id) = crate::pending_ops::apply_delete(
                &handle,
                &blobs,
                "acct",
                row,
                op,
                crate::pending_ops::Runner::Drain,
            )
            .unwrap()
            .unwrap();
            retire(&handle, op_id);
        }));
        backend.script("INBOX", vec![Ok(fetch(vec![(90, raw("m"))]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);

        assert_eq!(fx.rows_for("inbox", &mid("m")), Vec::<(i64, i64)>::new());
        assert_eq!(result.saved, 0, "the deleted message does not come back");
    }

    /// A genuine second copy is real mail. One that lands beside a row the
    /// mailbox holds is ingested as ever, and so is one listed while a move
    /// that names another copy (by its UID, PERSO-238) is still owed: only
    /// the named copy is withheld.
    #[test]
    fn a_copy_beside_a_named_departure_is_ingested_at_once() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![(10, raw("m"))]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        fx.run(&mut backend, &targets);
        let row = row_of(&fx, "m");

        // A second copy beside the row the mailbox still holds: no departure
        // at all, so nothing to withhold.
        backend.script(
            "INBOX",
            vec![Ok(fetch(vec![(10, raw("m")), (11, raw("m"))]))],
        );
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(result.saved, 1, "the second copy is a row of its own");
        assert_eq!(fx.rows("inbox"), vec![10, 11]);

        // The user archives the copy on UID 10, and its move is still owed
        // when the next pass lists INBOX, where a third copy has arrived.
        local_move(&fx.store, row, "m", ("inbox", "INBOX"), "archive");
        backend.script(
            "INBOX",
            vec![Ok(fetch(vec![
                (10, raw("m")),
                (11, raw("m")),
                (12, raw("m")),
            ]))],
        );
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(
            fx.rows("inbox"),
            vec![11, 12],
            "UID 10 is the departing copy and gets no row; 11 keeps its own and 12 is new"
        );
        assert_eq!(result.saved, 1);
    }

    /// A move of a row still on its sentinel names no copy, so any copy of its
    /// `Message-ID` listed while it is owed is withheld, the genuine one
    /// included. That one is deferred by a pass, never hidden: the first pass
    /// whose listing postdates the move ingests it.
    #[test]
    fn a_copy_withheld_beside_an_unnamed_departure_is_ingested_next_pass() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![]))]);
        backend.script("Archive", vec![Ok(fetch(vec![(50, raw("m"))]))]);
        fx.run(&mut backend, &targets);
        let row = row_of(&fx, "m");
        let landed = local_move(&fx.store, row, "m", ("archive", "Archive"), "inbox");
        retire(&fx.store, landed);
        let owed = local_move(&fx.store, row, "m", ("inbox", "INBOX"), "archive");
        assert_eq!(copy_of(&fx.store, row), None, "the row was on its sentinel");

        // 90 is the copy the first move delivered and the second is taking
        // away; 95 is a copy someone else put there meanwhile.
        backend.script(
            "INBOX",
            vec![Ok(fetch(vec![(90, raw("m")), (95, raw("m"))]))],
        );
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(result.saved, 0, "both withheld while the move is owed");
        assert_eq!(fx.rows("inbox"), Vec::<i64>::new());

        // The move lands and takes 90. 95 is still listed, and is ingested.
        retire(&fx.store, owed);
        backend.script("INBOX", vec![Ok(fetch(vec![(95, raw("m"))]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(
            result.saved, 1,
            "the other copy is ingested once the move landed"
        );
        assert_eq!(fx.rows("inbox"), vec![95]);
    }

    /// A departure out of *another* folder says nothing about this one: the
    /// copy an owed Archive-to-INBOX move delivered to INBOX is the moved
    /// row's own, and is rebound onto it as ever.
    #[test]
    fn a_departure_from_another_folder_withholds_nothing() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![]))]);
        backend.script("Archive", vec![Ok(fetch(vec![(50, raw("m"))]))]);
        fx.run(&mut backend, &targets);
        let row = row_of(&fx, "m");

        // Archive to INBOX, still owed: INBOX's listing shows the copy the
        // move delivered, which is the row's own and is rebound onto it.
        local_move(&fx.store, row, "m", ("archive", "Archive"), "inbox");
        backend.script("INBOX", vec![Ok(fetch(vec![(90, raw("m"))]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);
        assert_eq!(fx.rows_for("inbox", &mid("m")), vec![(row, 90)]);
        assert_eq!(result.uid_rebound, 1);
        assert_eq!(result.saved, 0);
    }

    // -----------------------------------------------------------------------
    // PERSO-246: a departure whose UID went stale
    // -----------------------------------------------------------------------

    /// What `mp mail move` commits locally for a row whose op names `copy`.
    fn local_move_of(store: &Store, row: i64, copy: crate::ops::ServerCopy) {
        let op = crate::ops::ServerOp::Move {
            message_id: mid("m"),
            source_mailbox: "INBOX".to_string(),
            dest_mailbox: "archive".to_string(),
            copy: Some(copy),
            graph_copy: None,
        };
        crate::pending_ops::apply_move(
            store,
            "acct",
            row,
            "archive",
            op,
            crate::pending_ops::Runner::Drain,
        )
        .unwrap()
        .unwrap();
    }

    /// Another client moved the message out of INBOX and back, so the server
    /// gave it UID 25 while the row still says 10, and the user's move of it
    /// commits while the pass lists INBOX. Its server half finds UID 10 empty
    /// and takes the folder's one copy, UID 25 (`resolve_copy`), so the pass
    /// must not write UID 25 as a new inbox row beside the moved one.
    #[test]
    fn a_renumbered_copy_a_move_is_taking_out_is_not_ingested() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script("INBOX", vec![Ok(fetch(vec![(10, raw("m"))]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        fx.run(&mut backend, &targets);
        let row = row_of(&fx, "m");

        let handle = second_handle(&fx);
        backend.during_fetch = Some(Box::new(move || {
            let copy = copy_of(&handle, row).expect("the row is on UID 10");
            local_move_of(&handle, row, copy);
        }));
        backend.script("INBOX", vec![Ok(fetch(vec![(25, raw("m"))]))]);
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);

        assert_eq!(
            fx.rows_for("inbox", &mid("m")),
            Vec::<(i64, i64)>::new(),
            "the renumbered copy the move is taking off INBOX left no row behind"
        );
        assert_eq!(fx.rows_for("archive", &mid("m")), vec![(row, -row)]);
        assert_eq!(result.saved, 0, "nothing new arrived");
        assert!(result.new_inbox_mail.is_empty(), "and nothing is announced");
    }

    /// The same stale move with a twin row on UID 30 beside it, which the op
    /// names as a sibling: the folder then holds two copies, the server half
    /// takes neither, and the pass withholds neither. The twin keeps its row,
    /// and the renumbered copy, which stays on the server, gets one.
    #[test]
    fn a_stale_move_beside_a_twin_row_withholds_nothing() {
        let fx = Fixture::new();
        let targets = targets();
        let mut backend = FakeBackend::default();
        backend.script(
            "INBOX",
            vec![Ok(fetch(vec![(10, raw("m")), (30, raw("m"))]))],
        );
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        fx.run(&mut backend, &targets);
        let rows = fx.rows_for("inbox", &mid("m"));
        let [(moved, 10), (twin, 30)] = rows[..] else {
            panic!("two rows, on UIDs 10 and 30: {rows:?}");
        };

        let copy = copy_of(&fx.store, moved)
            .expect("the row is on UID 10")
            .with_siblings([30]);
        local_move_of(&fx.store, moved, copy);
        backend.script(
            "INBOX",
            vec![Ok(fetch(vec![(25, raw("m")), (30, raw("m"))]))],
        );
        backend.script("Archive", vec![Ok(fetch(vec![]))]);
        let result = fx.run(&mut backend, &targets);

        let inbox = fx.rows_for("inbox", &mid("m"));
        assert!(
            inbox.contains(&(twin, 30)),
            "the twin keeps its row: {inbox:?}"
        );
        assert_eq!(
            inbox.iter().map(|(_, uid)| *uid).collect::<Vec<_>>(),
            [25, 30],
            "the copy no op takes gets a row of its own: {inbox:?}"
        );
        assert_eq!(result.saved, 1);
    }
}
