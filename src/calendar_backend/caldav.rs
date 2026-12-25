//! The CalDAV calendar backend (PERSO-257, `.agents/plans/calendar.md`,
//! "Backend notes", CalDAV): any server that speaks RFC 4791, adapting to
//! what it advertises rather than to one product. It was built against OVH
//! Zimbra, whose answers are the fixtures of `tests/fixtures/caldav`.
//!
//! The backend reaches the server through the [`dav::DavFetch`] seam, one
//! request at a time ([`http::DavHttp`] over reqwest with HTTP Basic, each
//! request passed through the login gate), and reads the answers in
//! [`dav`]; a resource's `VCALENDAR` is read and written as a lossless tree
//! ([`ical`]), turned into neutral events with the series expanded
//! client-side ([`event`]), and changed in place by [`write`].
//!
//! Discovery (RFC 6764, RFC 4791 6.2.1): a `PROPFIND` of the configured URL
//! for `current-user-principal` and `calendar-home-set`, then of
//! `/.well-known/caldav` when that names neither; then of the principal for
//! its calendar home, its schedule outbox and its addresses
//! (`calendar-user-address-set`). Every answer's `DAV` header is read for
//! `calendar-auto-schedule` (RFC 6638): a server that schedules sends the
//! invitations, updates, cancellations and replies itself when the
//! calendar changes. One that does not (Radicale) tells nobody, so a write
//! that would tell somebody owes the message the server would have sent,
//! built from the resource mp wrote ([`itip`]), which the daemon mails from
//! the account's SMTP once the write is on the server
//! ([`CalendarBackend::take_owed`]); an account without an SMTP server is
//! refused such a write before it is made.
//!
//! The calendars are the home's collections whose `resourcetype` is
//! `calendar` and that hold `VEVENT`s, the default being the one the
//! schedule inbox's `schedule-default-calendar-URL` names, else the first.
//! An event is named by its resource's path, an occurrence by that path and
//! its `RECURRENCE-ID` ([`event::split_id`]).
//!
//! A sync reads the calendar's ctag and sync token first, so a change made
//! while the window is read shows at the next sync. A baseline is one
//! `calendar-query` over the window with the calendar data. An incremental
//! sync whose ctag has not moved asks nothing more; one whose server lists
//! `sync-collection` follows its token (RFC 6578); any other lists the
//! window's etags and compares them with the ones the token holds. Either
//! way only the changed resources are read, through one
//! `calendar-multiget`, and each is removed before its events are written,
//! so a single event that became a series, or the reverse, leaves nothing
//! behind.
//!
//! A write reads the resource with its etag and puts it back changed with
//! `If-Match`, read again once when someone changed it meanwhile; a create
//! puts a new resource named by its transaction id with `If-None-Match: *`,
//! so a retry whose first try landed writes to the same resource and never
//! makes a second: a server that honours the header refuses it (412) and the
//! retry adopts what is there when it carries the transaction id, and one
//! that ignores it (Zimbra answered 201, 2026-11-29) writes the same event
//! over itself.
//! On a server that schedules, a cancel with a comment first writes the
//! comment into the meeting, or into the override of the occurrence, and
//! nothing else, then removes it, so the CANCEL the server builds from the
//! stored copy carries it (marking the meeting `STATUS:CANCELLED` instead
//! made Zimbra drop it without telling anybody); an occurrence the series
//! holds no override for is refused a comment, since making the override
//! would mail an update first. On one that does not, the comment goes into
//! the cancellation mp builds. A delete asks the server not to reply (`Schedule-Reply: F`),
//! with the `DELETE` of the resource or the `PUT` of an occurrence's
//! `EXDATE`, which raises the `SEQUENCE` of a copy the user organizes only;
//! on a server that schedules it refuses a meeting the user organizes, whose
//! removal the server sends its attendees as a cancellation whatever the
//! request asks (RFC 6638 3.2.1.3, Zimbra 2026-11-29).
//! Free/busy is a `VFREEBUSY` request to the schedule outbox (RFC 6638 5);
//! a principal that names none (Radicale's) has the calendars say so
//! ([`Calendar::offers_free_busy`]), which leaves `free-busy` out of their
//! features.
//!
//! What [`FEATURES`] leaves out: an online meeting (no server link to
//! make), proposing a new time (no CalDAV server mp was checked against
//! honours an iTIP `COUNTER`) and server reminders (a CalDAV account
//! reminds from mp, by each event's first `VALARM`).

pub mod dav;
pub mod event;
pub mod http;
pub mod ical;
pub mod itip;
pub mod write;

use std::collections::{BTreeMap, HashSet};

use anyhow::anyhow;
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use log::{info, warn};
use serde::{Deserialize, Serialize};

use super::{
    BackendResult, CalendarBackend, CalendarBackendError, OwedItip, Response, SyncResult, Written,
};
use crate::calendar_freebusy::{FreeBusyQuery, Schedule, ScheduleItem};
use crate::calendar_model::{Calendar, CalendarFeature, CalendarWindow, EventId, ShowAs};
use crate::calendar_write::{EventInput, EventPatch, ProposedTime};
use crate::config::{CaldavLogin, PasswordSource};
use dav::{DavFetch, DavFetchError, DavRequest, DavResponse, DavSession, Entry};
use event::{Context, Me, Original};
use ical::Component;

/// What this build serves on a CalDAV calendar beyond reading and
/// answering.
pub const FEATURES: &[CalendarFeature] = &[CalendarFeature::Write, CalendarFeature::FreeBusy];

/// The paths [`SyncResult::path`] records.
const PATH_QUERY: &str = "calendar-query";
const PATH_CTAG: &str = "ctag";
const PATH_ETAGS: &str = "etags";
const PATH_SYNC: &str = "sync-collection";

/// The `DAV` class of a server that schedules (RFC 6638 2).
const AUTO_SCHEDULE: &str = "calendar-auto-schedule";

/// How many resources one `calendar-multiget` asks for.
const MULTIGET_BATCH: usize = 100;

/// The token this backend hands the engine, as JSON: the calendar's ctag
/// and sync token as the sync read them, and the etag of each resource of
/// the window, by path, when the server offers no sync-collection.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
struct CaldavToken {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ctag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sync_token: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    etags: BTreeMap<String, String>,
}

impl CaldavToken {
    fn encode(&self) -> String {
        serde_json::to_string(self).expect("a CaldavToken always serialises")
    }

    /// A token this build cannot read is no token: the sync is a baseline.
    fn decode(raw: &str) -> Option<Self> {
        serde_json::from_str(raw).ok()
    }
}

