//! The WebDAV side of the CalDAV backend (PERSO-257): the HTTP seam, the
//! session that holds a refused login, the request bodies and the reader of
//! a `207 Multi-Status`.
//!
//! [`DavFetch`] is what the transport implements ([`super::http::DavHttp`]):
//! one request out, the answer back, the login made on every request with
//! the account's password and passed through the login gate. The backend
//! builds every request and reads every answer, so the tests drive it
//! through a scripted seam instead of a server.
//!
//! Every answer is read with the shared element tree
//! ([`crate::calendar_backend::xml`]) by local name: servers pick their own
//! prefixes for `DAV:` and the CalDAV namespaces (`D:`, `d:`, `C:`, `cal:`),
//! and no two elements read here share a local name across namespaces.

use std::fmt;
use std::future::Future;
use std::sync::Mutex;

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};

use crate::calendar_backend::xml::{self, Element};

/// One request to the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DavRequest {
    /// `PROPFIND`, `REPORT`, `GET`, `PUT`, `DELETE`, `POST`.
    pub method: &'static str,
    /// An absolute `https` URL.
    pub url: String,
    /// The `Depth` header, when the method takes one.
    pub depth: Option<&'static str>,
    /// Further headers (`If-Match`, `If-None-Match`).
    pub headers: Vec<(&'static str, String)>,
    /// The body and its content type.
    pub body: Option<(&'static str, String)>,
}

impl DavRequest {
    pub fn new(method: &'static str, url: impl Into<String>) -> Self {
        DavRequest {
            method,
            url: url.into(),
            depth: None,
            headers: Vec::new(),
            body: None,
        }
    }

    pub fn depth(mut self, depth: &'static str) -> Self {
        self.depth = Some(depth);
        self
    }

    pub fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    /// An XML body (`PROPFIND`, `REPORT`).
    pub fn xml(mut self, body: impl Into<String>) -> Self {
        self.body = Some(("application/xml; charset=utf-8", body.into()));
        self
    }

    /// An iCalendar body (`PUT`, the schedule outbox's `POST`).
    pub fn calendar(mut self, body: impl Into<String>) -> Self {
        self.body = Some(("text/calendar; charset=utf-8", body.into()));
        self
    }
}

/// One answer: its status, its headers and its body, read whole.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DavResponse {
    /// The URL that answered: the request's, or where a redirect on the
    /// same server led it.
    pub url: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl DavResponse {
    /// Every value of the header `name`, in order.
    pub fn headers_named<'a>(&'a self, name: &str) -> impl Iterator<Item = &'a str> + 'a {
        let name = name.to_string();
        self.headers
            .iter()
            .filter(move |(key, _)| key.eq_ignore_ascii_case(&name))
            .map(|(_, value)| value.as_str())
    }

    /// The first value of the header `name`.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers_named(name).next()
    }

    /// Whether the status is a success (2xx).
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The compliance classes of the `DAV` headers, lower case
    /// (`calendar-access`, `calendar-auto-schedule`).
    pub fn dav_classes(&self) -> Vec<String> {
        self.headers_named("DAV")
            .flat_map(|value| value.split(','))
            .map(|class| class.trim().to_ascii_lowercase())
            .filter(|class| !class.is_empty())
            .collect()
    }

    /// The `ETag` header.
    pub fn etag(&self) -> Option<String> {
        self.header("ETag").map(str::to_string)
    }
}

/// Why the seam brought back no answer to read.
#[derive(Debug)]
pub enum DavFetchError {
    /// The server refused the login (HTTP 401), or the login gate holds a
    /// refusal of the password, with the sentence a client shows. Never
    /// retried inside a pass.
    LoginRefused(String),
    /// No answer at all: DNS, TCP, TLS, a timeout, a redirect the transport
    /// does not follow.
    Transport(anyhow::Error),
}

impl fmt::Display for DavFetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DavFetchError::LoginRefused(why) => write!(f, "{why}"),
            DavFetchError::Transport(err) => {
                write!(f, "could not reach the CalDAV server: {err:#}")
            }
        }
    }
}

impl std::error::Error for DavFetchError {}

/// The transport: one request with the account's login.
pub trait DavFetch: Send + Sync {
    /// Send `request` and answer the server's answer, whatever its status
    /// but 401, which is [`DavFetchError::LoginRefused`].
    fn send(
        &self,
        request: DavRequest,
    ) -> impl Future<Output = Result<DavResponse, DavFetchError>> + Send;
}

