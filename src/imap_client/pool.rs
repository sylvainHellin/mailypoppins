//! Persistent authenticated IMAP sessions, shared for the life of the process
//! (#0041).
//!
//! Until this module every IMAP operation paid a full TCP handshake, a TLS
//! handshake and a LOGIN: archiving three messages meant three logins, and a
//! sync of three mailboxes meant three more. The server does not care, but the
//! user waits for all of it, and on a phone-tethered link the login alone was
//! most of the `[TIMING]` line.
//!
//! The replacement is a checkout pool rather than a single session, because
//! IMAP allows exactly one SELECTed mailbox per connection: the parallel
//! per-mailbox fetch (#0005) genuinely needs N connections at once, and one
//! shared session would serialise it. What the pool changes is that those
//! connections *survive* the operation that opened them, so the next one
//! borrows an authenticated session instead of building one.
//!
//! This is the module that rewrites the "one session per operation" invariant
//! in `docs/architecture.md`, with the owner's approval, as the ticket says.
//!
//! # What makes reuse safe
//!
//! A pooled connection is a piece of server-side state that can rot while it
//! sits idle: the server may have dropped it (RFC 3501 permits an autologout
//! after 30 minutes), a NAT may have forgotten the mapping, and a previous
//! borrower may have left it SELECTed on some other mailbox.
//!
//! - Every borrower re-`SELECT`s what it needs. That is not a new rule; every
//!   call site already did it, because it could never assume a mailbox.
//! - A session idle longer than [`IDLE_MAX`] is closed rather than reused.
//! - A session idle longer than [`PROBE_AFTER`] is `NOOP`-probed on checkout;
//!   a probe that fails costs one round trip and yields a fresh login. This is
//!   also the keepalive: the probe is what tells a half-dead connection from a
//!   live one before an operation commits to it.
//! - A borrower whose operation failed [`PooledSession::poison`]s the session,
//!   so a connection abandoned mid-response can never hand its leftover bytes
//!   to the next borrower. Every conversion of a call site does this through
//!   [`PooledSession::check`].
//! - A borrower reaches the session for a command only through
//!   [`PooledSession::command`], which counts it mid-command until `check`
//!   settles the result, so a borrower dropped before then, a future cut off
//!   by a timeout, a cancelled pass or a `select!`, drops the connection
//!   rather than lend out its unread answer (PERSO-396, PERSO-415).
//!
//! # What is deliberately not pooled
//!
//! The IDLE watcher (`super::watch`). IDLE blocks its connection for its whole
//! duration, so it takes a dedicated one, which is the second connection the
//! ticket describes. Logging in and out is the least of its costs.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use log::{debug, info, warn};

use super::{open_imap_session, ImapSession};
use crate::config::ImapConfig;

/// How long a pooled session may sit idle before it is closed instead of
/// reused. RFC 3501 lets a server autologout after 30 minutes of inactivity,
/// so anything approaching that is more likely to be a corpse than a
/// connection, and proving otherwise costs the same round trip as reconnecting.
const IDLE_MAX: Duration = Duration::from_secs(10 * 60);

/// How long a pooled session may sit idle before checkout `NOOP`-probes it.
/// Below this the session was in use moments ago and the probe would be pure
/// latency; above it, one round trip buys the certainty that the next command
/// is not about to fail on a dead socket.
const PROBE_AFTER: Duration = Duration::from_secs(20);

/// How many idle sessions to keep per server. `fetch_concurrency` is clamped to
/// 8, so this is the widest the parallel fetch can ever open; more than that in
/// the pool would be connections nothing is going to borrow.
const MAX_IDLE_PER_KEY: usize = 8;

/// Connect attempts before a checkout gives up, and the pause before each
/// retry. A server that refused once often accepts a second later (Bridge
/// restarting, a laptop's link coming back), and the caller is a sync or a
/// queued op that would otherwise fail the whole pass over a blip.
const CONNECT_BACKOFF: [Duration; 2] = [Duration::from_millis(250), Duration::from_millis(1000)];

// ---------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------

/// The post-LOGIN capabilities this client acts on, read once per connection.
/// Gmail's `X-GM-EXT-1` is read off the same answer and kept on the session
/// itself ([`super::ImapStream::offers_gmail`], PERSO-211), since the functions
/// that act on it are handed a session and no capability set.
///
/// Read *post*-LOGIN deliberately: several servers advertise a poorer set
/// before authentication, and Gmail's CONDSTORE only appears afterwards.
///
/// Every field is "the server said so", never "the server probably does". The
/// capability matrix research is explicit that advertise != correct, so each of
/// these is a gate on trying a path, not a promise that it works; the paths
/// themselves all fall back (see `super::fetch`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServerCaps {
    /// RFC 7162 CONDSTORE: `SELECT (CONDSTORE)` reports HIGHESTMODSEQ and
    /// `FETCH ... (CHANGEDSINCE n)` returns only what changed since.
    pub condstore: bool,
    /// RFC 7162 QRESYNC. Implies CONDSTORE. Not used yet (#0081).
    pub qresync: bool,
    /// RFC 4315 UIDPLUS: `UID EXPUNGE` of exactly the named copies, which the
    /// draft mirror's delete and claim rest on, and which a move or delete
    /// takes over a plain `EXPUNGE` so it removes no message another client
    /// flagged `\Deleted`. The `APPENDUID` an append
    /// reads (PERSO-202) needs no gate: a server without UIDPLUS sends none.
    pub uidplus: bool,
    /// RFC 2177 IDLE, which the watcher already relies on.
    pub idle: bool,
}

