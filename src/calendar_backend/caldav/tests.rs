//! The backend against a CalDAV server held in memory: discovery and the
//! home's listing answer with Zimbra's own answers (`tests/fixtures/caldav`),
//! and the calendar holds resources by path with an etag each and a ctag
//! that moves with every write, as Zimbra's does.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use chrono::TimeZone;

use super::dav::{DavFetch, DavFetchError, DavRequest, DavResponse};
use super::*;
use crate::calendar_model::{AttendeeRole, EventKind, EventTime, Frequency, OwnResponse, ShowAs};
use crate::calendar_write::AttendeeInput;

const ROOT: &str = include_str!("../../../tests/fixtures/caldav/propfind_root.xml");
const PRINCIPAL: &str = include_str!("../../../tests/fixtures/caldav/propfind_principal.xml");
const HOME: &str = include_str!("../../../tests/fixtures/caldav/propfind_home.xml");
const OUTBOX: &str = include_str!("../../../tests/fixtures/caldav/outbox_freebusy.xml");
const REFUSED_SYNC: &str =
    include_str!("../../../tests/fixtures/caldav/sync_collection_refused.xml");

const BASE: &str = "https://zimbra1.mail.ovh.net/";
const CAL: &str = "/dav/assistant%40mailypoppins.com/Calendar/";

/// What the server holds and how it behaves.
#[derive(Default)]
struct State {
    /// Path to etag number and calendar data.
    resources: BTreeMap<String, (u32, String)>,
    ctag: u32,
    /// Sync-collection offered, with its token history: the token number
    /// and the path each write touched.
    sync_collection: bool,
    changes: Vec<(u32, String)>,
    /// The most members one sync-collection answer names before it is cut
    /// short with a 507 on the collection (RFC 6578 3.6).
    sync_limit: Option<usize>,
    /// The status a sync-collection with a token answers (the token is
    /// taken when 0).
    sync_status: u16,
    /// How many of the next puts over an etag find the resource changed
    /// meanwhile by someone else, who sets its LOCATION.
    races: usize,
    /// `calendar-auto-schedule` left out of the `DAV` header.
    no_auto_schedule: bool,
    /// The status of the PROPFIND on the configured URL (207 when 0).
    root_status: u16,
    /// Every request a 401.
    refuse: bool,
    /// The principal names its calendar home on this other host, as
    /// iCloud names a partition's.
    home_host: Option<&'static str>,
    /// The principal names no schedule outbox, as Radicale's does.
    no_outbox: bool,
    sent: Vec<DavRequest>,
}

#[derive(Clone, Default)]
struct Server(Arc<Mutex<State>>);

impl Server {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn put(&self, name: &str, ics: &str) -> String {
        let path = format!("{CAL}{name}");
        let mut state = self.state();
        state.ctag += 1;
        let etag = state.ctag;
        state
            .resources
            .insert(path.clone(), (etag, ics.to_string()));
        state.changes.push((etag, path.clone()));
        path
    }

    fn remove(&self, path: &str) {
        let mut state = self.state();
        state.ctag += 1;
        let tag = state.ctag;
        state.resources.remove(path);
        state.changes.push((tag, path.to_string()));
    }

    fn sent(&self) -> Vec<DavRequest> {
        self.state().sent.clone()
    }

    fn sent_since(&self, from: usize) -> Vec<String> {
        self.sent()[from..]
            .iter()
            .map(|r| format!("{} {}", r.method, dav::path_of(&r.url)))
            .collect()
    }

    fn ics(&self, path: &str) -> String {
        self.state().resources[path].1.clone()
    }
}

fn answer(status: u16, body: impl Into<String>) -> DavResponse {
    DavResponse {
        url: String::new(),
        status,
        headers: Vec::new(),
        body: body.into(),
    }
}

/// One `response` of a generated multi-status.
fn entry(href: &str, props: &str) -> String {
    format!(
        "<d:response><d:href>{href}</d:href><d:propstat><d:status>HTTP/1.1 200 OK</d:status>\
         <d:prop>{props}</d:prop></d:propstat></d:response>"
    )
}

fn multi(entries: &str, extra: &str) -> String {
    format!(
        "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" \
         xmlns:c=\"urn:ietf:params:xml:ns:caldav\" xmlns:cs=\"http://calendarserver.org/ns/\">\
         {entries}{extra}</d:multistatus>"
    )
}

fn data_entry(path: &str, etag: u32, ics: Option<&str>) -> String {
    let data = ics
        .map(|ics| {
            format!(
                "<c:calendar-data>{}</c:calendar-data>",
                crate::calendar_backend::xml::escape(ics)
            )
        })
        .unwrap_or_default();
    entry(path, &format!("<d:getetag>\"{etag}\"</d:getetag>{data}"))
}

