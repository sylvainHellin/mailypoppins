//! The transport against a scripted HTTP server on the loopback: each
//! connection answers one request from the script and closes, and every
//! request is recorded.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use base64::Engine;

use super::*;
use crate::calendar_backend::caldav::dav::DavFetch;
use crate::config::PasswordSource;

/// One request the server read: its request line, its headers and its body.
#[derive(Debug, Clone)]
struct Seen {
    line: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// A server answering each connection with the next of `answers` (a status
/// line and its headers, without the blank line, and a body), then
/// closing it; the requests it read come back through the handle.
fn serve(answers: Vec<(String, String)>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    std::thread::spawn(move || {
        for (head, body) in answers {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut headers = Vec::new();
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let header = header.trim_end().to_string();
                if header.is_empty() {
                    break;
                }
                let (key, value) = header.split_once(':').unwrap();
                headers.push((key.trim().to_string(), value.trim().to_string()));
            }
            let length = headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
                .map_or(0, |(_, value)| value.parse().unwrap());
            let mut request_body = vec![0; length];
            reader.read_exact(&mut request_body).unwrap();
            log.lock().unwrap().push(Seen {
                line: line.trim_end().to_string(),
                headers,
                body: String::from_utf8(request_body).unwrap(),
            });
            let mut stream = stream;
            let answer = format!(
                "{head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).unwrap();
        }
    });
    (base, seen)
}

fn login(user: &str, base: &str) -> CaldavLogin {
    CaldavLogin {
        url: format!("{base}/"),
        host: "127.0.0.1".into(),
        username: user.into(),
        password_from: PasswordSource::Imap,
    }
}

/// Every request logs in with Basic over the configured user and the
/// stored password, a PROPFIND keeps its method, depth and body across a
/// redirect on the same server, and the answer comes back with its
/// headers.
#[tokio::test]
async fn a_request_logs_in_and_follows_a_redirect_on_its_server() {
    let (base, seen) = serve(vec![
        (
            "HTTP/1.1 301 Moved Permanently\r\nLocation: /dav/".into(),
            String::new(),
        ),
        (
            "HTTP/1.1 207 Multi-Status\r\nDAV: 1, calendar-access\r\nETag: \"7\"".into(),
            "<multistatus/>".into(),
        ),
    ]);
    let http = DavHttp::new(
        "acct",
        &login("redirect@example.org", &base),
        "s3cret".into(),
    )
    .unwrap();
    let answer = http
        .send(
            DavRequest::new("PROPFIND", format!("{base}/.well-known/caldav"))
                .depth("0")
                .xml("<propfind/>"),
        )
        .await
        .unwrap();
    assert_eq!(answer.status, 207);
    assert_eq!(answer.body, "<multistatus/>");
    assert_eq!(answer.dav_classes(), ["1", "calendar-access"]);
    assert_eq!(answer.etag().as_deref(), Some("\"7\""));
    assert_eq!(answer.url, format!("{base}/dav/"));
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].line, "PROPFIND /.well-known/caldav HTTP/1.1");
    assert_eq!(seen[1].line, "PROPFIND /dav/ HTTP/1.1");
    let basic = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode("redirect@example.org:s3cret")
    );
    for request in seen.iter() {
        assert_eq!(request.header("Authorization"), Some(basic.as_str()));
        assert_eq!(request.header("Depth"), Some("0"));
        assert_eq!(request.body, "<propfind/>");
    }
}