impl ServerCaps {
    /// Read the capability set off the advertised atom names.
    ///
    /// Strict, per the ticket: whole-token equality on the name, nothing
    /// inferred from anything else. In particular QRESYNC is *not* taken to
    /// imply CONDSTORE even though RFC 7162 says it does, because a server that
    /// misreports one is not evidence about the other, and CONDSTORE is cheap
    /// to advertise honestly.
    ///
    /// The comparison is ASCII-case-insensitive because IMAP atoms are, and
    /// nothing else: `XCONDSTORE` is not CONDSTORE.
    fn from_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let mut out = Self::default();
        for name in names {
            for (flag, want) in [
                (&mut out.condstore, "CONDSTORE"),
                (&mut out.qresync, "QRESYNC"),
                (&mut out.uidplus, "UIDPLUS"),
                (&mut out.idle, "IDLE"),
            ] {
                *flag |= name.eq_ignore_ascii_case(want);
            }
        }
        out
    }

    /// The advertised names, for the log line and the ticket's "probe Proton
    /// Bridge and document it" acceptance criterion.
    pub fn summary(&self) -> String {
        let mut out: Vec<&str> = Vec::new();
        for (on, name) in [
            (self.condstore, "CONDSTORE"),
            (self.qresync, "QRESYNC"),
            (self.uidplus, "UIDPLUS"),
            (self.idle, "IDLE"),
        ] {
            if on {
                out.push(name);
            }
        }
        if out.is_empty() {
            "none of CONDSTORE/QRESYNC/UIDPLUS/IDLE".to_string()
        } else {
            out.join(" ")
        }
    }
}

// ---------------------------------------------------------------------------
// The pool
// ---------------------------------------------------------------------------

/// A session waiting to be borrowed, with what it knows about its server.
struct Idle {
    session: ImapSession,
    caps: ServerCaps,
    since: Instant,
}

type Pool = Mutex<HashMap<String, Vec<Idle>>>;

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// What makes two sessions interchangeable: the same server, the same user.
///
/// The credential is deliberately not part of the key. An IMAP session stays
/// authenticated when the stored password changes behind it, and keying on
/// the password would throw away a perfectly good connection for it.
fn key_of(config: &ImapConfig) -> String {
    format!("{}:{}/{}", config.host, config.port, config.username)
}

/// A borrowed session, returned to the pool when dropped.
///
/// Deliberately not `Deref<Target = ImapSession>`: the borrow has to go through
/// [`command`](Self::command) so that call sites read as "this is pooled" and
/// the settling discipline stays visible at the point where it matters.
pub struct PooledSession {
    key: String,
    caps: ServerCaps,
    /// `None` only after `into_inner`; a borrowed session always holds one.
    session: Option<ImapSession>,
    poisoned: bool,
    /// Lent through [`command`](Self::command) and not yet settled by
    /// [`check`](Self::check).
    in_flight: bool,
}

impl PooledSession {
    /// What the server advertised when this connection logged in.
    pub fn caps(&self) -> ServerCaps {
        self.caps
    }

    /// The connection under the session, for what it says of itself without
    /// a command (whether it offers Gmail's extensions).
    pub fn stream(&self) -> &super::ImapStream {
        self.session
            .as_ref()
            .expect("a borrowed session is present")
            .get_ref()
    }

    /// The session for a command whose result [`check`](Self::check) will
    /// read, the only way a borrower reaches it to send one. Until then the
    /// borrow counts as mid-command, so a borrower dropped before it, as a
    /// future cancelled mid-answer is (PERSO-396, PERSO-415), drops the
    /// connection rather than lending out its unread answer.
    ///
    /// Every borrower must `SELECT` before it assumes a mailbox: the previous
    /// borrower left the connection selected on something else.
    pub fn command(&mut self) -> &mut ImapSession {
        self.in_flight = true;
        self.session
            .as_mut()
            .expect("a borrowed session is present")
    }

    /// The session without the mid-command guard, for a test that leaves a
    /// connection in a state of its choosing (selected on a mailbox, say)
    /// and hands it back to the pool unsettled.
    #[cfg(test)]
    pub(crate) fn session(&mut self) -> &mut ImapSession {
        self.session
            .as_mut()
            .expect("a borrowed session is present")
    }

    /// Do not return this connection to the pool: its state is unknown.
    ///
    /// The case that matters is a command whose response was not read to the
    /// end, which leaves unread bytes in the stream that the next borrower
    /// would decode as the answer to *its* command. Cheap insurance: the cost
    /// of poisoning a healthy session is one reconnect.
    pub fn poison(&mut self) {
        self.poisoned = true;
    }

    /// Poison on error and pass the result through, so a call site can write
    /// `let mbox = pooled.check(op.await)?;` and cannot forget. The command
    /// [`command`](Self::command) lent the session for has ended either way.
    pub fn check<T, E>(&mut self, result: Result<T, E>) -> Result<T, E> {
        self.in_flight = false;
        if result.is_err() {
            self.poison();
        }
        result
    }

    /// Take the session out of the pool's care for good, for a caller that owns
    /// its connection for a long time (the IDLE watcher's shape).
    pub fn into_inner(mut self) -> ImapSession {
        self.session.take().expect("a borrowed session is present")
    }
}

impl Drop for PooledSession {
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        if self.poisoned {
            debug!("IMAP pool: dropping a poisoned session for {}", self.key);
            return;
        }
        if self.in_flight {
            debug!(
                "IMAP pool: dropping a session left mid-command for {}",
                self.key
            );
            return;
        }
        // A connection that went silent fails every command from then on,
        // whether or not its borrower poisoned it (PERSO-394).
        if session.get_ref().went_silent() {
            debug!("IMAP pool: dropping a session gone silent for {}", self.key);
            return;
        }
        // A `std::sync::Mutex` and not an async one on purpose: `Drop` cannot
        // await, and the critical section is a `Vec` push.
        let Ok(mut pool) = pool().lock() else { return };
        let idle = pool.entry(self.key.clone()).or_default();
        if idle.len() >= MAX_IDLE_PER_KEY {
            return;
        }
        idle.push(Idle {
            session,
            caps: self.caps,
            since: Instant::now(),
        });
    }
}