impl State {
    fn answer(&mut self, request: &DavRequest) -> DavResponse {
        let path = dav::path_of(&request.url);
        let body = request.body.as_ref().map(|(_, b)| b.as_str()).unwrap_or("");
        let header = |name: &str| {
            request
                .headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        match (request.method, path.as_str()) {
            ("PROPFIND", "/") if self.root_status != 0 => answer(self.root_status, ""),
            ("PROPFIND", "/" | "/.well-known/caldav") => answer(207, ROOT),
            ("PROPFIND", "/principals/users/assistant%40mailypoppins.com/") => match self.home_host
            {
                Some(host) => answer(
                    207,
                    PRINCIPAL.replace(
                        "<D:href>/dav/assistant%40mailypoppins.com/</D:href>",
                        &format!(
                            "<D:href>https://{host}/dav/assistant%40mailypoppins.com/</D:href>"
                        ),
                    ),
                ),
                None if self.no_outbox => {
                    let (before, rest) = PRINCIPAL.split_once("<C:schedule-outbox-URL").unwrap();
                    let (_, after) = rest.split_once("</C:schedule-outbox-URL>").unwrap();
                    answer(207, format!("{before}{after}"))
                }
                None => answer(207, PRINCIPAL),
            },
            ("PROPFIND", "/dav/assistant%40mailypoppins.com/") => answer(207, HOME),
            ("PROPFIND", CAL) => {
                let sync = if self.sync_collection {
                    format!(
                        "<d:sync-token>tok-{}</d:sync-token><d:supported-report-set>\
                         <d:supported-report><d:report><c:calendar-query/></d:report>\
                         </d:supported-report><d:supported-report><d:report>\
                         <d:sync-collection/></d:report></d:supported-report>\
                         </d:supported-report-set>",
                        self.ctag
                    )
                } else {
                    String::new()
                };
                let props = format!("<cs:getctag>1-{}</cs:getctag>{sync}", self.ctag);
                answer(207, multi(&entry(CAL, &props), ""))
            }
            ("REPORT", CAL) if body.contains("sync-collection") => {
                if !self.sync_collection {
                    return answer(403, REFUSED_SYNC);
                }
                if self.sync_status != 0 && body.contains("tok-") {
                    return answer(self.sync_status, REFUSED_SYNC);
                }
                let from: u32 = body
                    .split("tok-")
                    .nth(1)
                    .and_then(|rest| rest.split('<').next())
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                let mut touched: Vec<(u32, &String)> = self
                    .changes
                    .iter()
                    .filter(|(tag, _)| *tag > from)
                    .map(|(tag, path)| (*tag, path))
                    .collect();
                touched.dedup_by(|a, b| a.1 == b.1);
                let mut token = self.ctag;
                let mut cut = String::new();
                if let Some(limit) = self.sync_limit.filter(|limit| touched.len() > *limit) {
                    touched.truncate(limit);
                    token = touched.last().map_or(from, |(tag, _)| *tag);
                    cut = format!(
                        "<d:response><d:href>{CAL}</d:href>\
                         <d:status>HTTP/1.1 507 Insufficient Storage</d:status></d:response>"
                    );
                }
                let entries: String = touched
                    .iter()
                    .map(|(_, path)| match self.resources.get(*path) {
                        Some((etag, _)) => data_entry(path, *etag, None),
                        None => format!(
                            "<d:response><d:href>{path}</d:href>\
                             <d:status>HTTP/1.1 404 Not Found</d:status></d:response>"
                        ),
                    })
                    .collect();
                answer(
                    207,
                    multi(
                        &format!("{entries}{cut}"),
                        &format!("<d:sync-token>tok-{token}</d:sync-token>"),
                    ),
                )
            }
            ("REPORT", CAL) if body.contains("calendar-multiget") => {
                let tree = crate::calendar_backend::xml::parse(body).unwrap();
                let entries: String = tree
                    .children_named("href")
                    .filter_map(|href| {
                        let (etag, ics) = self.resources.get(href.text.trim())?;
                        Some(data_entry(href.text.trim(), *etag, Some(ics)))
                    })
                    .collect();
                answer(207, multi(&entries, ""))
            }
            ("REPORT", CAL) => {
                let data = body.contains("calendar-data");
                let uid = body
                    .split("<c:text-match collation=\"i;octet\">")
                    .nth(1)
                    .and_then(|rest| rest.split('<').next());
                let entries: String = self
                    .resources
                    .iter()
                    // A text-match is a substring match unless it says otherwise.
                    .filter(|(_, (_, ics))| uid.is_none_or(|uid| ics.contains(uid)))
                    .map(|(path, (etag, ics))| {
                        data_entry(path, *etag, data.then_some(ics.as_str()))
                    })
                    .collect();
                answer(207, multi(&entries, ""))
            }
            ("GET", _) => match self.resources.get(&path) {
                Some((etag, ics)) => DavResponse {
                    headers: vec![("ETag".into(), format!("\"{etag}\""))],
                    ..answer(200, ics.clone())
                },
                None => answer(404, ""),
            },
            ("PUT", _) => {
                let held = self
                    .resources
                    .get(&path)
                    .map(|(etag, _)| format!("\"{etag}\""));
                if header("If-None-Match") == Some("*") && held.is_some() {
                    return answer(412, "");
                }
                if let Some(wanted) = header("If-Match") {
                    if self.races > 0 {
                        self.races -= 1;
                        let (_, ics) = self.resources[&path].clone();
                        let changed = ics.replacen(
                            "END:VEVENT",
                            &format!("LOCATION:changed meanwhile {}\r\nEND:VEVENT", self.races),
                            1,
                        );
                        self.ctag += 1;
                        let etag = self.ctag;
                        self.resources.insert(path.clone(), (etag, changed));
                        self.changes.push((etag, path));
                        return answer(412, "");
                    }
                    if held.as_deref() != Some(wanted) {
                        return answer(412, "");
                    }
                }
                self.ctag += 1;
                let etag = self.ctag;
                self.resources
                    .insert(path.clone(), (etag, body.to_string()));
                self.changes.push((etag, path));
                DavResponse {
                    headers: vec![("ETag".into(), format!("\"{etag}\""))],
                    ..answer(if held.is_some() { 204 } else { 201 }, "")
                }
            }
            ("DELETE", _) => {
                if self.resources.remove(&path).is_none() {
                    return answer(404, "");
                }
                self.ctag += 1;
                let tag = self.ctag;
                self.changes.push((tag, path));
                answer(204, "")
            }
            ("POST", "/dav/assistant%40mailypoppins.com/Sent/") => answer(200, OUTBOX),
            ("OPTIONS", _) => answer(200, ""),
            _ => answer(404, ""),
        }
    }
}

impl DavFetch for Server {
    async fn send(&self, request: DavRequest) -> Result<DavResponse, DavFetchError> {
        let mut state = self.state();
        state.sent.push(request.clone());
        if state.refuse {
            return Err(DavFetchError::LoginRefused(
                "CalDAV login failed: HTTP 401 for assistant@mailypoppins.com".into(),
            ));
        }
        let mut answer = state.answer(&request);
        answer.url = request.url.clone();
        let mut dav = "1, 2, 3, access-control, calendar-access".to_string();
        if !state.no_auto_schedule {
            dav.push_str(", calendar-auto-schedule");
        }
        answer.headers.push(("DAV".into(), dav));
        Ok(answer)
    }
}

fn login() -> CaldavLogin {
    CaldavLogin {
        url: BASE.into(),
        host: "zimbra1.mail.ovh.net".into(),
        username: "assistant@mailypoppins.com".into(),
        password_from: PasswordSource::Imap,
    }
}

fn backend(server: &Server) -> CaldavCalendarBackend<Server> {
    CaldavCalendarBackend::with_fetch("assistant", &login(), server.clone()).in_zone(chrono_tz::UTC)
}

fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap()
}

