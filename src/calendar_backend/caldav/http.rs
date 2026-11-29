//! The HTTP transport of the CalDAV backend (PERSO-257): [`DavHttp`], the
//! [`DavFetch`] that sends each request over reqwest with HTTP Basic, the
//! login every CalDAV server takes (RFC 4791 9.3 leaves it to HTTP).
//!
//! Basic sends the password with every request, so every request is a login
//! and goes through the daemon's login gate ([`crate::login_gate`],
//! PERSO-296) as the CalDAV login of the account: a password the gate holds
//! is [`DavFetchError::LoginRefused`] without a request, a 401 is reported
//! refused, any other answer accepted, and a failure once the request may
//! have reached the server (a timeout, a reset) unanswered, which counts as
//! a step of the hold of a password refused before and nothing for one
//! never refused. A failure to connect reached nobody and counts nothing.
//! A 401 whose challenges offer no Basic (a server that takes Digest only)
//! says nothing about the password: it is a failure of its own and counts
//! as unanswered, so it never holds the password, which an IMAP login of
//! the same user may share; a 401 without a challenge is a refusal.
//!
//! Redirects are followed here, by hand, keeping the method, the headers
//! and the body (`/.well-known/caldav` answers 301 on Zimbra, and a
//! `PROPFIND` must stay one), and only on the server the login names: a
//! redirect to another host or to plain HTTP comes back as the answer it
//! is, so the password never goes where the configuration does not send it.

use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use log::warn;
use mp_protocol::account::RejectedLogin;

use super::dav::{DavFetch, DavFetchError, DavRequest, DavResponse};
use crate::config::CaldavLogin;
use crate::login_gate::{self, Login, LoginRejected};

/// How long a TCP connect and its TLS handshake may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// How long one request may take: a calendar's thirteen-month window of
/// calendar data takes seconds.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// The most redirects one request follows.
const MAX_REDIRECTS: usize = 5;

/// The transport of one account's CalDAV login.
pub struct DavHttp {
    client: reqwest::Client,
    login: Login,
    username: String,
    password: String,
    /// The host the login names, the only one a redirect is followed to.
    host: String,
    /// Plain `http` allowed, for the tests' loopback server only.
    allow_plain: bool,
}

impl DavHttp {
    /// The transport of `account`, logging in as `login` with `password`.
    pub fn new(account: &str, login: &CaldavLogin, password: String) -> Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("building the CalDAV HTTP client")?;
        Ok(DavHttp {
            client,
            login: Login::caldav(account, login),
            username: login.username.clone(),
            password,
            host: login.host.clone(),
            allow_plain: false,
        })
    }

    /// The transport also reaching `http` URLs, for a loopback server.
    #[cfg(test)]
    fn allowing_plain_http(mut self) -> Self {
        self.allow_plain = true;
        self
    }

    /// Whether `url` is one the password may go to: `https` (or `http` in
    /// a test) on the login's host.
    fn reaches(&self, url: &reqwest::Url, first: bool) -> bool {
        let scheme = url.scheme() == "https" || (self.allow_plain && url.scheme() == "http");
        let host = url
            .host_str()
            .is_some_and(|host| host.eq_ignore_ascii_case(&self.host));
        scheme && (host || (first && self.allow_plain))
    }

    /// One request, through the gate, with no redirect followed.
    async fn once(
        &self,
        request: &DavRequest,
        url: &reqwest::Url,
    ) -> Result<DavResponse, DavFetchError> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|e| DavFetchError::Transport(anyhow!("method {}: {e}", request.method)))?;
        let mut builder = self
            .client
            .request(method, url.clone())
            .basic_auth(&self.username, Some(&self.password));
        if let Some(depth) = request.depth {
            builder = builder.header("Depth", depth);
        }
        for (name, value) in &request.headers {
            builder = builder.header(*name, value);
        }
        if let Some((kind, body)) = &request.body {
            builder = builder.header("Content-Type", *kind).body(body.clone());
        }
        let mut dial = login_gate::dial(&self.login, &self.password)
            .map_err(|held| DavFetchError::LoginRefused(held.to_string()))?;
        let answer = match builder.send().await {
            Ok(answer) => answer,
            Err(error) => {
                if !error.is_connect() {
                    dial.unanswered();
                }
                return Err(DavFetchError::Transport(anyhow::Error::new(error)));
            }
        };
        let status = answer.status().as_u16();
        let schemes = challenges(answer.headers());
        if status == 401 && !schemes.is_empty() && !offers_basic(&schemes) {
            // An answer about the login scheme, not about the password.
            dial.unanswered();
            return Err(DavFetchError::Transport(anyhow!(
                "the CalDAV server at {} takes no HTTP Basic login, the only one mp speaks (it \
                 offers {})",
                self.host,
                schemes.join(", ")
            )));
        }
        if status == 401 {
            warn!(
                "[calendar] the CalDAV server at {} refused the login of {}",
                self.host, self.username
            );
            let why = format!("HTTP 401 for {}", self.username);
            let rejected = dial.refused(&LoginRejected::new(RejectedLogin::Caldav, why));
            return Err(DavFetchError::LoginRefused(rejected.to_string()));
        }
        dial.accepted();
        let headers = answer
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_string(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect();
        let body = answer
            .text()
            .await
            .map_err(|e| DavFetchError::Transport(anyhow!("reading the answer: {e}")))?;
        Ok(DavResponse {
            url: url.to_string(),
            status,
            headers,
            body,
        })
    }
}

/// The schemes the `WWW-Authenticate` challenges of an answer offer, in
/// order (`Basic`, `Digest`, ...): each challenge's first word, a header
/// holding several challenges split at its commas, a parameter
/// (`nonce="..."`) left out.
fn challenges(headers: &reqwest::header::HeaderMap) -> Vec<String> {
    headers
        .get_all(reqwest::header::WWW_AUTHENTICATE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|piece| piece.split_whitespace().next())
        .filter(|word| !word.contains('='))
        .map(str::to_string)
        .collect()
}

/// Whether `schemes` offer HTTP Basic.
fn offers_basic(schemes: &[String]) -> bool {
    schemes
        .iter()
        .any(|scheme| scheme.eq_ignore_ascii_case("Basic"))
}

impl DavFetch for DavHttp {
    /// Send `request`, following redirects on the login's server.
    async fn send(&self, request: DavRequest) -> Result<DavResponse, DavFetchError> {
        let mut url = reqwest::Url::parse(&request.url).map_err(|e| {
            DavFetchError::Transport(anyhow!("{:?} is not a URL: {e}", request.url))
        })?;
        if !self.reaches(&url, true) {
            return Err(DavFetchError::Transport(anyhow!(
                "{url} is not on the CalDAV server the account names ({})",
                self.host
            )));
        }
        for _ in 0..=MAX_REDIRECTS {
            let answer = self.once(&request, &url).await?;
            let next = match (answer.status, answer.header("Location")) {
                (301 | 302 | 303 | 307 | 308, Some(location)) => url.join(location).ok(),
                _ => None,
            };
            match next {
                Some(next) if next.host_str() == url.host_str() && self.reaches(&next, false) => {
                    url = next;
                }
                _ => return Ok(answer),
            }
        }
        Err(DavFetchError::Transport(anyhow!(
            "the CalDAV server redirected {} more than {MAX_REDIRECTS} times",
            request.url
        )))
    }
}

#[cfg(test)]
mod tests;