/// The backend's side of the seam over one pass: a refused login held so
/// no later call of the pass sends the password again.
pub struct DavSession<F> {
    fetch: F,
    refused: Mutex<Option<String>>,
}

impl<F: DavFetch> DavSession<F> {
    pub fn new(fetch: F) -> Self {
        DavSession {
            fetch,
            refused: Mutex::new(None),
        }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.refused
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Send `request`. After a refused login every call answers the same
    /// refusal without reaching the seam.
    pub async fn send(&self, request: DavRequest) -> Result<DavResponse, DavFetchError> {
        if let Some(why) = self.held().clone() {
            return Err(DavFetchError::LoginRefused(why));
        }
        let answer = self.fetch.send(request).await;
        if let Err(DavFetchError::LoginRefused(why)) = &answer {
            *self.held() = Some(why.clone());
        }
        answer
    }
}

/// The namespaces every body declares.
const NAMESPACES: &str = "xmlns:d=\"DAV:\" xmlns:c=\"urn:ietf:params:xml:ns:caldav\" \
                          xmlns:cs=\"http://calendarserver.org/ns/\" \
                          xmlns:a=\"http://apple.com/ns/ical/\"";

/// A `PROPFIND` body asking for `props` (`d:displayname`, `c:calendar-home-set`).
pub fn propfind(props: &[&str]) -> String {
    let props: String = props.iter().map(|p| format!("<{p}/>")).collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><d:propfind {NAMESPACES}><d:prop>{props}\
         </d:prop></d:propfind>"
    )
}

/// What discovery asks of the configured URL.
pub const START_PROPS: &[&str] = &[
    "d:current-user-principal",
    "d:resourcetype",
    "c:calendar-home-set",
];

/// What discovery asks of the principal.
pub const PRINCIPAL_PROPS: &[&str] = &[
    "c:calendar-home-set",
    "c:schedule-outbox-URL",
    "c:schedule-inbox-URL",
    "c:calendar-user-address-set",
];

/// What the listing asks of each collection of the calendar home.
pub const CALENDAR_PROPS: &[&str] = &[
    "d:resourcetype",
    "d:displayname",
    "a:calendar-color",
    "cs:getctag",
    "d:sync-token",
    "c:supported-calendar-component-set",
    "d:current-user-privilege-set",
    "d:supported-report-set",
    "c:schedule-default-calendar-URL",
];

/// What a sync asks of a calendar before it reads it.
pub const STATE_PROPS: &[&str] = &["cs:getctag", "d:sync-token", "d:supported-report-set"];

/// A `calendar-query` for the events overlapping `start..end`, asking for
/// each resource's etag and, with `data`, its calendar data.
pub fn calendar_query(start: DateTime<Utc>, end: DateTime<Utc>, data: bool) -> String {
    let data = if data { "<c:calendar-data/>" } else { "" };
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><c:calendar-query {NAMESPACES}><d:prop>\
         <d:getetag/>{data}</d:prop><c:filter><c:comp-filter name=\"VCALENDAR\">\
         <c:comp-filter name=\"VEVENT\"><c:time-range start=\"{}\" end=\"{}\"/></c:comp-filter>\
         </c:comp-filter></c:filter></c:calendar-query>",
        super::ical::utc_value(start),
        super::ical::utc_value(end),
    )
}

/// A `calendar-multiget` of `hrefs`, asking for each one's etag and data.
pub fn calendar_multiget(hrefs: &[String]) -> String {
    let hrefs: String = hrefs
        .iter()
        .map(|href| format!("<d:href>{}</d:href>", xml::escape(href)))
        .collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><c:calendar-multiget {NAMESPACES}><d:prop>\
         <d:getetag/><c:calendar-data/></d:prop>{hrefs}</c:calendar-multiget>"
    )
}

/// A `calendar-query` for the events whose `UID` holds `uid`, asking for
/// each one's etag and data, so the caller keeps the exact match.
pub fn uid_query(uid: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><c:calendar-query {NAMESPACES}><d:prop>\
         <d:getetag/><c:calendar-data/></d:prop><c:filter><c:comp-filter name=\"VCALENDAR\">\
         <c:comp-filter name=\"VEVENT\"><c:prop-filter name=\"UID\">\
         <c:text-match collation=\"i;octet\">{}</c:text-match></c:prop-filter></c:comp-filter>\
         </c:comp-filter></c:filter></c:calendar-query>",
        xml::escape(uid)
    )
}