fn window() -> CalendarWindow {
    CalendarWindow {
        start: at(2026, 11, 1, 0, 0),
        end: at(2027, 12, 1, 0, 0),
    }
}

fn single(uid: &str, summary: &str, day: u32) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:test\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
         SUMMARY:{summary}\r\nDTSTART:202612{day:02}T020000Z\r\nDTEND:202612{day:02}T023000Z\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn meeting(uid: &str, rule: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:test\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
         SUMMARY:mp test meeting\r\nDTSTART:20261222T020000Z\r\nDTEND:20261222T023000Z\r\n\
         {rule}SEQUENCE:0\r\nORGANIZER:mailto:assistant@mailypoppins.com\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:info@mailypoppins.com\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

fn invitation(uid: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:test\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
         SUMMARY:their meeting\r\nDTSTART:20261222T020000Z\r\nDTEND:20261222T023000Z\r\n\
         ORGANIZER;CN=Info:mailto:info@mailypoppins.com\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:assistant@mailypoppins.com\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

async fn calendar(backend: &CaldavCalendarBackend<Server>) -> Calendar {
    backend.list_calendars().await.unwrap().remove(0)
}

/// Discovery goes from the server's URL to the principal and its calendar
/// home, and the listing keeps the collections that hold events: Zimbra's
/// Calendar, not its Tasks, Inbox or Sent, with its colour as `#rrggbb`.
#[tokio::test]
async fn discovery_finds_the_home_and_lists_its_event_calendars() {
    let server = Server::default();
    let calendars = backend(&server).list_calendars().await.unwrap();
    assert_eq!(
        calendars,
        [Calendar {
            account: "assistant".into(),
            id: CAL.into(),
            name: "Calendar".into(),
            color: Some("#f57802".into()),
            is_default: true,
            can_edit: true,
            visible: true,
            online_meeting_providers: Vec::new(),
            offers_free_busy: true,
        }]
    );
    let asked: Vec<(String, Option<&str>)> = server
        .sent()
        .iter()
        .map(|r| (format!("{} {}", r.method, dav::path_of(&r.url)), r.depth))
        .collect();
    assert_eq!(
        asked,
        [
            ("PROPFIND /".to_string(), Some("0")),
            (
                "PROPFIND /principals/users/assistant%40mailypoppins.com/".to_string(),
                Some("0")
            ),
            (
                "PROPFIND /dav/assistant%40mailypoppins.com/".to_string(),
                Some("1")
            ),
        ]
    );
}

/// A configured URL that names nothing CalDAV reads is followed by the
/// well-known path (RFC 6764).
#[tokio::test]
async fn the_well_known_path_follows_a_url_that_names_nothing() {
    let server = Server::default();
    server.state().root_status = 404;
    let calendars = backend(&server).list_calendars().await.unwrap();
    assert_eq!(calendars.len(), 1);
    assert_eq!(
        server.sent_since(0)[..2],
        ["PROPFIND /", "PROPFIND /.well-known/caldav"]
    );
}

/// A calendar home on another host than the configured URL's is refused
/// with the host to configure: the password goes to the configured host
/// only, and asking that host for the home's path would answer 404s.
#[tokio::test]
async fn a_calendar_home_on_another_host_is_refused_with_its_host() {
    let server = Server::default();
    server.state().home_host = Some("p52-caldav.icloud.com");
    let err = backend(&server)
        .list_calendars()
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("p52-caldav.icloud.com") && err.contains("[accounts.caldav] url"),
        "{err}"
    );
    assert!(
        server
            .sent()
            .iter()
            .all(|r| !dav::same_href(&r.url, "/dav/assistant%40mailypoppins.com/")),
        "{:?}",
        server.sent_since(0)
    );
}

/// A baseline reads the window in one calendar-query with the data; a sync
/// whose ctag has not moved asks nothing more of the calendar.
#[tokio::test]
async fn a_baseline_reads_the_window_and_an_unmoved_ctag_reads_nothing() {
    let server = Server::default();
    server.put("a.ics", &single("a", "mp test a", 22));
    server.put(
        "old.ics",
        &single("old", "before the window", 1).replace("202612", "202601"),
    );
    let backend = backend(&server);
    let calendar = calendar(&backend).await;
    let first = backend
        .sync_window(&calendar, window(), None)
        .await
        .unwrap();
    assert!(first.full_resync);
    let ids: Vec<&str> = first.upserts.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, [format!("{CAL}a.ics")]);
    assert_eq!(first.upserts[0].summary, "mp test a");
    let sent = server.sent().len();
    let second = backend
        .sync_window(&calendar, window(), first.token.clone())
        .await
        .unwrap();
    assert!(!second.full_resync);
    assert!(second.upserts.is_empty() && second.removed.is_empty());
    assert_eq!(second.token, first.token);
    assert_eq!(server.sent_since(sent), [format!("PROPFIND {CAL}")]);
}