/// What discovery found.
#[derive(Debug, Clone)]
struct Found {
    /// The calendar home's path.
    home: String,
    /// The schedule outbox's path, or its URL on another host, when the
    /// principal names one.
    outbox: Option<String>,
    me: Me,
    /// The server schedules (RFC 6638).
    auto_schedule: bool,
}

/// What a calendar reports before a sync reads it.
struct CalendarState {
    ctag: Option<String>,
    sync_token: Option<String>,
    sync_collection: bool,
}

/// One CalDAV account's calendar.
pub struct CaldavCalendarBackend<F> {
    account: String,
    /// The URL discovery starts from, which every path resolves against.
    url: String,
    username: String,
    /// Which stored password the login uses, for the sentence of a refusal.
    password_from: PasswordSource,
    /// The zone a floating time is read in.
    host: Tz,
    session: DavSession<F>,
    found: tokio::sync::Mutex<Option<Found>>,
    /// The account has an SMTP server, which mails the iTIP of a server
    /// that does not schedule.
    smtp: bool,
    /// What the writes owe and the server does not send, until the daemon
    /// takes it ([`CalendarBackend::take_owed`]).
    owed: std::sync::Mutex<Vec<OwedItip>>,
}

impl<F: DavFetch> CaldavCalendarBackend<F> {
    /// The backend of `account` over any [`DavFetch`], the seam the tests
    /// use and the transport implements.
    pub fn with_fetch(account: &str, login: &CaldavLogin, fetch: F) -> Self {
        CaldavCalendarBackend {
            account: account.to_string(),
            url: login.url.clone(),
            username: login.username.clone(),
            password_from: login.password_from,
            host: crate::calendar_model::local_zone(),
            session: DavSession::new(fetch),
            found: tokio::sync::Mutex::new(None),
            smtp: false,
            owed: std::sync::Mutex::new(Vec::new()),
        }
    }

    /// The backend of an account that has an SMTP server (`true`), which
    /// mails the iTIP a server that does not schedule leaves to it.
    pub fn with_smtp(mut self, smtp: bool) -> Self {
        self.smtp = smtp;
        self
    }

    /// The backend reading floating times in `host`.
    pub fn in_zone(mut self, host: Tz) -> Self {
        self.host = host;
        self
    }

    /// The absolute URL of `href`.
    fn url_of(&self, href: &str) -> BackendResult<String> {
        Ok(dav::resolve(&self.url, href)?)
    }

    /// The path of `href` when it names the configured URL's host, as a
    /// path or an absolute URL; the host it names otherwise.
    fn on_its_host(&self, href: &str) -> Result<String, String> {
        let host = |url: &str| {
            reqwest::Url::parse(url.trim())
                .ok()
                .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        };
        match (host(href), host(&self.url)) {
            (Some(theirs), Some(ours)) if theirs != ours => Err(theirs),
            _ => Ok(dav::path_of(href)),
        }
    }

    /// Send `request` for `what`, a seam failure as the error a client shows.
    async fn send(&self, request: DavRequest, what: &str) -> BackendResult<DavResponse> {
        self.session
            .send(request)
            .await
            .map_err(|error| match error {
                DavFetchError::LoginRefused(why) => CalendarBackendError::LoginRefused(format!(
                    "{why}; {}",
                    crate::login_gate::rejected_detail(
                        &self.account,
                        mp_protocol::account::RejectedLogin::Caldav,
                        Some(self.password_from),
                    )
                )),
                DavFetchError::Transport(_) => {
                    CalendarBackendError::Other(anyhow!("{what}: {error}"))
                }
            })
    }

    /// The entries of a `207` answer to `what`.
    fn entries(answer: &DavResponse, what: &str) -> BackendResult<(Vec<Entry>, Option<String>)> {
        if answer.status != 207 {
            return Err(CalendarBackendError::refused(
                answer.status,
                format!(
                    "the CalDAV server answered {what} with HTTP {}",
                    answer.status
                ),
            ));
        }
        dav::multistatus(&answer.body)
            .map_err(|e| anyhow!("unreadable CalDAV answer to {what}: {e:#}").into())
    }

    /// What discovery found, asked of the server once per backend.
    async fn found(&self) -> BackendResult<Found> {
        let mut held = self.found.lock().await;
        if let Some(found) = held.as_ref() {
            return Ok(found.clone());
        }
        let found = self.discover().await?;
        *held = Some(found.clone());
        Ok(found)
    }

    async fn discover(&self) -> BackendResult<Found> {
        let mut classes: HashSet<String> = HashSet::new();
        let mut home = None;
        let mut principal = None;
        let well_known = self.url_of("/.well-known/caldav")?;
        for start in [self.url.clone(), well_known] {
            let request = DavRequest::new("PROPFIND", &start)
                .depth("0")
                .xml(dav::propfind(dav::START_PROPS));
            let answer = self.send(request, "discovery").await?;
            classes.extend(answer.dav_classes());
            if answer.status != 207 {
                continue;
            }
            let Ok((entries, _)) = dav::multistatus(&answer.body) else {
                continue;
            };
            let Some(entry) = entries.first() else {
                continue;
            };
            home = entry.href_in("calendar-home-set");
            principal = entry.href_in("current-user-principal");
            if home.is_some() || principal.is_some() {
                break;
            }
        }
        let mut outbox = None;
        let mut addresses = Vec::new();
        if let Some(principal) = &principal {
            let request = DavRequest::new("PROPFIND", self.url_of(principal)?)
                .depth("0")
                .xml(dav::propfind(dav::PRINCIPAL_PROPS));
            let answer = self.send(request, "the principal's PROPFIND").await?;
            classes.extend(answer.dav_classes());
            let (entries, _) = Self::entries(&answer, "the principal's PROPFIND")?;
            if let Some(entry) = entries.first() {
                home = home.or_else(|| entry.href_in("calendar-home-set"));
                // One on another host stays a URL, which the transport
                // refuses with that host's name when free/busy asks it.
                outbox = entry
                    .href_in("schedule-outbox-URL")
                    .map(|h| self.on_its_host(&h).unwrap_or(h));
                addresses = entry.hrefs_in("calendar-user-address-set");
            }
        }
        let home = home.ok_or_else(|| {
            anyhow!(
                "the CalDAV server at {} names no calendar home for {} (calendar-home-set, \
                 found through its principal or /.well-known/caldav); set url in \
                 [accounts.caldav] to the calendar home",
                self.url,
                self.username
            )
        })?;
        let home = self.on_its_host(&home).map_err(|host| {
            anyhow!(
                "the CalDAV server at {} keeps the calendars of {} on {host}, where mp sends \
                 the password only when the configuration names that host; set \
                 [accounts.caldav] url to {}",
                self.url,
                self.username,
                home.trim()
            )
        })?;
        if !classes.contains(AUTO_SCHEDULE) {
            let answer = self
                .send(DavRequest::new("OPTIONS", self.url_of(&home)?), "OPTIONS")
                .await?;
            classes.extend(answer.dav_classes());
        }
        let mut me: Vec<String> = addresses
            .iter()
            .filter_map(|address| {
                let (scheme, rest) = address.split_once(':')?;
                scheme
                    .eq_ignore_ascii_case("mailto")
                    .then(|| rest.trim().to_ascii_lowercase())
            })
            .collect();
        let login = self.username.to_ascii_lowercase();
        if login.contains('@') && !me.contains(&login) {
            me.push(login);
        }
        Ok(Found {
            home,
            outbox,
            me: Me { addresses: me },
            auto_schedule: classes.contains(AUTO_SCHEDULE),
        })
    }