/// A `sync-collection` (RFC 6578) from `token`, asking for each changed
/// member's etag.
pub fn sync_collection(token: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?><d:sync-collection {NAMESPACES}>\
         <d:sync-token>{}</d:sync-token><d:sync-level>1</d:sync-level><d:prop><d:getetag/>\
         </d:prop></d:sync-collection>",
        xml::escape(token)
    )
}

/// One `response` of a multi-status: its href, its own status when it
/// carries one (a member gone from a `sync-collection`), and the
/// properties each `propstat` holds, by status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub href: String,
    pub status: Option<u16>,
    pub propstats: Vec<(u16, Element)>,
}

impl Entry {
    /// The property `name` from a `propstat` with a 2xx status.
    pub fn prop(&self, name: &str) -> Option<&Element> {
        self.propstats
            .iter()
            .filter(|(status, _)| (200..300).contains(status))
            .find_map(|(_, prop)| prop.child(name))
    }

    /// The trimmed text of the property `name`, `None` when absent or empty.
    pub fn text(&self, name: &str) -> Option<String> {
        self.prop(name)
            .map(|p| p.text.trim().to_string())
            .filter(|t| !t.is_empty())
    }

    /// The first `href` inside the property `name`.
    pub fn href_in(&self, name: &str) -> Option<String> {
        self.hrefs_in(name).into_iter().next()
    }