/// A moved ctag lists the window's etags and reads only what changed: a new
/// resource and a changed one through one multiget, a deleted one removed,
/// and a changed one removed first, so one that became a series leaves no
/// single event behind.
#[tokio::test]
async fn a_moved_ctag_reads_only_the_changed_resources() {
    let server = Server::default();
    let kept = server.put("kept.ics", &single("kept", "kept", 22));
    let changed = server.put("changed.ics", &single("changed", "before", 23));
    let gone = server.put("gone.ics", &single("gone", "gone", 24));
    let backend = backend(&server);
    let calendar = calendar(&backend).await;
    let first = backend
        .sync_window(&calendar, window(), None)
        .await
        .unwrap();
    server.put(
        "changed.ics",
        &meeting("changed", "RRULE:FREQ=DAILY;COUNT=2\r\n"),
    );
    let added = server.put("added.ics", &single("added", "added", 25));
    server.remove(&gone);
    let sent = server.sent().len();
    let next = backend
        .sync_window(&calendar, window(), first.token)
        .await
        .unwrap();
    assert!(!next.full_resync);
    let mut removed = next.removed.clone();
    removed.sort();
    assert_eq!(removed, [changed.clone(), gone]);
    let mut ids: Vec<&str> = next.upserts.iter().map(|e| e.id.as_str()).collect();
    ids.sort();
    assert_eq!(
        ids,
        [
            added.as_str(),
            &format!("{changed}#20261222T020000Z"),
            &format!("{changed}#20261223T020000Z"),
        ]
    );
    assert_eq!(next.series.len(), 1);
    assert_eq!(next.series[0].master_id, changed);
    let multiget = &server.sent()[sent + 2];
    let body = &multiget.body.as_ref().unwrap().1;
    assert!(body.contains("calendar-multiget"));
    assert!(body.contains(&added) && body.contains(&changed) && !body.contains(&kept));
    assert_eq!(server.sent().len(), sent + 3);
}

/// A server that offers sync-collection is followed by its token: only the
/// resources it names are read, a 404 among them removed.
#[tokio::test]
async fn sync_collection_is_followed_where_the_server_offers_it() {
    let server = Server::default();
    server.state().sync_collection = true;
    let gone = server.put("gone.ics", &single("gone", "gone", 22));
    let backend = backend(&server);
    let calendar = calendar(&backend).await;
    let first = backend
        .sync_window(&calendar, window(), None)
        .await
        .unwrap();
    let added = server.put("added.ics", &single("added", "added", 25));
    server.remove(&gone);
    let sent = server.sent().len();
    let next = backend
        .sync_window(&calendar, window(), first.token)
        .await
        .unwrap();
    assert_eq!(next.path.as_deref(), Some("sync-collection"));
    assert!(next.removed.contains(&gone));
    assert_eq!(next.upserts.len(), 1);
    assert_eq!(next.upserts[0].id, added);
    let report = &server.sent()[sent + 1];
    assert!(report
        .body
        .as_ref()
        .unwrap()
        .1
        .contains("<d:sync-token>tok-"));
}

/// A sync-collection answer the server cut short (a 507 on the collection,
/// RFC 6578 3.6) hands over a token from part of the way, and the next
/// sync goes on from it though the ctag has not moved since, until the
/// server names every change.
#[tokio::test]
async fn a_truncated_sync_collection_goes_on_at_the_next_sync() {
    let server = Server::default();
    server.state().sync_collection = true;
    let backend = backend(&server);
    let calendar = calendar(&backend).await;
    let first = backend
        .sync_window(&calendar, window(), None)
        .await
        .unwrap();
    let a = server.put("a.ics", &single("a", "a", 22));
    let b = server.put("b.ics", &single("b", "b", 23));
    server.state().sync_limit = Some(1);
    let next = backend
        .sync_window(&calendar, window(), first.token)
        .await
        .unwrap();
    let ids: Vec<&str> = next.upserts.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, [a.as_str()]);
    let rest = backend
        .sync_window(&calendar, window(), next.token)
        .await
        .unwrap();
    assert_eq!(rest.path.as_deref(), Some("sync-collection"));
    let ids: Vec<&str> = rest.upserts.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, [b.as_str()]);
    let settled = backend
        .sync_window(&calendar, window(), rest.token)
        .await
        .unwrap();
    assert_eq!(settled.path.as_deref(), Some("ctag"));
}

/// A server that no longer takes the sync token (403 with its
/// `valid-sync-token` precondition, RFC 6578 3.2) is synced afresh: a
/// baseline over the window.
#[tokio::test]
async fn a_refused_sync_token_falls_back_to_a_baseline() {
    let server = Server::default();
    server.state().sync_collection = true;
    server.put("a.ics", &single("a", "a", 22));
    let backend = backend(&server);
    let calendar = calendar(&backend).await;
    let first = backend
        .sync_window(&calendar, window(), None)
        .await
        .unwrap();
    server.put("b.ics", &single("b", "b", 23));
    server.state().sync_status = 403;
    let next = backend
        .sync_window(&calendar, window(), first.token)
        .await
        .unwrap();
    assert!(next.full_resync);
    assert_eq!(next.path.as_deref(), Some("calendar-query"));
    assert_eq!(next.upserts.len(), 2);
}

/// A create puts a new resource named by the transaction id, refusing to
/// overwrite one, and answers what the server holds; a retry with the same
/// id finds the first one instead of making a second.
#[tokio::test]
async fn a_create_cannot_be_duplicated_by_its_retry() {
    let server = Server::default();
    let backend = backend(&server);
    let calendar = calendar(&backend).await;
    let mut input = EventInput::new(
        "mp test create",
        EventTime::timed(
            at(2026, 12, 22, 2, 0),
            at(2026, 12, 22, 2, 30),
            "Europe/Berlin",
        )
        .unwrap(),
    );
    input.attendees = vec![AttendeeInput {
        email: "info@mailypoppins.com".into(),
        name: None,
        role: AttendeeRole::Required,
    }];
    let Written::Event(event) = backend
        .create_event(&calendar, &input, "tx 1")
        .await
        .unwrap()
    else {
        panic!("a single event");
    };
    let path = format!("{CAL}tx_201.ics");
    assert_eq!(event.id, path);
    assert_eq!(event.uid, "tx_201");
    assert_eq!(event.transaction_id.as_deref(), Some("tx 1"));
    assert!(event.is_organizer);
    assert_eq!(event.attendees[0].email, "info@mailypoppins.com");
    let put = server
        .sent()
        .into_iter()
        .find(|r| r.method == "PUT")
        .unwrap();
    assert_eq!(dav::path_of(&put.url), path);
    assert!(put.headers.contains(&("If-None-Match", "*".to_string())));
    let Written::Event(again) = backend
        .create_event(&calendar, &input, "tx 1")
        .await
        .unwrap()
    else {
        panic!("a single event");
    };
    assert_eq!(again.id, event.id);
    assert_eq!(server.state().resources.len(), 1);
}