    /// Whether mp mails the iTIP of a write that `tells` somebody: on a
    /// server that does not schedule, which tells nobody, from the
    /// account's SMTP; such a write is refused, before it is made, on an
    /// account without one.
    fn mails_itip(&self, found: &Found, tells: bool) -> BackendResult<bool> {
        if !tells || found.auto_schedule {
            return Ok(false);
        }
        if !self.smtp {
            return Err(anyhow!(
                "the CalDAV server at {} does not send invitations, updates, cancellations or \
                 replies itself (it advertises no calendar-auto-schedule), and {} has no SMTP \
                 server for mp to send them from; give it one in [accounts.smtp], or make a \
                 change that tells nobody",
                self.url,
                self.account
            )
            .into());
        }
        Ok(true)
    }

    /// Owe `messages`, which a write the server holds now leaves to mp.
    fn owe(&self, messages: impl IntoIterator<Item = OwedItip>) {
        self.owed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend(messages);
    }

    /// The cancel on a server that does not schedule: the occurrence
    /// `original` taken out with an `EXDATE`, or the resource deleted, then
    /// the cancellation owed to the attendees at the `SEQUENCE` after the
    /// change, with the `comment` mp writes into it itself.
    async fn cancel_by_mail(
        &self,
        found: &Found,
        href: &str,
        original: Option<Original>,
        comment: Option<&str>,
        now: DateTime<Utc>,
    ) -> BackendResult<()> {
        let message = match original {
            Some(original) => {
                let mut message = None;
                self.edit(href, false, |held| {
                    let before = held.clone();
                    write::exclude(held, original, &found.me, self.host, now);
                    let sequence = event::parts(held).0.map_or(0, itip::sequence_of);
                    message = itip::cancel(
                        &before,
                        Some(original),
                        sequence,
                        comment,
                        &found.me,
                        self.host,
                    )?;
                    Ok(())
                })
                .await?;
                message
            }
            None => {
                let Some((held, etag)) = self.get(href).await? else {
                    return Ok(());
                };
                let sequence = event::parts(&held).0.map_or(0, itip::sequence_of) + 1;
                let message = itip::cancel(&held, None, sequence, comment, &found.me, self.host)?;
                let mut request = DavRequest::new("DELETE", self.url_of(href)?);
                if let Some(etag) = etag {
                    request = request.header("If-Match", etag);
                }
                let answer = self.send(request, "DELETE").await?;
                if !(answer.ok() || matches!(answer.status, 404 | 410)) {
                    return Err(CalendarBackendError::refused(
                        answer.status,
                        format!(
                            "the CalDAV server refused to remove {href} with HTTP {}",
                            answer.status
                        ),
                    ));
                }
                message
            }
        };
        self.owe(message.map(|message| OwedItip {
            message,
            dropped: false,
            once: None,
        }));
        Ok(())
    }

    /// The context `href` of `calendar` is read in.
    fn context<'a>(&'a self, found: &'a Found, calendar: &'a str, href: &'a str) -> Context<'a> {
        Context {
            account: &self.account,
            calendar,
            href,
            me: &found.me,
            host: self.host,
        }
    }

    /// The calendar `entry` of the home's listing is, when it holds events;
    /// it answers free/busy when the principal names a schedule outbox.
    fn calendar_of(&self, found: &Found, entry: &Entry) -> Option<Calendar> {
        if !entry.kinds("resourcetype").iter().any(|k| k == "calendar") {
            return None;
        }
        if let Some(set) = entry.prop("supported-calendar-component-set") {
            let events = set.children_named("comp").any(|comp| {
                comp.attr("name")
                    .is_some_and(|n| n.eq_ignore_ascii_case("VEVENT"))
            });
            if !events {
                return None;
            }
        }
        let id = dav::path_of(&entry.href);
        let name = entry.text("displayname").unwrap_or_else(|| {
            let last = id.trim_end_matches('/').rsplit('/').next().unwrap_or(&id);
            last.to_string()
        });
        let can_edit = match entry.prop("current-user-privilege-set") {
            Some(set) => set.children_named("privilege").any(|privilege| {
                privilege
                    .children
                    .iter()
                    .any(|p| matches!(p.name.as_str(), "all" | "write" | "write-content" | "bind"))
            }),
            None => true,
        };
        Some(Calendar {
            account: self.account.clone(),
            id,
            name,
            color: entry.text("calendar-color").and_then(|c| color_of(&c)),
            is_default: false,
            can_edit,
            visible: true,
            online_meeting_providers: Vec::new(),
            offers_free_busy: found.outbox.is_some(),
            leaves_scheduling: !found.auto_schedule,
        })
    }

    /// What `calendar` reports before a sync reads it.
    async fn state(&self, calendar: &str) -> BackendResult<CalendarState> {
        let request = DavRequest::new("PROPFIND", self.url_of(calendar)?)
            .depth("0")
            .xml(dav::propfind(dav::STATE_PROPS));
        let answer = self.send(request, "the calendar's PROPFIND").await?;
        let (entries, _) = Self::entries(&answer, "the calendar's PROPFIND")?;
        let entry = entries.first();
        Ok(CalendarState {
            ctag: entry.and_then(|e| e.text("getctag")),
            sync_token: entry.and_then(|e| e.text("sync-token")),
            sync_collection: entry
                .is_some_and(|e| dav::reports(e).iter().any(|r| r == "sync-collection")),
        })
    }

    /// A `REPORT` on `calendar` for `what`.
    async fn report(
        &self,
        calendar: &str,
        body: String,
        what: &str,
    ) -> BackendResult<(Vec<Entry>, Option<String>)> {
        let request = DavRequest::new("REPORT", self.url_of(calendar)?)
            .depth("1")
            .xml(body);
        let answer = self.send(request, what).await?;
        Self::entries(&answer, what)
    }