    /// Every `href` inside the property `name`, in order.
    pub fn hrefs_in(&self, name: &str) -> Vec<String> {
        self.prop(name)
            .map(|p| {
                p.children_named("href")
                    .map(|h| h.text.trim().to_string())
                    .filter(|h| !h.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The local names of the children of the property `name`
    /// (`resourcetype`: `collection`, `calendar`).
    pub fn kinds(&self, name: &str) -> Vec<String> {
        self.prop(name)
            .map(|p| p.children.iter().map(|c| c.name.clone()).collect())
            .unwrap_or_default()
    }
}

/// The reports the property `supported-report-set` of `entry` lists, by
/// local name (`calendar-query`, `sync-collection`).
pub fn reports(entry: &Entry) -> Vec<String> {
    entry
        .prop("supported-report-set")
        .map(|set| {
            set.children_named("supported-report")
                .filter_map(|r| r.child("report")?.children.first().map(|c| c.name.clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// The status code of a `status` line (`HTTP/1.1 200 OK`).
fn status_code(line: &str) -> Option<u16> {
    line.split_whitespace().nth(1)?.parse().ok()
}

/// The `response` entries of a multi-status body, and its `sync-token`
/// when it carries one (a `sync-collection` answer).
pub fn multistatus(body: &str) -> Result<(Vec<Entry>, Option<String>)> {
    let root = xml::parse(body)?;
    if root.name != "multistatus" {
        return Err(anyhow!("the answer is a {}, not a multistatus", root.name));
    }
    let mut entries = Vec::new();
    for response in root.children_named("response") {
        let Some(href) = response.text_of("href") else {
            continue;
        };
        let status = response.text_of("status").and_then(status_code);
        let mut propstats = Vec::new();
        for propstat in response.children_named("propstat") {
            let code = propstat
                .text_of("status")
                .and_then(status_code)
                .unwrap_or(0);
            if let Some(prop) = propstat.child("prop") {
                propstats.push((code, prop.clone()));
            }
        }
        entries.push(Entry {
            href: href.to_string(),
            status,
            propstats,
        });
    }
    let token = root.text_of("sync-token").map(str::to_string);
    Ok((entries, token))
}

/// `href` against the URL `base`: an absolute href as it is, a path on
/// `base`'s host.
pub fn resolve(base: &str, href: &str) -> Result<String> {
    let base = reqwest::Url::parse(base).map_err(|e| anyhow!("{base:?} is not a URL: {e}"))?;
    let joined = base
        .join(href.trim())
        .map_err(|e| anyhow!("{href:?} is not an href: {e}"))?;
    Ok(joined.to_string())
}

/// The path of `href` (an absolute URL's, or the href itself), percent
/// escapes left as the server wrote them: the key a calendar and an event
/// are named by, whichever form an answer used.
pub fn path_of(href: &str) -> String {
    let href = href.trim();
    match reqwest::Url::parse(href) {
        Ok(url) if url.has_host() => url.path().to_string(),
        _ => href.to_string(),
    }
}

/// Whether two hrefs name one resource: the same path, compared with their
/// percent escapes resolved and a trailing slash ignored, since servers
/// spell `@` as `%40` in one answer and as `@` in another.
pub fn same_href(a: &str, b: &str) -> bool {
    let norm = |href: &str| {
        let path = path_of(href);
        let decoded = percent_decode(&path);
        decoded.trim_end_matches('/').to_string()
    };
    norm(a) == norm(b)
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&text[i + 1..i + 3], 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRINCIPAL: &str = include_str!("../../../tests/fixtures/caldav/propfind_principal.xml");
    const HOME: &str = include_str!("../../../tests/fixtures/caldav/propfind_home.xml");

    /// The principal's answer names its calendar home, its schedule inbox
    /// and outbox and its addresses, each read by local name whatever the
    /// prefix (Zimbra, 2026-11-28).
    #[test]
    fn the_principal_names_its_home_outbox_and_addresses() {
        let (entries, token) = multistatus(PRINCIPAL).unwrap();
        assert_eq!(token, None);
        let principal = &entries[0];
        assert_eq!(
            principal.href,
            "/principals/users/assistant%40mailypoppins.com/"
        );
        assert_eq!(
            principal.href_in("calendar-home-set").as_deref(),
            Some("/dav/assistant%40mailypoppins.com/")
        );
        assert_eq!(
            principal.href_in("schedule-outbox-URL").as_deref(),
            Some("/dav/assistant%40mailypoppins.com/Sent/")
        );
        assert_eq!(
            principal.hrefs_in("calendar-user-address-set"),
            [
                "mailto:assistant@mailypoppins.com",
                "/principals/users/assistant%40mailypoppins.com"
            ]
        );
    }

    /// The home's listing tells a calendar from the other collections by its
    /// resource type, and reads its ctag, components and reports; a property
    /// the server answered 404 for is absent.
    #[test]
    fn the_home_listing_reads_each_collection() {
        let (entries, _) = multistatus(HOME).unwrap();
        let calendar = entries
            .iter()
            .find(|e| e.href == "/dav/assistant%40mailypoppins.com/Calendar/")
            .unwrap();
        assert_eq!(calendar.kinds("resourcetype"), ["collection", "calendar"]);
        assert_eq!(calendar.text("getctag").as_deref(), Some("1-209"));
        assert_eq!(calendar.text("displayname").as_deref(), Some("Calendar"));
        assert_eq!(calendar.text("sync-token"), None);
        assert!(calendar.prop("sync-token").is_none());
        let reports = reports(calendar);
        assert!(reports.contains(&"calendar-query".to_string()));
        assert!(!reports.contains(&"sync-collection".to_string()));
        let root = entries
            .iter()
            .find(|e| e.href == "/dav/assistant%40mailypoppins.com/")
            .unwrap();
        assert_eq!(root.kinds("resourcetype"), ["collection"]);
    }

    #[test]
    fn hrefs_resolve_and_compare_by_path() {
        assert_eq!(
            resolve("https://zimbra1.mail.ovh.net/", "/dav/a%40b.com/Calendar/").unwrap(),
            "https://zimbra1.mail.ovh.net/dav/a%40b.com/Calendar/"
        );
        assert_eq!(
            resolve("https://x.org/dav/", "https://y.org/z/").unwrap(),
            "https://y.org/z/"
        );
        assert_eq!(path_of("https://x.org/dav/a%40b/"), "/dav/a%40b/");
        assert!(same_href(
            "/dav/a%40b.com/Calendar/",
            "https://x.org/dav/a@b.com/Calendar"
        ));
        assert!(!same_href("/dav/a/Calendar/", "/dav/a/Tasks/"));
    }

    #[test]
    fn a_body_that_is_no_multistatus_is_an_error() {
        assert!(multistatus("<error xmlns=\"DAV:\"/>").is_err());
        assert!(multistatus("not xml").is_err());
    }
}