/// Two creates whose transaction ids differ never share a resource, and a
/// create whose resource holds an event another transaction made refuses
/// to adopt it: the retry finds its own event by its transaction id.
#[tokio::test]
async fn a_create_adopts_only_the_event_of_its_own_transaction() {
    let server = Server::default();
    let backend = backend(&server);
    let calendar = calendar(&backend).await;
    let input = EventInput::new(
        "mp test create",
        EventTime::timed(at(2026, 12, 22, 2, 0), at(2026, 12, 22, 2, 30), "UTC").unwrap(),
    );
    let mut ids = Vec::new();
    for transaction in ["tx 1", "tx-1"] {
        let Written::Event(event) = backend
            .create_event(&calendar, &input, transaction)
            .await
            .unwrap()
        else {
            panic!("a single event");
        };
        assert_eq!(event.transaction_id.as_deref(), Some(transaction));
        ids.push(event.id);
    }
    assert_ne!(ids[0], ids[1]);
    assert_eq!(server.state().resources.len(), 2);

    let name = write::resource_name("tx-9");
    server.put(
        &format!("{name}.ics"),
        &single(&name, "another transaction's", 23).replace(
            "END:VEVENT",
            "X-MAILYPOPPINS-TRANSACTION:someone else\r\nEND:VEVENT",
        ),
    );
    let err = backend
        .create_event(&calendar, &input, "tx-9")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("another event"), "{err}");
}

/// A recurring create answers the series, with its master.
#[tokio::test]
async fn a_recurring_create_answers_the_series() {
    let server = Server::default();
    let backend = backend(&server);
    let calendar = calendar(&backend).await;
    let mut input = EventInput::new(
        "mp test series",
        EventTime::timed(
            at(2026, 12, 22, 2, 0),
            at(2026, 12, 22, 2, 30),
            "Europe/Berlin",
        )
        .unwrap(),
    );
    input.recurrence = Some(crate::calendar_model::Recurrence {
        frequency: Frequency::Daily,
        interval: 1,
        weekdays: Vec::new(),
        day_of_month: None,
        week_index: None,
        month: None,
        first_day_of_week: None,
        start: None,
        until: None,
        count: Some(3),
    });
    let Written::Series(series) = backend
        .create_event(&calendar, &input, "tx-s")
        .await
        .unwrap()
    else {
        panic!("a series");
    };
    assert_eq!(series.master_id, format!("{CAL}tx-s.ics"));
    assert_eq!(series.recurrence.unwrap().count, Some(3));
    assert_eq!(
        series.master.unwrap().transaction_id.as_deref(),
        Some("tx-s")
    );
}