    /// Add the events of the resource `href` with `data` in `window` to
    /// `result`; one that does not read is left out with a log line.
    fn add_resource(
        &self,
        found: &Found,
        calendar: &str,
        href: &str,
        data: &str,
        window: CalendarWindow,
        result: &mut SyncResult,
    ) {
        let ctx = self.context(found, calendar, href);
        match ical::parse(data).and_then(|parsed| event::expand(&ctx, &parsed, window)) {
            Ok(expanded) => {
                result.upserts.extend(expanded.events);
                result.series.extend(expanded.series);
            }
            Err(why) => warn!(
                "[calendar] {}: skipping CalDAV resource {href} of {calendar}: {why:#}",
                self.account
            ),
        }
    }

    /// Read `hrefs` of `calendar` through `calendar-multiget` into `result`.
    /// Each one the cache may hold (`known`) is removed first, so a single
    /// event that became a series, or the reverse, leaves nothing behind;
    /// one gone meanwhile is removed.
    async fn read_changed(
        &self,
        found: &Found,
        calendar: &str,
        hrefs: Vec<String>,
        known: impl Fn(&str) -> bool,
        window: CalendarWindow,
        result: &mut SyncResult,
    ) -> BackendResult<()> {
        for batch in hrefs.chunks(MULTIGET_BATCH) {
            let (entries, _) = self
                .report(calendar, dav::calendar_multiget(batch), "calendar-multiget")
                .await?;
            for href in batch {
                let entry = entries.iter().find(|e| dav::same_href(&e.href, href));
                let data = entry.and_then(|e| e.text("calendar-data"));
                if known(href) || data.is_none() {
                    result.removed.push(href.clone());
                }
                if let Some(data) = data {
                    self.add_resource(found, calendar, href, &data, window, result);
                }
            }
        }
        Ok(())
    }

    /// A fresh baseline of `calendar` over `window`: one calendar-query with
    /// the data.
    async fn baseline(
        &self,
        found: &Found,
        calendar: &str,
        window: CalendarWindow,
        state: CalendarState,
    ) -> BackendResult<SyncResult> {
        let (entries, _) = self
            .report(
                calendar,
                dav::calendar_query(window.start, window.end, true),
                "calendar-query",
            )
            .await?;
        let mut result = SyncResult {
            full_resync: true,
            path: Some(PATH_QUERY.to_string()),
            ..Default::default()
        };
        let mut token = CaldavToken {
            ctag: state.ctag,
            sync_token: state.sync_token.filter(|_| state.sync_collection),
            etags: BTreeMap::new(),
        };
        for entry in &entries {
            let href = dav::path_of(&entry.href);
            if token.sync_token.is_none() {
                if let Some(etag) = entry.text("getetag") {
                    token.etags.insert(href.clone(), etag);
                }
            }
            if let Some(data) = entry.text("calendar-data") {
                self.add_resource(found, calendar, &href, &data, window, &mut result);
            }
        }
        result.token = Some(token.encode());
        Ok(result)
    }

    /// What changed since `token` by the window's etags.
    async fn by_etags(
        &self,
        found: &Found,
        calendar: &str,
        window: CalendarWindow,
        state: CalendarState,
        token: CaldavToken,
    ) -> BackendResult<SyncResult> {
        let (entries, _) = self
            .report(
                calendar,
                dav::calendar_query(window.start, window.end, false),
                "calendar-query",
            )
            .await?;
        let etags: BTreeMap<String, String> = entries
            .iter()
            .filter_map(|e| Some((dav::path_of(&e.href), e.text("getetag")?)))
            .collect();
        let mut result = SyncResult {
            path: Some(PATH_ETAGS.to_string()),
            ..Default::default()
        };
        result.removed = token
            .etags
            .keys()
            .filter(|href| !etags.contains_key(*href))
            .cloned()
            .collect();
        let changed: Vec<String> = etags
            .iter()
            .filter(|(href, etag)| token.etags.get(*href) != Some(*etag))
            .map(|(href, _)| href.clone())
            .collect();
        let known = |href: &str| token.etags.contains_key(href);
        self.read_changed(found, calendar, changed, known, window, &mut result)
            .await?;
        result.token = Some(
            CaldavToken {
                ctag: state.ctag,
                sync_token: None,
                etags,
            }
            .encode(),
        );
        Ok(result)
    }

    /// What changed since `sync_token` by sync-collection (RFC 6578);
    /// `None` when the server no longer takes the token. An answer the
    /// server cut short leaves the rest to the next sync.
    async fn by_collection(
        &self,
        found: &Found,
        calendar: &str,
        window: CalendarWindow,
        state: &CalendarState,
        sync_token: &str,
    ) -> BackendResult<Option<SyncResult>> {
        let request = DavRequest::new("REPORT", self.url_of(calendar)?)
            .depth("1")
            .xml(dav::sync_collection(sync_token));
        let answer = self.send(request, "sync-collection").await?;
        if matches!(answer.status, 403 | 409 | 412) {
            return Ok(None);
        }
        let (entries, next) = Self::entries(&answer, "sync-collection")?;
        let mut result = SyncResult {
            path: Some(PATH_SYNC.to_string()),
            ..Default::default()
        };
        let mut changed = Vec::new();
        let mut cut_short = false;
        for entry in entries {
            let href = dav::path_of(&entry.href);
            if dav::same_href(&href, calendar) {
                cut_short |= entry.status == Some(507);
                continue;
            }
            if entry.status == Some(404) {
                result.removed.push(href);
            } else {
                changed.push(href);
            }
        }
        // A sync-collection does not say whether a member is new, so each
        // is taken as one the cache may hold.
        self.read_changed(found, calendar, changed, |_| true, window, &mut result)
            .await?;
        // An answer cut short (RFC 6578 3.6) names the changes up to its
        // token only: the ctag is left out, so the next sync goes on from
        // the token rather than stopping at a ctag that has not moved.
        result.token = Some(
            CaldavToken {
                ctag: state.ctag.clone().filter(|_| !cut_short),
                sync_token: next.or_else(|| state.sync_token.clone()),
                etags: BTreeMap::new(),
            }
            .encode(),
        );
        Ok(Some(result))
    }

    /// The resource `href` as the server holds it, with its etag; `None`
    /// when it is gone.
    async fn get(&self, href: &str) -> BackendResult<Option<(Component, Option<String>)>> {
        let answer = self
            .send(DavRequest::new("GET", self.url_of(href)?), "GET")
            .await?;
        match answer.status {
            404 | 410 => Ok(None),
            200 => {
                let calendar = ical::parse(&answer.body)
                    .map_err(|e| anyhow!("unreadable calendar data at {href}: {e:#}"))?;
                Ok(Some((calendar, answer.etag())))
            }
            status => Err(CalendarBackendError::refused(
                status,
                format!("the CalDAV server answered the GET of {href} with HTTP {status}"),
            )),
        }
    }