/// Borrow an authenticated session for `config`, reusing a pooled one when the
/// pool holds a live one and logging in when it does not.
///
/// The returned session's SELECT state is *not* specified: borrow, SELECT, use,
/// drop.
pub async fn checkout(config: &ImapConfig) -> Result<PooledSession> {
    let key = key_of(config);

    // Take candidates out under the lock and probe them outside it: the probe
    // is a network round trip and the lock is held by `Drop` on other tasks.
    loop {
        let Some(mut idle) = take_idle(&key) else {
            break;
        };
        if idle.since.elapsed() > IDLE_MAX {
            debug!("IMAP pool: {key} session idle too long, reconnecting");
            continue;
        }
        if idle.since.elapsed() <= PROBE_AFTER {
            return Ok(borrowed(key, idle));
        }
        match super::checked::Checked::noop_checked(&mut idle.session).await {
            Ok(()) => return Ok(borrowed(key, idle)),
            Err(e) => {
                debug!("IMAP pool: {key} session failed its NOOP probe ({e}), reconnecting");
                continue;
            }
        }
    }

    let (session, caps) = connect_with_backoff(config).await?;
    Ok(PooledSession {
        key,
        caps,
        session: Some(session),
        poisoned: false,
        in_flight: false,
    })
}

/// Make every session the pool keeps for `config` look idle `by` longer, so
/// a test reaches the `NOOP` probe of [`PROBE_AFTER`] without waiting it out.
#[cfg(test)]
pub(crate) fn age_idle_for_test(config: &ImapConfig, by: Duration) {
    let mut pool = pool().lock().expect("the pool");
    for idle in pool.get_mut(&key_of(config)).into_iter().flatten() {
        idle.since = idle
            .since
            .checked_sub(by)
            .expect("an instant that far back");
    }
}

/// Whether the last connection the pool logged in for each server and user
/// offered Gmail's extensions, by [`key_of`].
///
/// Kept beside the pool and not on [`ServerCaps`], which travels with one
/// connection: this is what a session opened outside the pool goes by
/// ([`super::open_imap_session`]), having read no capabilities of its own,
/// and what the server search renders its query by ([`super::is_gmail`]). Only a
/// `CAPABILITY` the server answered writes it, so a failed read leaves the
/// last answer standing.
fn gmail_offers() -> &'static Mutex<HashMap<String, bool>> {
    static OFFERS: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    OFFERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether `config`'s server offered [`super::GMAIL_EXTENSION`] to the last
/// connection the pool logged in for it, `None` when none has reported yet.
pub(super) fn offers_gmail(config: &ImapConfig) -> Option<bool> {
    gmail_offers().lock().ok()?.get(&key_of(config)).copied()
}

fn take_idle(key: &str) -> Option<Idle> {
    let mut pool = pool().lock().ok()?;
    pool.get_mut(key)?.pop()
}

fn borrowed(key: String, idle: Idle) -> PooledSession {
    PooledSession {
        key,
        caps: idle.caps,
        session: Some(idle.session),
        poisoned: false,
        in_flight: false,
    }
}