/// An update reads the resource, writes the change over the etag it read,
/// and answers what the server then holds: one occurrence through its
/// override, the whole series as the series.
#[tokio::test]
async fn an_update_writes_over_the_etag_it_read() {
    let server = Server::default();
    let path = server.put("m.ics", &meeting("m", "RRULE:FREQ=DAILY;COUNT=3\r\n"));
    let backend = backend(&server);
    let calendar = calendar(&backend).await;
    let occurrence = format!("{path}#20261223T020000Z");
    let patch = EventPatch {
        summary: Some("mp test moved".into()),
        ..Default::default()
    };
    let Written::Event(event) = backend
        .update_event(&calendar.id, &occurrence, &patch)
        .await
        .unwrap()
    else {
        panic!("the occurrence");
    };
    assert_eq!(event.id, occurrence);
    assert_eq!(event.kind, EventKind::Exception);
    assert_eq!(event.summary, "mp test moved");
    let put = server
        .sent()
        .into_iter()
        .rfind(|r| r.method == "PUT")
        .unwrap();
    assert!(put.headers.contains(&("If-Match", "\"1\"".to_string())));
    let Written::Series(series) = backend
        .update_event(
            &calendar.id,
            &path,
            &EventPatch {
                location: Some(Some("Room 2".into())),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    else {
        panic!("the series");
    };
    assert_eq!(series.master.unwrap().location.as_deref(), Some("Room 2"));
    assert!(server.ics(&path).contains("SUMMARY:mp test moved"));
}

/// A put refused because someone changed the resource meanwhile (412) is
/// made again once over a fresh read, keeping their change; a resource
/// that changes again under the second try fails the write rather than
/// writing over it.
#[tokio::test]
async fn a_write_refused_by_its_etag_reads_the_resource_again_once() {
    let server = Server::default();
    let path = server.put("s.ics", &single("s", "mine", 22));
    let backend = backend(&server);
    calendar(&backend).await;
    server.state().races = 1;
    let from = server.sent().len();
    let renamed = EventPatch {
        summary: Some("mp test renamed".into()),
        ..Default::default()
    };
    backend.update_event(CAL, &path, &renamed).await.unwrap();
    assert_eq!(
        server.sent_since(from)[..4],
        [
            format!("GET {path}"),
            format!("PUT {path}"),
            format!("GET {path}"),
            format!("PUT {path}")
        ]
    );
    let ics = server.ics(&path);
    assert!(ics.contains("SUMMARY:mp test renamed"), "{ics}");
    assert!(ics.contains("LOCATION:changed meanwhile 0"), "{ics}");

    server.state().races = 2;
    let err = backend
        .update_event(CAL, &path, &renamed)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("kept changing"), "{err}");
    assert!(!server.ics(&path).contains("SEQUENCE:2"));
}

/// A cancel deletes the meeting, the server telling its attendees; with a
/// comment it first writes the comment, unchanged otherwise, so the CANCEL
/// the server builds from the stored copy carries it (Zimbra, 2026-11-29).
/// An occurrence is taken out by an EXDATE. A meeting already gone counts
/// as cancelled.
#[tokio::test]
async fn a_cancel_removes_the_meeting_or_its_occurrence() {
    let server = Server::default();
    let single = server.put("s.ics", &meeting("s", ""));
    let series = server.put("r.ics", &meeting("r", "RRULE:FREQ=DAILY;COUNT=3\r\n"));
    let backend = backend(&server);
    calendar(&backend).await;
    let from = server.sent().len();
    backend.cancel_event(&single, None).await.unwrap();
    assert_eq!(
        server.sent_since(from),
        [format!("GET {single}"), format!("DELETE {single}")]
    );
    assert!(!server.state().resources.contains_key(&single));
    backend.cancel_event(&single, None).await.unwrap();

    let with_comment = server.put("c.ics", &meeting("c", ""));
    let from = server.sent().len();
    backend
        .cancel_event(&with_comment, Some("Off, sorry".into()))
        .await
        .unwrap();
    let put = &server.sent()[from + 1];
    assert_eq!(put.method, "PUT");
    let body = &put.body.as_ref().unwrap().1;
    assert!(body.contains("COMMENT:Off\\, sorry"), "{body}");
    assert!(!body.contains("STATUS:CANCELLED"), "{body}");
    assert!(body.contains("SEQUENCE:0"), "{body}");
    assert_eq!(server.sent_since(from)[2], format!("DELETE {with_comment}"));

    backend
        .cancel_event(&format!("{series}#20261223T020000Z"), None)
        .await
        .unwrap();
    assert!(server.ics(&series).contains("EXDATE:20261223T020000Z"));
}

/// A comment on the cancel of one occurrence goes only into the override
/// the series already holds for it: making one first would mail the
/// attendees an update of the occurrence before its cancellation (Zimbra
/// sent a REQUEST and then the CANCELs, 2026-11-29), so without one the
/// cancel is refused before anything is written.
#[tokio::test]
async fn an_occurrence_cancel_carries_a_comment_only_through_its_override() {
    let server = Server::default();
    let series = server.put("r.ics", &meeting("r", "RRULE:FREQ=DAILY;COUNT=3\r\n"));
    let backend = backend(&server);
    calendar(&backend).await;
    let before = server.ics(&series);
    let from = server.sent().len();
    let err = backend
        .cancel_event(
            &format!("{series}#20261223T020000Z"),
            Some("Not this one".into()),
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("cancel it without a comment"), "{err}");
    assert!(
        server.sent()[from..]
            .iter()
            .all(|r| r.method != "PUT" && r.method != "DELETE"),
        "{:?}",
        server.sent_since(from)
    );
    assert_eq!(server.ics(&series), before);

    let moved = format!("{series}#20261224T020000Z");
    backend
        .update_event(
            CAL,
            &moved,
            &EventPatch {
                summary: Some("mp test moved".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let from = server.sent().len();
    backend
        .cancel_event(&moved, Some("Not this one".into()))
        .await
        .unwrap();
    let puts: Vec<String> = server.sent()[from..]
        .iter()
        .filter(|r| r.method == "PUT")
        .map(|r| r.body.as_ref().unwrap().1.clone())
        .collect();
    assert_eq!(puts.len(), 2);
    assert!(puts[0].contains("COMMENT:Not this one"), "{}", puts[0]);
    let ics = server.ics(&series);
    assert!(ics.contains("EXDATE:20261224T020000Z"), "{ics}");
    assert!(!ics.contains("RECURRENCE-ID"), "{ics}");
}

/// A delete removes the resource without a reply to anybody
/// (`Schedule-Reply: F`), an occurrence by an EXDATE; one already gone
/// counts as deleted.
#[tokio::test]
async fn a_delete_tells_nobody() {
    let server = Server::default();
    let path = server.put("d.ics", &single("d", "mine", 22));
    let backend = backend(&server);
    backend.delete_event(&path).await.unwrap();
    let delete = server
        .sent()
        .into_iter()
        .rfind(|r| r.method == "DELETE")
        .unwrap();
    assert!(delete
        .headers
        .contains(&("Schedule-Reply", "F".to_string())));
    assert!(server.state().resources.is_empty());
    backend.delete_event(&path).await.unwrap();
}

/// A server that schedules tells the attendees of a meeting the user
/// organizes when it, or one of its occurrences, is removed, whatever the
/// request asks (RFC 6638 3.2.1; Zimbra mailed a CANCEL for a DELETE with
/// `Schedule-Reply: F`, 2026-11-29): a delete, which tells nobody, refuses
/// it before anything is written and names the cancel that tells them. A
/// server that does not schedule tells nobody, so there the delete goes
/// through.
#[tokio::test]
async fn a_delete_refuses_a_meeting_the_user_organizes() {
    let server = Server::default();
    let cancelled = meeting("c", "RRULE:FREQ=DAILY;COUNT=3\r\n")
        .replace("SEQUENCE:0", "STATUS:CANCELLED\r\nSEQUENCE:0");
    let path = server.put("c.ics", &cancelled);
    let organizer = backend(&server);
    calendar(&organizer).await;
    let from = server.sent().len();
    for id in [path.clone(), format!("{path}#20261223T020000Z")] {
        let err = organizer.delete_event(&id).await.unwrap_err().to_string();
        assert!(err.contains("cancel it"), "{err}");
    }
    assert!(
        server.sent()[from..]
            .iter()
            .all(|r| r.method != "PUT" && r.method != "DELETE"),
        "{:?}",
        server.sent_since(from)
    );

    let quiet = Server::default();
    quiet.state().no_auto_schedule = true;
    let path = quiet.put("c.ics", &cancelled);
    backend(&quiet).delete_event(&path).await.unwrap();
    assert!(quiet.state().resources.is_empty());
}

/// Deleting an occurrence of a series the user was invited to (one its
/// organizer cancelled) tells nobody either: the EXDATE goes up with
/// `Schedule-Reply: F` and the attendee's copy keeps the organizer's
/// SEQUENCE, which is the organizer's to raise.
#[tokio::test]
async fn deleting_an_occurrence_of_an_invitation_tells_nobody() {
    let server = Server::default();
    let series = invitation("s@example.org").replace(
        "END:VEVENT\r\nEND:VCALENDAR",
        "RRULE:FREQ=DAILY;COUNT=3\r\nSEQUENCE:2\r\nEND:VEVENT\r\nEND:VCALENDAR",
    );
    let path = server.put("s.ics", &series);
    let backend = backend(&server);
    backend
        .delete_event(&format!("{path}#20261223T020000Z"))
        .await
        .unwrap();
    let put = server
        .sent()
        .into_iter()
        .rfind(|r| r.method == "PUT")
        .unwrap();
    assert!(
        put.headers.contains(&("Schedule-Reply", "F".to_string())),
        "{:?}",
        put.headers
    );
    let ics = server.ics(&path);
    assert!(ics.contains("EXDATE:20261223T020000Z"), "{ics}");
    assert!(ics.contains("SEQUENCE:2\r\n"), "{ics}");
}

/// An answer sets the user's PARTSTAT with its comment; one the user does
/// not send tells the server not to send it (SCHEDULE-AGENT=CLIENT on the
/// organizer).
#[tokio::test]
async fn an_answer_is_the_attendees_partstat() {
    let server = Server::default();
    let path = server.put("i.ics", &invitation("i"));
    let backend = backend(&server);
    backend
        .respond(&path, Response::Accept, Some("Gladly".into()), true, None)
        .await
        .unwrap();
    let ics = server.ics(&path);
    assert!(ics.contains("PARTSTAT=ACCEPTED"), "{ics}");
    assert!(ics.contains("COMMENT:Gladly"));
    assert!(!ics.contains("SCHEDULE-AGENT"));
    backend
        .respond(&path, Response::Decline, None, false, None)
        .await
        .unwrap();
    let ics = server.ics(&path);
    assert!(ics.contains("PARTSTAT=DECLINED"));
    assert!(ics.contains("SCHEDULE-AGENT=CLIENT"));
    let calendar = calendar(&backend).await;
    let synced = backend
        .sync_window(&calendar, window(), None)
        .await
        .unwrap();
    assert_eq!(synced.upserts[0].own_response, OwnResponse::Declined);
}

/// Free/busy goes to the principal's schedule outbox as one VFREEBUSY
/// request and reads each recipient's answer, a tentative block as one.
#[tokio::test]
async fn free_busy_asks_the_schedule_outbox() {
    let server = Server::default();
    let backend = backend(&server);
    let query = FreeBusyQuery {
        addresses: vec![
            "assistant@mailypoppins.com".into(),
            "info@mailypoppins.com".into(),
            "absent@example.org".into(),
        ],
        window: CalendarWindow {
            start: at(2026, 10, 28, 0, 0),
            end: at(2026, 11, 5, 0, 0),
        },
        interval: 30,
    };
    let schedules = backend.free_busy(&query).await.unwrap();
    assert_eq!(schedules.len(), 3);
    assert_eq!(schedules[0].items.len(), 1);
    assert_eq!(schedules[0].items[0].status, ShowAs::Tentative);
    assert_eq!(schedules[0].items[0].start, at(2026, 10, 29, 12, 0));
    assert!(schedules[1].items.is_empty() && schedules[1].error.is_none());
    assert!(schedules[2].error.is_some());
    let post = server
        .sent()
        .into_iter()
        .find(|r| r.method == "POST")
        .unwrap();
    let body = &post.body.as_ref().unwrap().1;
    assert!(body.contains("BEGIN:VFREEBUSY"));
    assert!(body.contains("ATTENDEE:mailto:absent@example.org"));
    assert!(body.contains("ORGANIZER:mailto:assistant@mailypoppins.com"));
}

/// A principal that names no schedule outbox (Radicale's) has no free/busy
/// to ask: its calendars say so, which leaves `free-busy` out of their
/// features, and a query is refused with the reason (PERSO-348).
#[tokio::test]
async fn a_principal_without_an_outbox_offers_no_free_busy() {
    let server = Server::default();
    server.state().no_outbox = true;
    let backend = backend(&server);
    let calendars = backend.list_calendars().await.unwrap();
    assert!(
        calendars.iter().all(|c| !c.offers_free_busy),
        "{calendars:?}"
    );
    let query = FreeBusyQuery {
        addresses: vec!["info@mailypoppins.com".into()],
        window: CalendarWindow {
            start: at(2026, 10, 28, 0, 0),
            end: at(2026, 11, 5, 0, 0),
        },
        interval: 30,
    };
    let err = backend.free_busy(&query).await.unwrap_err().to_string();
    assert!(err.contains("no schedule outbox"), "{err}");
    assert!(server.sent().iter().all(|r| r.method != "POST"));
}

/// An invitation mail is linked to its server event by its UID.
#[tokio::test]
async fn an_invitation_is_found_by_its_uid() {
    let server = Server::default();
    server.put("w.ics", &invitation("uid-1@example.org.copy"));
    let path = server.put("x.ics", &invitation("uid-1@example.org"));
    let backend = backend(&server);
    assert_eq!(
        backend
            .event_for_message("uid-1@example.org")
            .await
            .unwrap(),
        Some(path)
    );
    assert_eq!(
        backend
            .event_for_message("uid-2@example.org")
            .await
            .unwrap(),
        None
    );
}

/// An invitation mail for one occurrence links to that occurrence, so an
/// answer from its card answers it alone; one for a resource that holds
/// only overrides (an invitation to one occurrence) links to the
/// occurrence too, the only events the cache holds for it.
#[tokio::test]
async fn an_invitation_for_one_occurrence_links_to_the_occurrence() {
    let server = Server::default();
    let series = invitation("s@example.org").replace(
        "END:VEVENT\r\nEND:VCALENDAR",
        "RRULE:FREQ=DAILY;COUNT=3\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:s@example.org\r\n\
         RECURRENCE-ID:20261223T020000Z\r\nSUMMARY:moved\r\nDTSTART:20261223T030000Z\r\n\
         DTEND:20261223T033000Z\r\nORGANIZER;CN=Info:mailto:info@mailypoppins.com\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:assistant@mailypoppins.com\r\n\
         END:VEVENT\r\nEND:VCALENDAR",
    );
    let path = server.put("s.ics", &series);
    let only = invitation("o@example.org").replace(
        "UID:o@example.org\r\n",
        "UID:o@example.org\r\nRECURRENCE-ID:20261222T020000Z\r\n",
    );
    let only_path = server.put("o.ics", &only);
    let backend = backend(&server);
    assert_eq!(
        backend.event_for_message("s@example.org").await.unwrap(),
        Some(path.clone())
    );
    let occurrence = format!("{path}#20261223T020000Z");
    assert_eq!(
        backend
            .event_for_message("s@example.org\n20261223T020000Z")
            .await
            .unwrap(),
        Some(occurrence.clone())
    );
    let lone = format!("{only_path}#20261222T020000Z");
    assert_eq!(
        backend.event_for_message("o@example.org").await.unwrap(),
        Some(lone.clone())
    );
    backend
        .respond(&occurrence, Response::Decline, None, true, None)
        .await
        .unwrap();
    let held = ical::parse(&server.ics(&path)).unwrap();
    let (master, overrides) = event::parts(&held);
    let master = master.unwrap().to_ics();
    let moved = overrides[0].to_ics();
    assert!(
        master.contains("PARTSTAT=NEEDS-ACTION"),
        "the series is not answered: {master}"
    );
    assert!(moved.contains("PARTSTAT=DECLINED"), "{moved}");
    backend
        .respond(&lone, Response::Accept, None, true, None)
        .await
        .unwrap();
    assert!(server.ics(&only_path).contains("PARTSTAT=ACCEPTED"));
}

/// A refused login stops at once, with the way out, and no later call of
/// the backend asks the server again.
#[tokio::test]
async fn a_refused_login_is_held_with_the_way_out() {
    let server = Server::default();
    server.state().refuse = true;
    let backend = backend(&server);
    let Err(CalendarBackendError::LoginRefused(why)) = backend.list_calendars().await else {
        panic!("a refused login");
    };
    assert!(
        why.starts_with("CalDAV login failed: HTTP 401 for assistant@mailypoppins.com; "),
        "{why}"
    );
    assert!(why.contains("set-password"), "{why}");
    assert!(backend.list_calendars().await.is_err());
    assert_eq!(server.sent().len(), 1);
}

/// A server that does not schedule (no `calendar-auto-schedule`) would
/// tell nobody, and mp does not send the iMIP itself over CalDAV: a write
/// that would invite, update or answer anybody is refused before it is
/// made, and one that tells nobody goes through.
#[tokio::test]
async fn a_server_that_does_not_schedule_refuses_what_would_tell_somebody() {
    let server = Server::default();
    server.state().no_auto_schedule = true;
    let path = server.put("i.ics", &invitation("i"));
    let backend = backend(&server);
    let calendar = calendar(&backend).await;
    let mut input = EventInput::new(
        "mp test",
        EventTime::timed(at(2026, 12, 22, 2, 0), at(2026, 12, 22, 2, 30), "UTC").unwrap(),
    );
    let Written::Event(_) = backend
        .create_event(&calendar, &input, "solo")
        .await
        .unwrap()
    else {
        panic!("an event");
    };
    input.attendees = vec![AttendeeInput {
        email: "info@mailypoppins.com".into(),
        name: None,
        role: AttendeeRole::Required,
    }];
    let err = backend
        .create_event(&calendar, &input, "meeting")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("calendar-auto-schedule"), "{err}");
    assert!(backend
        .respond(&path, Response::Accept, None, true, None)
        .await
        .is_err());
    backend
        .respond(&path, Response::Accept, None, false, None)
        .await
        .unwrap();
    assert!(!server
        .state()
        .resources
        .contains_key(&format!("{CAL}meeting.ics")));
}

/// On a server that does not schedule, a change to a meeting the user
/// organizes and its cancel are refused before anything is written, since
/// the attendees would not hear of them; an attendee's change to its own
/// copy (its reminder, its show-as) tells nobody and goes through.
#[tokio::test]
async fn a_server_that_does_not_schedule_refuses_updates_and_cancels_of_meetings() {
    let server = Server::default();
    server.state().no_auto_schedule = true;
    let mine = server.put("m.ics", &meeting("m", ""));
    let theirs = server.put("i.ics", &invitation("i"));
    let backend = backend(&server);
    calendar(&backend).await;
    let from = server.sent().len();
    let renamed = EventPatch {
        summary: Some("mp test renamed".into()),
        ..Default::default()
    };
    let err = backend
        .update_event(CAL, &mine, &renamed)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("calendar-auto-schedule"), "{err}");
    let err = backend
        .cancel_event(&mine, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("calendar-auto-schedule"), "{err}");
    assert!(
        server.sent()[from..]
            .iter()
            .all(|r| r.method != "PUT" && r.method != "DELETE"),
        "{:?}",
        server.sent_since(from)
    );
    let own = EventPatch {
        reminder: Some(Some(30)),
        show_as: Some(ShowAs::Free),
        ..Default::default()
    };
    let Written::Event(event) = backend.update_event(CAL, &theirs, &own).await.unwrap() else {
        panic!("the invitation");
    };
    assert_eq!(event.reminder, Some(30));
    assert_eq!(event.show_as, ShowAs::Free);
}

/// The token a sync hands the engine is the backend's JSON; one it cannot
/// read starts a baseline.
#[tokio::test]
async fn an_unreadable_token_starts_a_baseline() {
    let server = Server::default();
    server.put("a.ics", &single("a", "a", 22));
    let backend = backend(&server);
    let calendar = calendar(&backend).await;
    let result = backend
        .sync_window(&calendar, window(), Some("garbage".into()))
        .await
        .unwrap();
    assert!(result.full_resync);
    assert_eq!(result.upserts.len(), 1);
}