    /// Put `calendar` at `href` over `etag`, answering the new etag when the
    /// server names one; `None` when someone changed it meanwhile (412). A
    /// `quiet` put asks the server to send nobody a reply for it
    /// (`Schedule-Reply: F`).
    async fn put(
        &self,
        href: &str,
        calendar: &Component,
        etag: Option<&str>,
        quiet: bool,
    ) -> BackendResult<Option<Option<String>>> {
        let mut request = DavRequest::new("PUT", self.url_of(href)?).calendar(calendar.to_ics());
        if let Some(etag) = etag {
            request = request.header("If-Match", etag);
        }
        if quiet {
            request = request.header("Schedule-Reply", "F");
        }
        let answer = self.send(request, "PUT").await?;
        match answer.status {
            200..=299 => Ok(Some(answer.etag())),
            412 => Ok(None),
            status => Err(CalendarBackendError::refused(
                status,
                format!(
                    "the CalDAV server refused the change to {href} with HTTP {status}{}",
                    refusal_detail(&answer)
                ),
            )),
        }
    }

    /// Read `href`, change it with `change`, and put it back over the etag
    /// it was read with, read again once when someone changed it meanwhile;
    /// the etag the put answered, or `None` when the resource is gone. A
    /// `quiet` edit is put with `Schedule-Reply: F`.
    async fn edit(
        &self,
        href: &str,
        quiet: bool,
        mut change: impl FnMut(&mut Component) -> BackendResult<()>,
    ) -> BackendResult<Option<Option<String>>> {
        for _ in 0..2 {
            let Some((mut calendar, etag)) = self.get(href).await? else {
                return Ok(None);
            };
            change(&mut calendar)?;
            if let Some(etag) = self.put(href, &calendar, etag.as_deref(), quiet).await? {
                return Ok(Some(etag));
            }
        }
        Err(anyhow!("{href} kept changing on the CalDAV server while mp wrote to it").into())
    }

    /// What the server holds at `href` after a write, as the engine keeps
    /// it: the occurrence `original`, the series, or the single event.
    async fn written(
        &self,
        found: &Found,
        calendar: &str,
        href: &str,
        original: Option<Original>,
    ) -> BackendResult<Written> {
        let (held, _) = self
            .get(href)
            .await?
            .ok_or_else(|| anyhow!("{href} is gone from the CalDAV server after the write"))?;
        let ctx = self.context(found, calendar, href);
        if let Some(original) = original {
            let event = event::occurrence_of(&ctx, &held, original)?
                .ok_or_else(|| anyhow!("{href} holds no occurrence {}", original.key()))?;
            return Ok(Written::Event(Box::new(event)));
        }
        let (master, _) = event::parts(&held);
        let master = master.ok_or_else(|| anyhow!("{href} holds no master event"))?;
        if event::repeats(master) {
            return Ok(Written::Series(Box::new(event::series_of(&ctx, master)?)));
        }
        Ok(Written::Event(Box::new(event::event_of(
            &ctx, master, href,
        )?)))
    }

    /// The calendar a resource path sits in: its parent collection.
    fn calendar_of_href(href: &str) -> String {
        match href.rfind('/') {
            Some(at) => href[..=at].to_string(),
            None => href.to_string(),
        }
    }

    /// The resource of the home's calendars that holds the event `uid`,
    /// with what it holds, by a `calendar-query` of each calendar.
    async fn held_by_uid(
        &self,
        found: &Found,
        uid: &str,
    ) -> BackendResult<Option<(String, Component)>> {
        for calendar in self.calendars(found).await? {
            let (entries, _) = self
                .report(&calendar.id, dav::uid_query(uid), "calendar-query")
                .await?;
            for entry in entries {
                let Some(data) = entry.text("calendar-data") else {
                    continue;
                };
                let Ok(held) = ical::parse(&data) else {
                    continue;
                };
                if held
                    .children("VEVENT")
                    .any(|part| part.value("UID") == Some(uid))
                {
                    return Ok(Some((dav::path_of(&entry.href), held)));
                }
            }
        }
        Ok(None)
    }

    /// The calendars of the home, for a lookup across them.
    async fn calendars(&self, found: &Found) -> BackendResult<Vec<Calendar>> {
        let request = DavRequest::new("PROPFIND", self.url_of(&found.home)?)
            .depth("1")
            .xml(dav::propfind(dav::CALENDAR_PROPS));
        let answer = self.send(request, "the calendar home's PROPFIND").await?;
        let (entries, _) = Self::entries(&answer, "the calendar home's PROPFIND")?;
        let default = entries
            .iter()
            .find_map(|entry| entry.href_in("schedule-default-calendar-URL"));
        let mut calendars: Vec<Calendar> = entries
            .iter()
            .filter_map(|e| self.calendar_of(found, e))
            .collect();
        let at = default
            .and_then(|default| {
                calendars
                    .iter()
                    .position(|c| dav::same_href(&c.id, &default))
            })
            .unwrap_or(0);
        if let Some(calendar) = calendars.get_mut(at) {
            calendar.is_default = true;
        }
        Ok(calendars)
    }
}