/// Log in, retrying on the transient failures a laptop produces constantly:
/// a link that just came back, a Bridge mid-restart, a server shedding load.
///
/// The last error is what surfaces, because it is the one that describes the
/// state the client is actually in. A login the server refused is not
/// retried (PERSO-296): it is an answer about the password, and asking again
/// with the same one only counts towards a lockout.
async fn connect_with_backoff(config: &ImapConfig) -> Result<(ImapSession, ServerCaps)> {
    let mut attempt = 0usize;
    loop {
        match open_imap_session(config).await {
            Ok(mut session) => {
                // Post-LOGIN CAPABILITY: several servers, Gmail among them,
                // advertise less before authentication.
                let (caps, gmail) =
                    match super::checked::Checked::capabilities_checked(&mut session).await {
                        Ok(names) => {
                            let gmail = names
                                .iter()
                                .any(|name| name.eq_ignore_ascii_case(super::GMAIL_EXTENSION));
                            if let Ok(mut offers) = gmail_offers().lock() {
                                offers.insert(key_of(config), gmail);
                            }
                            (
                                ServerCaps::from_names(names.iter().map(String::as_str)),
                                gmail,
                            )
                        }
                        // A server that went silent has no session to lend
                        // (PERSO-394): the checkout fails, and the next one
                        // dials afresh.
                        Err(e) if session.get_ref().went_silent() => {
                            return Err(anyhow::Error::new(e)
                                .context(format!("IMAP: CAPABILITY failed for {}", config.host)));
                        }
                        Err(e) => {
                            // Not fatal, and not a reason to poison the session
                            // either: an unknown capability set is the same as an
                            // empty one, which is the fully defensive path.
                            warn!("IMAP: CAPABILITY failed for {}: {e}", config.host);
                            (ServerCaps::default(), false)
                        }
                    };
                // This connection's own answer, whatever its account's last
                // one was (PERSO-211).
                session.get_mut().set_gmail(gmail);
                info!(
                    "IMAP: new session to {}:{} advertises {}{}",
                    config.host,
                    config.port,
                    caps.summary(),
                    if gmail {
                        ", and Gmail's X-GM-EXT-1"
                    } else {
                        ""
                    }
                );
                return Ok((session, caps));
            }
            Err(e) => {
                if crate::login_gate::login_rejected(&e).is_some() {
                    return Err(e);
                }
                let Some(pause) = CONNECT_BACKOFF.get(attempt).copied() else {
                    return Err(e);
                };
                warn!(
                    "IMAP: connection to {}:{} failed ({e}); retrying in {}ms",
                    config.host,
                    config.port,
                    pause.as_millis()
                );
                async_std::task::sleep(pause).await;
                attempt += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(port: u16) -> ImapConfig {
        // An account and a user of its own per call, since the list keys a
        // refused password by the user, it is one for the whole process,
        // and the OS gives a later test's server the port of an earlier one.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ImapConfig {
            account: format!("pool-{n}"),
            host: "127.0.0.1".into(),
            port,
            username: format!("nobody-{n}@example.com"),
            password: "unused".into(),
            accept_invalid_certs: false,
            fetch_concurrency: 4,
            body_fetch_deadline_secs: 30,
        }
    }

    /// PERSO-414: a server the OS gives the port an earlier test's server
    /// had inherits none of its refusals, the list being one for the whole
    /// process.
    #[test]
    fn a_refusal_left_on_a_port_reaches_no_later_server_on_it() {
        use crate::login_gate::{in_a_row_for_test, refuse_for_test, Login};
        refuse_for_test(Login::Imap(config(4243).login()));
        let later = Login::Imap(config(4243).login());
        // The secret `refuse_for_test` records a refusal of.
        assert_eq!(in_a_row_for_test(&later, "refused"), 0);
    }

    /// The reconnect half of the pool, over the one failure that is instant and
    /// deterministic offline: a refused connection.
    ///
    /// What is pinned is that a checkout retries rather than failing on the
    /// first refusal, and pauses between attempts. A laptop's link coming back,
    /// a Bridge mid-restart and a server shedding load all look like this, and
    /// before #0041 each of them failed the whole sync pass.
    #[test]
    fn a_refused_connection_is_retried_with_backoff_before_it_fails() {
        // Port 1 is reserved and nothing listens on it, so `connect` returns
        // ECONNREFUSED immediately and the elapsed time is the backoff itself.
        let started = Instant::now();
        let err = match futures::executor::block_on(checkout(&config(1))) {
            Ok(_) => panic!("nothing is listening on port 1"),
            Err(e) => e,
        };
        let waited = started.elapsed();

        let total: Duration = CONNECT_BACKOFF.iter().sum();
        assert!(
            waited >= total,
            "every backoff pause must have been taken: waited {waited:?}, expected >= {total:?}"
        );
        assert!(
            waited < total + Duration::from_secs(10),
            "and it must give up rather than retry forever: {waited:?}"
        );
        assert!(
            err.to_string().contains("Failed to connect"),
            "the surfaced error is the last real one, not a retry wrapper: {err}"
        );
    }

    /// A session lent for a command and dropped before `check` read its
    /// result, as a listing future cancelled mid-answer is (PERSO-396), is
    /// not lent out again, since its answer may still be on the wire; one
    /// whose command `check` settled goes back to the pool.
    #[test]
    fn a_session_dropped_mid_command_is_not_lent_again() {
        use super::super::fake_imap::{LoginPolicy, RejectingImapServer};

        let server = RejectingImapServer::start_with(LoginPolicy::Accept);
        let config = ImapConfig {
            accept_invalid_certs: true,
            ..config(server.port())
        };
        futures::executor::block_on(async {
            let mut settled = checkout(&config).await.expect("a session");
            let selected = settled.command().select("INBOX").await;
            settled.check(selected).expect("INBOX");
            drop(settled);
            let mut cut = checkout(&config).await.expect("a session");
            assert_eq!(server.logins(), 1, "the settled session was lent again");
            let _ = cut.command();
            drop(cut);
            let _fresh = checkout(&config).await.expect("a session");
            assert_eq!(
                server.logins(),
                2,
                "the session dropped mid-command was not lent again"
            );
        });
    }

    /// A login the server refuses is an answer about the password, not a blip
    /// (PERSO-296): asking again with the same password cannot succeed, and a
    /// provider may lock the account over it. So the daemon logs in once,
    /// and none of its own paths asks again with that password: not the
    /// checkout's quick retries, not the next sync's or drafts reconcile's
    /// checkout, not the IDLE watcher's own session. A new password is a new
    /// question and is asked.
    #[test]
    fn a_rejected_login_is_not_tried_again_until_the_password_changes() {
        use super::super::fake_imap::{RejectingImapServer, LOGIN_FAILED};

        let server = RejectingImapServer::start();
        let rejected = ImapConfig {
            password: "wrong".into(),
            accept_invalid_certs: true,
            ..config(server.port())
        };

        let err = match futures::executor::block_on(checkout(&rejected)) {
            Ok(_) => panic!("the fake server accepts no login"),
            Err(e) => e,
        };
        assert!(
            err.to_string().contains("LOGIN failed."),
            "the server's refusal ({LOGIN_FAILED}) is what surfaces: {err}"
        );
        assert_eq!(
            server.logins(),
            1,
            "a refused login is not retried like a refused connection"
        );

        // The next sync or drafts reconcile checks out again, and the watcher
        // opens a session of its own.
        assert!(futures::executor::block_on(checkout(&rejected)).is_err());
        assert!(futures::executor::block_on(open_imap_session(&rejected)).is_err());
        assert_eq!(
            server.logins(),
            1,
            "no path logs in again with the password the server refused"
        );

        let changed = ImapConfig {
            password: "changed".into(),
            ..rejected.clone()
        };
        assert!(futures::executor::block_on(checkout(&changed)).is_err());
        assert_eq!(server.logins(), 2, "a changed password is asked again");
    }

    /// PERSO-296: when a hold ends, one dial asks the server and the others
    /// that come while it is in flight are held, so four tasks racing at the
    /// end of a hold, with the server slow to refuse, cost one refusal and
    /// not four.
    #[test]
    fn one_dial_asks_when_a_hold_ends() {
        use super::super::fake_imap::RejectingImapServer;
        use futures::future::join_all;

        let server = RejectingImapServer::start();
        let rejected = ImapConfig {
            password: "wrong".into(),
            accept_invalid_certs: true,
            ..config(server.port())
        };
        let login = crate::login_gate::Login::Imap(rejected.login());
        assert!(futures::executor::block_on(open_imap_session(&rejected)).is_err());
        assert_eq!(server.logins(), 1);

        // The hold ends, and four tasks dial while the server takes its time.
        crate::login_gate::forget(&login);
        server.set_login_delay(std::time::Duration::from_millis(400));
        let answers =
            futures::executor::block_on(join_all((0..4).map(|_| open_imap_session(&rejected))));
        assert_eq!(server.logins(), 2, "one of the four asked the server");
        let held = answers
            .iter()
            .filter_map(|answer| answer.as_ref().err())
            .filter(|e| crate::login_gate::login_rejected(e).is_some_and(|r| r.from_list()))
            .count();
        assert_eq!(held, 3, "the three others were held, not queued");
    }

    /// Cancel the dial of `config` once `ready` says so, before it answers.
    fn cancel_dial_when(config: &ImapConfig, ready: impl Fn() -> bool) {
        use futures::future::{select, Either};
        futures::executor::block_on(async {
            let dial = Box::pin(open_imap_session(config));
            let sent = Box::pin(async {
                while !ready() {
                    async_std::task::sleep(Duration::from_millis(10)).await;
                }
            });
            match select(dial, sent).await {
                Either::Left(_) => panic!("the dial answered before it was cancelled"),
                Either::Right(((), dial)) => drop(dial),
            }
        });
    }

    /// PERSO-307: a dial of a password the server refused before, cancelled
    /// once its LOGIN reached the server, counts as one more step of the
    /// password's hold, as a LOGIN unanswered by the deadline does: the
    /// answer it never read may well have been a refusal. It used to free the
    /// row with nothing counted, so the next task sent the password again.
    #[test]
    fn a_dial_cancelled_after_its_login_went_out_is_a_step_of_its_hold() {
        use super::super::fake_imap::RejectingImapServer;
        use crate::login_gate::{in_a_row_for_test, login_rejected, Login};

        let server = RejectingImapServer::start();
        let rejected = ImapConfig {
            password: "wrong".into(),
            accept_invalid_certs: true,
            ..config(server.port())
        };
        let login = Login::Imap(rejected.login());
        assert!(futures::executor::block_on(open_imap_session(&rejected)).is_err());
        crate::login_gate::forget(&login);

        server.set_login_delay(Duration::from_secs(5));
        cancel_dial_when(&rejected, || server.logins() == 2);
        server.set_login_delay(Duration::ZERO);
        assert_eq!(in_a_row_for_test(&login, "wrong"), 2, "a step of the hold");
        let err = match futures::executor::block_on(open_imap_session(&rejected)) {
            Ok(_) => panic!("the fake server accepts no login"),
            Err(e) => e,
        };
        assert!(
            login_rejected(&err).is_some_and(|r| r.from_list()),
            "the next dial is answered from the list: {err:#}"
        );
        assert!(
            err.to_string().contains("has not answered a later login"),
            "held by the step, not by a mark left behind: {err:#}"
        );
        assert_eq!(server.logins(), 2);
    }

    /// A dial of a password the server refused before, cancelled before its
    /// LOGIN was written (a server that never greets), counts nothing and
    /// frees the row for the next dial.
    #[test]
    fn a_dial_cancelled_before_its_login_went_out_frees_the_row() {
        use crate::login_gate::{in_a_row_for_test, Login};

        // Bound and never accepted: the kernel completes the connect, and no
        // greeting ever comes.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("a localhost port");
        let port = silent.local_addr().expect("its address").port();
        let rejected = ImapConfig {
            // The secret `refuse_for_test` records a refusal of.
            password: "refused".into(),
            ..config(port)
        };
        let login = Login::Imap(rejected.login());
        crate::login_gate::refuse_for_test(login.clone());
        crate::login_gate::forget(&login);

        let started = Instant::now();
        cancel_dial_when(&rejected, || started.elapsed() > Duration::from_millis(200));
        assert_eq!(in_a_row_for_test(&login, "refused"), 1, "nothing counted");
        assert!(
            crate::login_gate::dial(&login, "refused").is_ok(),
            "the cancelled dial left no mark behind"
        );
    }

    /// PERSO-307: a LOGIN of a password the server refused before that ends
    /// with neither `OK` nor a refusal (the connection closed with no answer,
    /// a `BAD`, a `NO` with a code about something else) counts as one more
    /// step of the password's hold, as a LOGIN unanswered by the deadline
    /// does. It used to count nothing, so a server that drops a bad
    /// password's connection was sent it again on every pass.
    #[test]
    fn a_login_of_a_refused_password_ending_without_an_answer_is_a_step_of_its_hold() {
        use super::super::fake_imap::{LoginPolicy, RejectingImapServer};
        use crate::login_gate::{in_a_row_for_test, login_rejected, Login};

        for policy in [
            LoginPolicy::Hangup,
            LoginPolicy::Bad,
            LoginPolicy::Unavailable,
        ] {
            let server = RejectingImapServer::start();
            let rejected = ImapConfig {
                password: "wrong".into(),
                accept_invalid_certs: true,
                ..config(server.port())
            };
            let login = Login::Imap(rejected.login());
            assert!(futures::executor::block_on(open_imap_session(&rejected)).is_err());
            crate::login_gate::forget(&login);

            server.set_policy(policy);
            let err = match futures::executor::block_on(open_imap_session(&rejected)) {
                Ok(_) => panic!("the fake server accepts no login"),
                Err(e) => e,
            };
            assert!(
                login_rejected(&err).is_none(),
                "{policy:?}: no answer is no refusal: {err:#}"
            );
            assert_eq!(
                in_a_row_for_test(&login, "wrong"),
                2,
                "{policy:?}: a step of the hold"
            );
            let err = match futures::executor::block_on(open_imap_session(&rejected)) {
                Ok(_) => panic!("the fake server accepts no login"),
                Err(e) => e,
            };
            assert!(
                login_rejected(&err).is_some_and(|r| r.from_list()),
                "{policy:?}: the next dial is answered from the list: {err:#}"
            );
            assert_eq!(server.logins(), 2, "{policy:?}");
        }
    }

    /// A LOGIN of a password never refused that ends with neither `OK` nor a
    /// refusal records nothing, and the next dial asks the server.
    #[test]
    fn a_login_of_a_password_never_refused_ending_without_an_answer_records_nothing() {
        use super::super::fake_imap::{LoginPolicy, RejectingImapServer};
        use crate::login_gate::{in_a_row_for_test, Login};

        let server = RejectingImapServer::start_with(LoginPolicy::Hangup);
        let fresh = ImapConfig {
            password: "fresh".into(),
            accept_invalid_certs: true,
            ..config(server.port())
        };
        let login = Login::Imap(fresh.login());
        assert!(futures::executor::block_on(open_imap_session(&fresh)).is_err());
        assert_eq!(in_a_row_for_test(&login, "fresh"), 0, "nothing recorded");
        assert!(futures::executor::block_on(open_imap_session(&fresh)).is_err());
        assert_eq!(server.logins(), 2, "the next dial asked the server");
    }

    /// PERSO-296: a sync the user starts while a dial of the row is in
    /// flight asks the server at once, beside it, rather than being answered
    /// as held; it used to be told the server "is asked again at" the very
    /// time it was started.
    #[test]
    fn a_sync_the_user_starts_gets_past_a_dial_in_flight() {
        use super::super::fake_imap::RejectingImapServer;
        use crate::login_gate::{login_rejected, Login};

        let server = RejectingImapServer::start();
        let rejected = ImapConfig {
            password: "wrong".into(),
            accept_invalid_certs: true,
            ..config(server.port())
        };
        let login = Login::Imap(rejected.login());
        assert!(futures::executor::block_on(open_imap_session(&rejected)).is_err());
        crate::login_gate::forget(&login);

        server.set_login_delay(Duration::from_millis(400));
        let (_, user) = futures::executor::block_on(async {
            let tick = open_imap_session(&rejected);
            let user = async {
                while server.logins() < 2 {
                    async_std::task::sleep(Duration::from_millis(10)).await;
                }
                crate::login_gate::forget(&login);
                open_imap_session(&rejected).await
            };
            futures::join!(tick, user)
        });
        let err = match user {
            Ok(_) => panic!("the fake server accepts no login"),
            Err(e) => e,
        };
        assert!(
            login_rejected(&err).is_some_and(|r| !r.from_list()),
            "the user's sync asked the server: {err:#}"
        );
        assert_eq!(server.logins(), 3);
    }

    /// How long a test dial has. A test of the LOGIN step starts it at LOGIN
    /// ([`dial_past_the_login_deadline`]), as a loaded machine stretched the
    /// TLS handshake before it past this.
    const DIAL_DEADLINE: Duration = Duration::from_millis(300);

    /// How long a test holds the step its dial must not get past, far beyond
    /// [`DIAL_DEADLINE`]: a server answer arriving after it.
    const HELD: Duration = Duration::from_secs(30);

    /// The dial of `config` with [`DIAL_DEADLINE`], against a server holding
    /// `step` for [`HELD`] or more, which must end at the deadline rather
    /// than at the server's answer, as no refusal, with an error naming the
    /// server, `step` and the deadline. The time bound stops at [`HELD`]: a
    /// dial that waited for the answer takes at least that, and a tighter
    /// bound would race the machine's load again.
    fn dial_past_the_deadline(config: &ImapConfig, step: &str) {
        use super::super::open_imap_session_within;
        let started = Instant::now();
        let err = match futures::executor::block_on(open_imap_session_within(config, DIAL_DEADLINE))
        {
            Ok(_) => panic!("the dial got no answer"),
            Err(e) => e,
        };
        let took = started.elapsed();
        assert!(
            took >= DIAL_DEADLINE && took < HELD,
            "the dial ended at its deadline, not before it nor at the server's answer: {took:?}"
        );
        assert!(
            crate::login_gate::login_rejected(&err).is_none(),
            "no answer is no refusal: {err:#}"
        );
        let text = err.to_string();
        assert!(
            text.contains(&format!("127.0.0.1:{}", config.port)) && text.contains(step),
            "the error names the server and the step: {text}"
        );
        assert!(
            text.contains(&format!("within {DIAL_DEADLINE:?}")),
            "the error names this dial's deadline: {text}"
        );
    }

    /// [`dial_past_the_deadline`] at the LOGIN step, with the deadline
    /// started as the LOGIN starts: the greeting, STARTTLS and the TLS
    /// handshake before it take what the machine gives them.
    fn dial_past_the_login_deadline(config: &ImapConfig) {
        super::super::deadline_from_login::during(|| dial_past_the_deadline(config, "login"));
    }

    /// PERSO-296: a LOGIN of a password the server refused before, answered
    /// only after the dial's deadline, counts as one more step of the
    /// password's hold, since the late answer may well be a refusal: the row
    /// holds from then on and the next dial is answered from the list. It
    /// used to free the row with nothing counted, so a server slower than
    /// the deadline to refuse was asked at tick and watcher cadence.
    #[test]
    fn a_login_of_a_refused_password_unanswered_by_the_deadline_is_a_step_of_its_hold() {
        use super::super::fake_imap::RejectingImapServer;
        use crate::login_gate::{in_a_row_for_test, login_rejected, Login};

        let server = RejectingImapServer::start();
        let rejected = ImapConfig {
            password: "wrong".into(),
            accept_invalid_certs: true,
            ..config(server.port())
        };
        let login = Login::Imap(rejected.login());
        assert!(futures::executor::block_on(open_imap_session(&rejected)).is_err());
        crate::login_gate::forget(&login);

        server.set_login_delay(HELD);
        dial_past_the_login_deadline(&rejected);
        assert_eq!(in_a_row_for_test(&login, "wrong"), 2, "a step of the hold");
        // The server's late NO comes and goes.
        server.set_login_delay(Duration::ZERO);
        let late = Instant::now();
        while server.passwords().len() < 2 {
            assert!(late.elapsed() < HELD, "the held LOGIN was answered");
            std::thread::sleep(Duration::from_millis(10));
        }
        let err = match futures::executor::block_on(open_imap_session(&rejected)) {
            Ok(_) => panic!("the fake server accepts no login"),
            Err(e) => e,
        };
        assert!(
            login_rejected(&err).is_some_and(|r| r.from_list()),
            "the next dial is answered from the list: {err:#}"
        );
        assert_eq!(server.logins(), 2, "the refusal and the unanswered login");
        assert_eq!(in_a_row_for_test(&login, "wrong"), 2);
    }

    /// PERSO-296: a LOGIN of a password never refused, unanswered by the
    /// deadline, records nothing, and the next dial asks the server.
    #[test]
    fn a_login_of_a_password_never_refused_unanswered_by_the_deadline_records_nothing() {
        use super::super::fake_imap::RejectingImapServer;
        use crate::login_gate::{in_a_row_for_test, Login};

        let server = RejectingImapServer::start();
        let fresh = ImapConfig {
            password: "fresh".into(),
            accept_invalid_certs: true,
            ..config(server.port())
        };
        let login = Login::Imap(fresh.login());
        server.set_login_delay(HELD);
        dial_past_the_login_deadline(&fresh);
        assert_eq!(in_a_row_for_test(&login, "fresh"), 0, "nothing recorded");

        server.set_login_delay(Duration::ZERO);
        assert!(futures::executor::block_on(open_imap_session(&fresh)).is_err());
        assert_eq!(server.logins(), 2, "the next dial asked the server");
    }

    /// PERSO-296: a dial that runs out of time before its LOGIN was written
    /// (a server that never greets) counts nothing, even for a password the
    /// server refused before: the server was never asked, and the row is free
    /// for the next dial. Run under the deadline as production runs it, with
    /// no TLS work before the held greeting, it also pins that the deadline
    /// covers the steps before LOGIN.
    #[test]
    fn a_deadline_before_the_login_was_written_counts_nothing() {
        use crate::login_gate::{in_a_row_for_test, Login, LoginRejected};

        // Bound and never accepted: the kernel completes the connect, and no
        // greeting ever comes.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("a localhost port");
        let port = silent.local_addr().expect("its address").port();
        let rejected = ImapConfig {
            password: "wrong".into(),
            ..config(port)
        };
        let login = Login::Imap(rejected.login());
        let refusal = LoginRejected::new(
            mp_protocol::account::RejectedLogin::Imap,
            "no response: LOGIN failed.".into(),
        );
        crate::login_gate::record(&login, "wrong", &refusal);
        crate::login_gate::forget(&login);

        dial_past_the_deadline(&rejected, "greeting");
        assert_eq!(in_a_row_for_test(&login, "wrong"), 1, "nothing counted");
        assert!(
            crate::login_gate::dial(&login, "wrong").is_ok(),
            "the row is free for the next dial"
        );
    }

    /// A `NO [UNAVAILABLE]` to LOGIN is the server down for maintenance, and
    /// Gmail's `NO [ALERT] Too many simultaneous connections.` the account
    /// over its connection limit, not answers about the password (RFC 5530):
    /// each is retried with backoff as a refused connection is, and nothing
    /// is held against the password.
    #[test]
    fn a_login_the_server_answers_with_another_code_is_retried_as_before() {
        use super::super::fake_imap::{
            LoginPolicy, RejectingImapServer, LOGIN_ALERT, LOGIN_UNAVAILABLE,
        };

        for (policy, answer, shown) in [
            (
                LoginPolicy::Unavailable,
                LOGIN_UNAVAILABLE,
                "User's backend down for maintenance",
            ),
            (
                LoginPolicy::Alert,
                LOGIN_ALERT,
                "Too many simultaneous connections.",
            ),
        ] {
            let server = RejectingImapServer::start_with(policy);
            let passing = ImapConfig {
                password: "right".into(),
                accept_invalid_certs: true,
                ..config(server.port())
            };

            let err = match futures::executor::block_on(checkout(&passing)) {
                Ok(_) => panic!("the fake server lets no login in"),
                Err(e) => e,
            };
            assert!(
                err.to_string().contains(shown),
                "the server's answer ({answer}) is what surfaces: {err}"
            );
            assert!(crate::login_gate::login_rejected(&err).is_none(), "{err}");
            assert_eq!(
                server.logins(),
                1 + CONNECT_BACKOFF.len(),
                "every backoff attempt logged in ({answer})"
            );

            server.set_policy(LoginPolicy::Accept);
            assert!(futures::executor::block_on(checkout(&passing)).is_ok());
            assert_eq!(
                server.logins(),
                2 + CONNECT_BACKOFF.len(),
                "the next checkout asked again, and got in ({answer})"
            );
        }
    }

    /// Whether a server is Gmail is written only by a `CAPABILITY` the server
    /// answered (PERSO-211). A connection whose `CAPABILITY` fails knows
    /// nothing of its own and is sent no Gmail item, and the record the
    /// connection before it wrote stands: the server search and the
    /// re-thread's first gate go on reading Gmail. Written `false` by the
    /// failure, one refused `CAPABILITY` made the account an ordinary IMAP
    /// server until a later connection read it again.
    #[test]
    fn a_capability_read_that_fails_leaves_the_last_gmail_answer_standing() {
        use super::super::fake_imap::{LoginPolicy, RejectingImapServer};

        let server = RejectingImapServer::start_with(LoginPolicy::Accept);
        server.set_gmail(true);
        let config = ImapConfig {
            password: "right".into(),
            accept_invalid_certs: true,
            ..config(server.port())
        };
        futures::executor::block_on(async {
            // Held, so the next checkout opens a connection of its own.
            let mut answered = checkout(&config).await.unwrap();
            assert!(answered.session().get_ref().offers_gmail());
            assert_eq!(offers_gmail(&config), Some(true));

            server.refuse("CAPABILITY", Some("NO [UNAVAILABLE] Temporary failure"));
            let mut unanswered = checkout(&config).await.unwrap();
            assert_eq!(
                server.commands(),
                ["CAPABILITY", "CAPABILITY"],
                "the second connection asked too, and was refused"
            );
            assert!(
                !unanswered.session().get_ref().offers_gmail(),
                "a connection that read no capabilities is sent no Gmail item"
            );
            assert_eq!(
                offers_gmail(&config),
                Some(true),
                "the failed read wrote nothing over the last answer"
            );
            assert!(
                super::super::is_gmail(&config),
                "so the server is still searched as Gmail"
            );
        });
    }

    /// Two sessions are interchangeable when they are the same user on the same
    /// server, and the credential is not part of that: a changed password
    /// must not orphan a live connection.
    #[test]
    fn the_pool_key_is_the_server_and_the_user_and_not_the_credential() {
        let base = |user: &str, port: u16, password: &str| ImapConfig {
            account: String::new(),
            host: "imap.example.com".into(),
            port,
            username: user.into(),
            password: password.into(),
            accept_invalid_certs: false,
            fetch_concurrency: 4,
            body_fetch_deadline_secs: 30,
        };
        assert_eq!(
            key_of(&base("a@x", 993, "first-password")),
            key_of(&base("a@x", 993, "changed-password")),
            "a changed password must not orphan a live session"
        );
        assert_ne!(
            key_of(&base("a@x", 993, "t")),
            key_of(&base("b@x", 993, "t"))
        );
        assert_ne!(
            key_of(&base("a@x", 993, "t")),
            key_of(&base("a@x", 143, "t"))
        );
    }

    /// The gate is an exact token match and nothing is inferred, including the
    /// QRESYNC-implies-CONDSTORE rule RFC 7162 actually states: a server that
    /// misreports one is not evidence for the other.
    #[test]
    fn capabilities_are_read_strictly_off_the_advertised_names() {
        let parse = |line: &str| ServerCaps::from_names(line.split(' '));

        // Dovecot's full ladder.
        let dovecot = parse("IMAP4rev1 CONDSTORE QRESYNC UIDPLUS IDLE MOVE");
        assert_eq!(
            dovecot,
            ServerCaps {
                condstore: true,
                qresync: true,
                uidplus: true,
                idle: true
            }
        );
        assert_eq!(dovecot.summary(), "CONDSTORE QRESYNC UIDPLUS IDLE");

        // Gmail: CONDSTORE but never QRESYNC.
        let gmail = parse("IMAP4rev1 UIDPLUS IDLE CONDSTORE ENABLE X-GM-EXT-1");
        assert!(gmail.condstore && gmail.uidplus && gmail.idle);
        assert!(!gmail.qresync, "Gmail has never implemented QRESYNC");

        // Proton Bridge (Gluon): neither, so the heuristic path and nothing
        // else. This is the daily driver, and the assertion that keeps the
        // delta paths from being reachable there by accident.
        let proton = parse("IMAP4rev1 IDLE UNSELECT UIDPLUS MOVE ID");
        assert!(!proton.condstore && !proton.qresync);
        assert!(proton.uidplus && proton.idle);

        // Nothing advertised is the fully defensive answer, and so is a
        // CAPABILITY that could not be read at all.
        let bare = parse("IMAP4rev1");
        assert_eq!(bare, ServerCaps::default());
        assert_eq!(bare.summary(), "none of CONDSTORE/QRESYNC/UIDPLUS/IDLE");

        // No inference: QRESYNC alone does not switch CONDSTORE on, even though
        // RFC 7162 says it implies it.
        assert!(!parse("IMAP4rev1 QRESYNC").condstore);
        // ...and a substring is not a token, while case is not significant,
        // because IMAP atoms are case-insensitive.
        assert!(!parse("IMAP4rev1 XCONDSTORE CONDSTORE-LIKE").condstore);
        assert!(parse("IMAP4rev1 CondStore").condstore);
    }
}