/// A redirect to another server is answered as it is: the password is
/// never sent to a host the login does not name.
#[tokio::test]
async fn a_redirect_to_another_server_is_not_followed() {
    let (base, seen) = serve(vec![(
        "HTTP/1.1 301 Moved Permanently\r\nLocation: https://elsewhere.example/dav/".into(),
        String::new(),
    )]);
    let http = DavHttp::new("acct", &login("away@example.org", &base), "pw".into()).unwrap();
    let answer = http
        .send(DavRequest::new("PROPFIND", format!("{base}/.well-known/caldav")).depth("0"))
        .await
        .unwrap();
    assert_eq!(answer.status, 301);
    assert_eq!(
        answer.header("Location"),
        Some("https://elsewhere.example/dav/")
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// The password goes over `https` to the login's host only: a redirect to
/// plain `http` on that same host, or to `https` on another one, is not
/// followed (the loopback tests reach `http` as a server on this machine
/// does, so the rule is checked on the transport itself).
#[test]
fn a_redirect_to_plain_http_on_the_same_host_is_not_followed() {
    let login = CaldavLogin {
        url: "https://dav.example.org/".into(),
        host: "dav.example.org".into(),
        username: "plain@example.org".into(),
        password_from: PasswordSource::Imap,
    };
    let http = DavHttp::new("acct", &login, "pw".into()).unwrap();
    let url = |text: &str| reqwest::Url::parse(text).unwrap();
    assert!(http.reaches(&url("https://dav.example.org/dav/")));
    assert!(http.reaches(&url("https://DAV.example.org/dav/")));
    assert!(!http.reaches(&url("http://dav.example.org/dav/")));
    assert!(!http.reaches(&url("https://elsewhere.example/dav/")));
}

/// A server on this machine (Radicale, DavMail) is reached over plain
/// `http`, the password never leaving it, and a redirect stays on that
/// host: another name of the machine, or another host, is not followed.
#[tokio::test]
async fn a_loopback_server_is_reached_over_plain_http() {
    let (base, seen) = serve(vec![(
        "HTTP/1.1 207 Multi-Status\r\nDAV: 1, calendar-access".into(),
        "<multistatus/>".into(),
    )]);
    let http = DavHttp::new("acct", &login("loopback@example.org", &base), "pw".into()).unwrap();
    let answer = http
        .send(DavRequest::new("PROPFIND", format!("{base}/")).depth("0"))
        .await
        .unwrap();
    assert_eq!(answer.status, 207);
    assert_eq!(seen.lock().unwrap().len(), 1);
    let url = |text: &str| reqwest::Url::parse(text).unwrap();
    assert!(http.reaches(&url("http://127.0.0.1:5232/dav/")));
    assert!(http.reaches(&url("https://127.0.0.1/dav/")));
    assert!(!http.reaches(&url("http://localhost:5232/dav/")));
    assert!(!http.reaches(&url("http://elsewhere.example/dav/")));
}

/// A 401 is the server refusing the password: the gate records it, so the
/// next request with the same user and password is refused without
/// reaching the server, in the gate's words.
#[tokio::test]
async fn a_401_is_a_refused_login_the_gate_then_holds() {
    let (base, seen) = serve(vec![
        (
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"".into(),
            String::new(),
        ),
        ("HTTP/1.1 207 Multi-Status".into(), "<multistatus/>".into()),
    ]);
    let login = login("refused-caldav@example.org", &base);
    let http = DavHttp::new("acct", &login, "wrong".into()).unwrap();
    let request = DavRequest::new("PROPFIND", format!("{base}/dav/")).depth("0");
    let Err(DavFetchError::LoginRefused(why)) = http.send(request.clone()).await else {
        panic!("a 401 is a refused login");
    };
    assert_eq!(
        why,
        "CalDAV login failed: HTTP 401 for refused-caldav@example.org"
    );
    let Err(DavFetchError::LoginRefused(held)) = http.send(request).await else {
        panic!("the gate holds the refused password");
    };
    assert!(
        held.starts_with(
            "CalDAV login failed: HTTP 401 for refused-caldav@example.org (the server refused \
             this password earlier and is asked again at"
        ),
        "{held}"
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    crate::login_gate::forget(&Login::caldav("acct", &login));
}

/// A 401 from a server that takes no Basic login (it offers Digest only)
/// says nothing about the password: it is a failure of its own, naming the
/// schemes the server offers, and the gate holds nothing, so the next
/// request still reaches the server; one that offers Basic among others
/// refuses the password.
#[tokio::test]
async fn a_401_without_basic_is_no_refused_password() {
    let (base, seen) = serve(vec![
        (
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"x\", nonce=\"n\", \
             qop=\"auth\"\r\nWWW-Authenticate: Negotiate"
                .into(),
            String::new(),
        ),
        ("HTTP/1.1 207 Multi-Status".into(), "<multistatus/>".into()),
        (
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"x\", nonce=\"n\", \
             Basic realm=\"x\""
                .into(),
            String::new(),
        ),
    ]);
    let login = login("digest-caldav@example.org", &base);
    let http = DavHttp::new("acct", &login, "pw".into()).unwrap();
    let request = DavRequest::new("PROPFIND", format!("{base}/dav/")).depth("0");
    let Err(DavFetchError::Transport(why)) = http.send(request.clone()).await else {
        panic!("a Digest-only 401 is no refused login");
    };
    let why = why.to_string();
    assert!(
        why.contains("HTTP Basic") && why.contains("Digest, Negotiate"),
        "{why}"
    );
    assert_eq!(http.send(request.clone()).await.unwrap().status, 207);
    let Err(DavFetchError::LoginRefused(_)) = http.send(request).await else {
        panic!("a 401 that offers Basic refuses the password");
    };
    assert_eq!(seen.lock().unwrap().len(), 3);
    crate::login_gate::forget(&Login::caldav("acct", &login));
}

/// No server at all is a transport failure, never a refusal.
#[tokio::test]
async fn no_server_is_a_transport_failure() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let http = DavHttp::new("acct", &login("nobody@example.org", &base), "pw".into()).unwrap();
    let answer = http
        .send(DavRequest::new("PROPFIND", format!("{base}/")))
        .await;
    assert!(matches!(answer, Err(DavFetchError::Transport(_))));
}