/// `#rrggbb` of a CalDAV colour (`#F57802FF` with its alpha, or `#f57802`).
fn color_of(color: &str) -> Option<String> {
    let hex = color.trim().strip_prefix('#')?;
    if !(hex.len() == 6 || hex.len() == 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", hex[..6].to_ascii_lowercase()))
}

/// The precondition a refusal names, when its body is a `DAV:error`.
fn refusal_detail(answer: &DavResponse) -> String {
    crate::calendar_backend::xml::parse(&answer.body)
        .ok()
        .filter(|root| root.name == "error")
        .and_then(|root| root.children.first().map(|c| format!(" ({})", c.name)))
        .unwrap_or_default()
}

/// What `calendar_sync::invite_event` looks an invitation mail of a CalDAV
/// account up under: the `UID` of its stored invitation `ics`, and, for a
/// mail about one occurrence, a second line with that occurrence's key (its
/// `RECURRENCE-ID` read in `host` as the backend reads it, the key of the
/// occurrence's event id); `None` for an invitation without a `UID`.
pub fn invite_key(ics: &[u8], host: Tz) -> Option<String> {
    let calendar = ical::parse(std::str::from_utf8(ics).ok()?).ok()?;
    let part = calendar.children("VEVENT").next()?;
    let uid = part.value("UID").filter(|uid| !uid.is_empty())?;
    Some(match event::original_of(part, host) {
        Some(original) => format!("{uid}\n{}", original.key()),
        None => uid.to_string(),
    })
}

/// The event id an invitation mail links to in the resource `held` at
/// `href`: the occurrence the mail names when the resource holds it (a
/// series that places it, or its override), else the resource's first
/// override when it holds no master (an invitation to some occurrences
/// only, whose overrides are all the cache holds of it), else the resource.
fn linked(held: &Component, href: String, occurrence: Option<Original>, host: Tz) -> EventId {
    let (master, overrides) = event::parts(held);
    let overridden = |original: Original| {
        overrides
            .iter()
            .any(|part| event::original_of(part, host) == Some(original))
    };
    let named =
        occurrence.filter(|original| master.is_some_and(event::repeats) || overridden(*original));
    let lone = || {
        master
            .is_none()
            .then(|| {
                overrides
                    .first()
                    .and_then(|part| event::original_of(part, host))
            })
            .flatten()
    };
    match named.or_else(lone) {
        Some(original) => event::occurrence_id(&href, &original.key()),
        None => href,
    }
}

/// Whether a change to `calendar`, or its removal, is one a scheduling
/// server tells somebody of: it invites anybody (an `ATTENDEE` on any of
/// its events) and is the copy the user `me` organizes, whose removal the
/// server sends the attendees as a cancellation whatever the request asks
/// (RFC 6638 3.2.1.3). An attendee's change to its own copy (its reminder,
/// its show-as) tells nobody (RFC 6638 3.2.2.3 schedules an attendee's
/// answer only), nor does its removal with `Schedule-Reply: F`.
fn tells_attendees(calendar: &Component, me: &Me) -> bool {
    calendar.children("VEVENT").any(|part| {
        part.prop("ATTENDEE").is_some()
            && part
                .prop("ORGANIZER")
                .and_then(ical::Property::address)
                .is_none_or(|organizer| me.is(&organizer))
    })
}

/// The busy blocks of a `VFREEBUSY` answer.
fn busy_items(calendar: &Component) -> Vec<ScheduleItem> {
    let mut items = Vec::new();
    for part in calendar.children("VFREEBUSY") {
        for line in part.props("FREEBUSY") {
            let status = match line.param("FBTYPE").map(str::to_ascii_uppercase).as_deref() {
                Some("FREE") => continue,
                Some("BUSY-TENTATIVE") => ShowAs::Tentative,
                Some("BUSY-UNAVAILABLE") => ShowAs::Oof,
                _ => ShowAs::Busy,
            };
            for period in line.value.split(',') {
                let Some((from, to)) = period.trim().split_once('/') else {
                    continue;
                };
                let Some(start) = ical::utc_of(from) else {
                    continue;
                };
                let end =
                    ical::utc_of(to).or_else(|| ical::duration(to).map(|length| start + length));
                if let Some(end) = end {
                    items.push(ScheduleItem {
                        start,
                        end,
                        status,
                        subject: None,
                        location: None,
                    });
                }
            }
        }
    }
    items
}

impl<F: DavFetch> CalendarBackend for CaldavCalendarBackend<F> {
    async fn list_calendars(&self) -> BackendResult<Vec<Calendar>> {
        let found = self.found().await?;
        self.calendars(&found).await
    }

    async fn sync_window(
        &self,
        calendar: &Calendar,
        window: CalendarWindow,
        token: Option<String>,
    ) -> BackendResult<SyncResult> {
        let found = self.found().await?;
        let id = calendar.id.as_str();
        let state = self.state(id).await?;
        let Some(token) = token.as_deref().and_then(CaldavToken::decode) else {
            return self.baseline(&found, id, window, state).await;
        };
        if state.ctag.is_some() && state.ctag == token.ctag {
            return Ok(SyncResult {
                token: Some(token.encode()),
                path: Some(PATH_CTAG.to_string()),
                ..Default::default()
            });
        }
        if let Some(sync_token) = token
            .sync_token
            .as_deref()
            .filter(|_| state.sync_collection)
        {
            return match self
                .by_collection(&found, id, window, &state, sync_token)
                .await?
            {
                Some(result) => Ok(result),
                None => {
                    info!(
                        "[calendar] {}: the CalDAV server no longer takes the sync token of {}; \
                         syncing the window afresh",
                        self.account, calendar.name
                    );
                    self.baseline(&found, id, window, state).await
                }
            };
        }
        if token.sync_token.is_some() {
            return self.baseline(&found, id, window, state).await;
        }
        self.by_etags(&found, id, window, state, token).await
    }

    async fn respond(
        &self,
        event: &str,
        response: Response,
        comment: Option<String>,
        send_response: bool,
        proposed: Option<ProposedTime>,
    ) -> BackendResult<()> {
        if proposed.is_some() {
            return Err(anyhow!(
                "mp does not propose a new time over CalDAV: no CalDAV server it was checked \
                 against honours a counter-proposal"
            )
            .into());
        }
        let found = self.found().await?;
        let mails = self.mails_itip(&found, send_response)?;
        let (href, key) = event::split_id(event);
        let original = key.and_then(Original::of_key);
        let now = Utc::now();
        let comment = comment.as_deref().map(str::trim).filter(|c| !c.is_empty());
        let mut reply = None;
        let done = self
            .edit(href, false, |calendar| {
                let answer = write::Answer {
                    response,
                    comment,
                    send: send_response,
                };
                write::answer(calendar, original, &found.me, answer, self.host, now)?;
                reply = mails
                    .then(|| {
                        itip::reply(calendar, original, &found.me, self.host, response, comment)
                    })
                    .transpose()?;
                Ok(())
            })
            .await?;
        if done.is_none() {
            return Err(anyhow!("the invitation is gone from the CalDAV server").into());
        }
        self.owe(reply.map(|message| OwedItip {
            message,
            dropped: false,
            once: None,
        }));
        Ok(())
    }

    async fn create_event(
        &self,
        calendar: &Calendar,
        input: &EventInput,
        transaction_id: &str,
    ) -> BackendResult<Written> {
        if input.online_meeting {
            return Err(anyhow!("a CalDAV calendar makes no online meeting").into());
        }
        let found = self.found().await?;
        let mails = self.mails_itip(&found, !input.attendees.is_empty())?;
        let name = write::resource_name(transaction_id);
        if name.is_empty() {
            return Err(anyhow!("the transaction id names no resource").into());
        }
        let folder = if calendar.id.ends_with('/') {
            calendar.id.clone()
        } else {
            format!("{}/", calendar.id)
        };
        let href = format!("{folder}{name}.ics");
        let host = input
            .zone
            .as_deref()
            .and_then(crate::calendar_model::parse_zone)
            .unwrap_or(self.host);
        let made = write::new_calendar(
            input,
            &name,
            transaction_id,
            found.me.address(),
            host,
            Utc::now(),
        )?;
        let mut invitation = mails
            .then(|| itip::request(&made, None, &found.me, self.host, true))
            .flatten();
        let request = DavRequest::new("PUT", self.url_of(&href)?)
            .header("If-None-Match", "*")
            .calendar(made.to_ics());
        let answer = self.send(request, "PUT").await?;
        let href = match answer.status {
            200..=299 => answer.header("Location").map(dav::path_of).unwrap_or(href),
            412 => {
                // A first try with this transaction id made the resource:
                // it is this create's, if its event carries the id.
                let (held, _) = self
                    .get(&href)
                    .await?
                    .ok_or_else(|| anyhow!("{href} exists and is gone again"))?;
                let (master, _) = event::parts(&held);
                if master.and_then(|m| m.value(event::TRANSACTION_PROPERTY)) != Some(transaction_id)
                {
                    return Err(anyhow!(
                        "{href} holds another event than the one transaction {transaction_id} \
                         made"
                    )
                    .into());
                }
                let made = self.written(&found, &calendar.id, &href, None).await?;
                if !made.is_as_asked(input) {
                    // The retry changed the form: the event becomes what it
                    // asks for, and the attendees are sent that version.
                    let patch = made.retry_patch(calendar, input)?;
                    return self.update_event(&calendar.id, &href, &patch).await;
                }
                // Owed again as the server holds it, under the same key, so
                // it goes out once whether or not the first try sent it.
                invitation = mails
                    .then(|| itip::request(&held, None, &found.me, self.host, true))
                    .flatten();
                href
            }
            status => {
                return Err(CalendarBackendError::refused(
                    status,
                    format!(
                        "the CalDAV server refused the new event with HTTP {status}{}",
                        refusal_detail(&answer)
                    ),
                ))
            }
        };
        self.owe(invitation.map(|message| OwedItip {
            message,
            dropped: false,
            once: Some(super::invitation_key(transaction_id)),
        }));
        self.written(&found, &calendar.id, &href, None).await
    }

    async fn update_event(
        &self,
        calendar: &str,
        event: &str,
        patch: &EventPatch,
    ) -> BackendResult<Written> {
        if patch.online_meeting == Some(true) {
            return Err(anyhow!("a CalDAV calendar makes no online meeting").into());
        }
        let found = self.found().await?;
        let (href, key) = event::split_id(event);
        let original = match key {
            Some(key) => {
                Some(Original::of_key(key).ok_or_else(|| anyhow!("{event} names no occurrence"))?)
            }
            None => None,
        };
        let adds_attendees = patch.attendees.as_ref().is_some_and(|a| !a.is_empty());
        let now = Utc::now();
        let mut owed = Vec::new();
        let written = self
            .edit(href, false, |held| {
                // The reminder and the show-as are the copy's own, whoever
                // organizes it.
                let tells =
                    !patch.only_own_copy() && (adds_attendees || tells_attendees(held, &found.me));
                let before = self.mails_itip(&found, tells)?.then(|| held.clone());
                match original {
                    Some(original) => {
                        write::patch_occurrence(held, original, patch, &found.me, self.host, now)?
                    }
                    None => write::patch_master(held, patch, &found.me, self.host, now)?,
                }
                owed = match &before {
                    Some(before) => itip::change(before, held, original, &found.me, self.host)?,
                    None => Vec::new(),
                };
                Ok(())
            })
            .await?;
        if written.is_none() {
            return Err(anyhow!("the event is gone from the CalDAV server").into());
        }
        self.owe(owed.into_iter().map(|(message, dropped)| OwedItip {
            message,
            dropped,
            once: None,
        }));
        let calendar = if calendar.is_empty() {
            Self::calendar_of_href(href)
        } else {
            calendar.to_string()
        };
        self.written(&found, &calendar, href, original).await
    }

    async fn cancel_event(&self, event: &str, comment: Option<String>) -> BackendResult<()> {
        let found = self.found().await?;
        let mails = self.mails_itip(&found, true)?;
        let (href, key) = event::split_id(event);
        let original = key.and_then(Original::of_key);
        let comment = comment.as_deref().map(str::trim).filter(|c| !c.is_empty());
        let now = Utc::now();
        if mails {
            return self
                .cancel_by_mail(&found, href, original, comment, now)
                .await;
        }
        let mut commented = None;
        if let Some(comment) = comment {
            let Some(etag) = self
                .edit(href, false, |held| {
                    Ok(write::comment_cancel(held, original, comment, self.host)?)
                })
                .await?
            else {
                return Ok(());
            };
            commented = Some(etag);
        }
        match original {
            Some(original) => {
                self.edit(href, false, |held| {
                    write::exclude(held, original, &found.me, self.host, now);
                    Ok(())
                })
                .await?;
            }
            None => {
                let etag = match commented {
                    Some(etag) => etag,
                    None => match self.get(href).await? {
                        Some((_, etag)) => etag,
                        None => return Ok(()),
                    },
                };
                let mut request = DavRequest::new("DELETE", self.url_of(href)?);
                if let Some(etag) = etag {
                    request = request.header("If-Match", etag);
                }
                let answer = self.send(request, "DELETE").await?;
                if !(answer.ok() || matches!(answer.status, 404 | 410)) {
                    return Err(CalendarBackendError::refused(
                        answer.status,
                        format!(
                            "the CalDAV server refused to remove {href} with HTTP {}",
                            answer.status
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    async fn delete_event(&self, event: &str) -> BackendResult<()> {
        let found = self.found().await?;
        let (href, key) = event::split_id(event);
        let quiet = |held: &Component| -> BackendResult<()> {
            if found.auto_schedule && tells_attendees(held, &found.me) {
                return Err(anyhow!(
                    "the CalDAV server tells the attendees of a meeting you organize when it is \
                     removed, whatever mp asks, so mp cannot delete it without telling them; \
                     cancel it, which tells them"
                )
                .into());
            }
            Ok(())
        };
        if let Some(original) = key.and_then(Original::of_key) {
            let now = Utc::now();
            self.edit(href, true, |held| {
                quiet(held)?;
                write::exclude(held, original, &found.me, self.host, now);
                Ok(())
            })
            .await?;
            return Ok(());
        }
        let Some((held, etag)) = self.get(href).await? else {
            return Ok(());
        };
        quiet(&held)?;
        let mut request =
            DavRequest::new("DELETE", self.url_of(href)?).header("Schedule-Reply", "F");
        if let Some(etag) = etag {
            request = request.header("If-Match", etag);
        }
        let answer = self.send(request, "DELETE").await?;
        if answer.ok() || matches!(answer.status, 404 | 410) {
            return Ok(());
        }
        Err(CalendarBackendError::refused(
            answer.status,
            format!(
                "the CalDAV server refused to delete {href} with HTTP {}",
                answer.status
            ),
        ))
    }

    /// A CalDAV account reminds from mp: [`FEATURES`] leaves the server's
    /// reminders out, so the engine never asks.
    async fn dismiss_reminder(&self, _event: &str) -> BackendResult<()> {
        Err(anyhow!("a CalDAV calendar keeps its reminders in mp").into())
    }

    async fn snooze_reminder(&self, _event: &str, _until: DateTime<Utc>) -> BackendResult<()> {
        Err(anyhow!("a CalDAV calendar keeps its reminders in mp").into())
    }

    async fn free_busy(&self, query: &FreeBusyQuery) -> BackendResult<Vec<Schedule>> {
        let found = self.found().await?;
        let outbox = found.outbox.as_deref().ok_or_else(|| {
            anyhow!("the CalDAV server names no schedule outbox, so it answers no free/busy")
        })?;
        let organizer = found
            .me
            .address()
            .ok_or_else(|| anyhow!("the CalDAV server names no address for the user"))?;
        let now = Utc::now();
        let attendees: String = query
            .addresses
            .iter()
            .map(|address| format!("ATTENDEE:mailto:{address}\r\n"))
            .collect();
        let body = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:{}\r\nMETHOD:REQUEST\r\n\
             BEGIN:VFREEBUSY\r\nUID:{}\r\nDTSTAMP:{}\r\nDTSTART:{}\r\nDTEND:{}\r\n\
             ORGANIZER:mailto:{organizer}\r\n{attendees}END:VFREEBUSY\r\nEND:VCALENDAR\r\n",
            write::PRODID,
            format_args!("mp-freebusy-{}", now.timestamp_micros()),
            ical::utc_value(now),
            ical::utc_value(query.window.start),
            ical::utc_value(query.window.end),
        );
        let request = DavRequest::new("POST", self.url_of(outbox)?).calendar(body);
        let answer = self.send(request, "the free/busy request").await?;
        if !answer.ok() {
            return Err(CalendarBackendError::refused(
                answer.status,
                format!(
                    "the CalDAV server answered the free/busy request with HTTP {}",
                    answer.status
                ),
            ));
        }
        let root = crate::calendar_backend::xml::parse(&answer.body)
            .map_err(|e| anyhow!("unreadable free/busy answer: {e:#}"))?;
        let mut schedules = Vec::with_capacity(query.addresses.len());
        for address in &query.addresses {
            let response = root.children_named("response").find(|response| {
                response
                    .at(&["recipient", "href"])
                    .map(|href| href.text.trim())
                    .and_then(|href| href.split_once(':').map(|(_, rest)| rest))
                    .is_some_and(|recipient| recipient.eq_ignore_ascii_case(address))
            });
            let Some(response) = response else {
                schedules.push(Schedule::unavailable(
                    address,
                    "the CalDAV server answered nothing for this address",
                ));
                continue;
            };
            let status = response.text_of("request-status").unwrap_or("");
            if !status.starts_with("2.") {
                schedules.push(Schedule::unavailable(address, status.to_string()));
                continue;
            }
            let items = response
                .text_of("calendar-data")
                .and_then(|data| ical::parse(data).ok())
                .map(|calendar| busy_items(&calendar))
                .unwrap_or_default();
            schedules.push(Schedule::from_items(address, items, query));
        }
        Ok(schedules)
    }

    fn take_owed(&self) -> Vec<OwedItip> {
        std::mem::take(
            &mut *self
                .owed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    /// The event an invitation mail stands for, by the key [`invite_key`]
    /// reads from its stored invitation: a CalDAV account's mail comes over
    /// IMAP, so `calendar_sync::invite_event` asks under the invitation's
    /// `UID` and, for a mail about one occurrence, its `RECURRENCE-ID`.
    /// Every calendar of the home is asked for the `UID`, and the mail links
    /// to the occurrence it names, or to the resource's only occurrence when
    /// the resource holds overrides alone, as Graph and EWS link to it.
    async fn event_for_message(&self, key: &str) -> BackendResult<Option<EventId>> {
        let (uid, occurrence) = match key.split_once('\n') {
            Some((uid, occurrence)) => (uid.trim(), Original::of_key(occurrence.trim())),
            None => (key.trim(), None),
        };
        if uid.is_empty() {
            return Ok(None);
        }
        let found = self.found().await?;
        Ok(self
            .held_by_uid(&found, uid)
            .await?
            .map(|(href, held)| linked(&held, href, occurrence, self.host)))
    }

    /// A server that does not schedule never sees the iTIP messages, which
    /// come by mail.
    async fn leaves_scheduling(&self) -> BackendResult<bool> {
        Ok(!self.found().await?.auto_schedule)
    }

    /// The reply written into the copy its `UID` finds when that copy
    /// takes it ([`write::take_reply`]), over the etag a fresh read gives,
    /// and asking the server not to reply, as nothing should go out.
    async fn apply_reply(&self, ics: &[u8], sender: &str) -> BackendResult<bool> {
        let found = self.found().await?;
        if found.auto_schedule {
            return Ok(false);
        }
        let Some(reply) = write::MailedReply::of(ics, sender, self.host) else {
            return Ok(false);
        };
        let Some((href, mut held)) = self.held_by_uid(&found, &reply.uid).await? else {
            return Ok(false);
        };
        if !write::take_reply(&mut held, &reply, &found.me, self.host) {
            return Ok(false);
        }
        let mut taken = false;
        self.edit(&href, true, |held| {
            taken = write::take_reply(held, &reply, &found.me, self.host);
            Ok(())
        })
        .await?;
        Ok(taken)
    }

    /// The change written into the copy its `UID` finds when that copy
    /// takes it ([`write::take_organizer_change`]), its sender checked
    /// against that copy, as for a reply.
    async fn apply_organizer_change(&self, ics: &[u8], sender: &str) -> BackendResult<bool> {
        let found = self.found().await?;
        if found.auto_schedule {
            return Ok(false);
        }
        let Some(change) = write::MailedChange::of(ics, sender, self.host) else {
            return Ok(false);
        };
        let Some((href, mut held)) = self.held_by_uid(&found, &change.uid).await? else {
            return Ok(false);
        };
        if !write::take_organizer_change(&mut held, &change, &found.me, self.host) {
            return Ok(false);
        }
        let mut taken = false;
        self.edit(&href, true, |held| {
            taken = write::take_organizer_change(held, &change, &found.me, self.host);
            Ok(())
        })
        .await?;
        Ok(taken)
    }
}

#[cfg(test)]
mod tests;
