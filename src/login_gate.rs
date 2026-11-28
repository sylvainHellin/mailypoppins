//! The logins a server refused, and the gate that keeps the daemon from
//! asking again (PERSO-296).
//!
//! A login the server answered about the credential is not a blip: asking
//! again with the same password, or the same refresh token, cannot succeed,
//! and a provider may lock the account over a run of failed logins. Before
//! this module the daemon asked about six times a minute, through the IMAP
//! pool's quick retries, every sync tick, the drafts reconcile, the IDLE
//! watcher and the outbox drain, and its health check still said the account
//! was fine.
//!
//! Three logins go through the gate, each named by a [`Login`]:
//!
//! - the IMAP login, in [`crate::imap_client::open_imap_session`], refused by
//!   a `NO` about the password;
//! - the SMTP login, in [`crate::send::submit`], refused by a `535` or a reply
//!   carrying the enhanced code `5.7.8`;
//! - a Graph account's token refresh, in [`crate::graph::access_token`],
//!   refused by `invalid_grant` (the refresh token is revoked or expired);
//! - the Exchange Web Services login of an EWS calendar (PERSO-256), in
//!   `calendar_backend::ews::http`, refused by an HTTP 401 to the NTLM type
//!   3. Its user is the directory account the IMAP login presents at TUM, so
//!   it shares that login's row: TUM counts refusals per account whatever
//!   the protocol (`an_ews_login_shares_the_row_of_the_imap_login_of_its_user_and_password`).
//!
//! Each asks the gate first ([`dial`]), and the gate keeps a row per
//! refused secret. What each promise below rests on is named after it.
//!
//! # What a row is
//!
//! A row is a login identity and a hash of the refused secret, not a login.
//! The identity of a password login is its user name, ASCII-lowercased, and
//! not its host or its account, so these share one row:
//!
//! - an account's IMAP and SMTP logins presenting one user and one password
//!   on two hosts, the TUM's case (`one_user_and_password_on_two_hosts_is_one_row`);
//! - two configured accounts logging in as one user with one password
//!   (`two_accounts_as_one_user_are_one_row`).
//!
//! Two user names are two rows even with one password, so a typo in one
//! neither holds nor resets the other (`two_users_with_one_password_are_two_rows`),
//! and two passwords are two rows (`a_password_changed_at_one_login_follows_its_own_row`).
//! A Graph sign-in's identity is its account, its secret the refresh token.
//! The case this keying gets wrong, and is accepted: two unrelated servers
//! with one user name and one password share a row, so a refusal at one
//! holds the other and a success at one resets the other's count. Mail user
//! names are nearly always full addresses, and keying by host would split
//! the TUM's two hosts, the case the schedule exists for.
//!
//! # The hold
//!
//! While a row's hold runs, every login of the row fails at once with a
//! [`LoginRejected`] without dialling, the SMTP login after an IMAP refusal
//! included, and the answer names the login the server refused it at and the
//! time the server is asked again
//! (`a_password_refused_at_the_imap_login_holds_the_smtp_login`,
//! `a_held_refusal_names_the_time_the_server_is_asked_again`). The hold of a
//! password is 2 minutes after its first refusal in a row, 10 after the
//! second and an hour from the third on, counted at every login of the row
//! (`a_password_is_held_two_minutes_then_ten_then_an_hour`,
//! `a_refusal_at_either_login_counts_for_both`): a server that refuses a
//! correct password for a minute (the TUM server answered `NO LOGIN failed.`
//! to one twice 30 s apart, and took it on the attempts around) stops the
//! mail for minutes. A Graph sign-in is held an hour from its first refusal,
//! since `invalid_grant` is Entra's final word on the refresh token
//! (`a_graph_sign_in_is_held_an_hour_from_the_first_refusal`).
//!
//! When a hold ends, the first dial of the row marks it in flight and every
//! other dial of the row is answered as held until it answers, told that a
//! login with the password is being tried right now rather than a time
//! (`a_dial_held_by_one_in_flight_says_a_login_is_being_tried`); the mark is a
//! guard ([`Dial`]) that clears on a success, a refusal, any other error, a
//! timeout and a cancelled task alike (`a_dial_in_flight_holds_the_others_of_its_row`,
//! `imap_client::pool`'s `one_dial_asks_when_a_hold_ends` and
//! `a_dial_cancelled_before_its_login_went_out_frees_the_row`).
//!
//! No dial keeps its mark past [`LOGIN_DEADLINE`]. A login that may have
//! reached the server and got no answer by then, made with a secret the row
//! holds a refusal of, counts as one more step of the row's hold, holding
//! from then on exactly as a refusal would, since the missing answer may
//! well have been one; the answer from the list then says the server has not
//! answered a later login (`an_unanswered_login_of_a_refused_password_is_a_step_of_its_hold`).
//! A secret never refused has no row, and its unanswered dial counts
//! nothing. The deadline of each dial:
//!
//! - the IMAP dial has it from the end of its TCP connect; one that runs out
//!   in the LOGIN counts, one that runs out before LOGIN is written (the
//!   greeting, STARTTLS, the TLS handshake) counts nothing (`imap_client::pool`'s
//!   `a_login_of_a_refused_password_unanswered_by_the_deadline_is_a_step_of_its_hold`,
//!   `a_login_of_a_password_never_refused_unanswered_by_the_deadline_records_nothing`,
//!   `a_deadline_before_the_login_was_written_counts_nothing`). Any other
//!   outcome once the LOGIN step started that is neither `OK` nor a refusal
//!   (the connection closed or reset, a `BAD`, a `NO` about something else,
//!   the task cancelled) counts as such a login too (PERSO-307:
//!   `a_login_of_a_refused_password_ending_without_an_answer_is_a_step_of_its_hold`,
//!   `a_dial_cancelled_after_its_login_went_out_is_a_step_of_its_hold`);
//! - an SMTP submission has it from the start of the send, the connect, the
//!   greeting, EHLO and TLS included, and since lettre does not say whether
//!   AUTH went out, every unanswered deadline counts; the send goes on, and
//!   its answer is reported when it comes (`crate::send`'s
//!   `an_smtp_login_unanswered_by_the_deadline_is_a_step_of_its_hold`,
//!   `a_slow_greeting_past_the_deadline_holds_the_imap_login_of_a_shared_password`).
//!   A send that ends before the login was answered with neither a reply
//!   past it nor a refusal (a connection closed or reset, another reply,
//!   the task cancelled) counts as such a login too, for the same reason,
//!   unless lettre raised it before AUTH for certain: a connect, TLS or
//!   client error (PERSO-307: `an_smtp_login_ending_without_an_answer_is_a_step_of_its_hold`,
//!   `an_smtp_send_cancelled_after_auth_is_a_step_of_its_hold`). A send
//!   whose login was counted so and then ended without an answer stops
//!   there, its later recipients left retryable, so one send to many
//!   recipients sends the password once per step and not once per
//!   recipient (`an_smtp_login_of_a_refused_password_ending_without_an_answer_stops_the_send`,
//!   `an_smtp_login_past_the_deadline_ending_without_an_answer_stops_the_send`).
//!   A connect that never completes fails first, at the transport's 30 s
//!   connect timeout, as an error that counts nothing, since nothing reached
//!   the server; a greeting or EHLO stalled after the connect still counts
//!   (`an_smtp_connect_that_never_completes_is_no_step_of_the_hold`);
//! - the Graph token refresh has it for its whole request and counts at it
//!   (`crate::graph`'s `a_refresh_unanswered_by_the_deadline_counts_only_for_a_refused_token`);
//! - the EWS login has it from the end of its TCP connect, over the TLS
//!   handshake and both NTLM legs; one that runs out once the type 3's write
//!   started counts, even with its body unsent, one that runs out before
//!   counts nothing, since no password reached the server
//!   (`calendar_backend::ews::http`'s
//!   `an_unanswered_type_3_steps_the_hold_of_a_refused_password_only` and
//!   `a_type_3_cut_off_after_its_head_steps_the_hold_of_a_refused_password`).
//!   Any other outcome after the type 3 that is neither a 401 nor an answer
//!   past the login (another status, a reset, the call's timeout cancelling
//!   it) counts as such a login too
//!   (`an_outcome_after_the_type_3_that_is_no_answer_steps_a_refused_password_only`),
//!   as the IMAP dial does.
//!
//! A mark older than `MARK_LIFETIME` holds nothing whatever left it
//! (`a_mark_older_than_any_dial_is_free`). So a wrong password reaches the
//! server 3 times in the first hour after its first refusal and once an hour
//! after, a server slower than the deadline to answer included, with the
//! sync tick, the IDLE watcher and the outbox drain racing at every hold
//! end, until the user acts
//! (`one_wrong_password_is_asked_three_times_in_the_first_hour_and_once_an_hour_after`).
//! A secret never refused carries no mark and is dialled by as many tasks
//! as ask, as the pool opens its sessions (`a_secret_never_refused_is_dialled_concurrently`),
//! so the first refusal of a new password may come back from every dial
//! under way then, at most one per task that dials (the sync tick, the IDLE
//! watcher, the outbox drain); they count as one refusal, and the next step
//! is one dial (`the_first_refusal_of_a_new_password_is_met_by_the_dials_under_way`).
//!
//! The hold ends early when the user acts, through [`forget`] or
//! [`forget_account`]: stores a password (`config.set_password`), signs in
//! again (`config.oauth2_login`), or starts what needs the login (a sync for
//! the IMAP login, the EWS login and the Graph sign-in, a calendar rebuild
//! for the EWS login, a send for the SMTP login and the Graph sign-in). That ends the hold of the secret the login dials with,
//! read where its dial reads it, for every login of its row, and of no other
//! secret: a send lets an IMAP password that differs from the SMTP one stay
//! held (`the_user_acting_on_a_login_not_seen_yet_ends_only_its_own_secrets_hold`).
//! It lets go of a dial of the row in flight as well, so the user's own dial
//! asks the server at once, beside it, at the cost of one more login per
//! user action, and the superseded dial's late end leaves the user's mark
//! alone (`the_user_acting_gets_past_a_dial_in_flight`, and end to end
//! `imap_client::pool`'s `a_sync_the_user_starts_gets_past_a_dial_in_flight`).
//! The count stays, so a refusal right after is the next in the row
//! (`the_user_acting_ends_the_hold_for_both_logins_and_keeps_the_row`).
//!
//! # The end of a row
//!
//! A row, count and all, ends when a login of the row succeeds with the
//! secret, since the server just took it (`a_success_at_either_login_resets_both`;
//! an SMTP login counts as a success once the server answered past it, even
//! when every recipient is refused, and at that first reply, so its mark
//! ends there and not after the last recipient's upload:
//! `crate::send`'s `a_login_taken_with_every_recipient_refused_resets_the_count`
//! and `an_smtp_login_answered_ends_the_mark_before_the_last_recipient`),
//! when no login is attempted with its identity and secret any more
//! (`a_replaced_password_drops_its_row`), and when the daemon restarts. A new
//! secret has no row, so it is asked at once.
//!
//! # A restart forgets
//!
//! The list lives in the daemon's memory only, so a restart forgets every
//! hold and every count, and its first contact with a wrong password costs
//! up to three logins again, one per task that dials (the sync tick, the IDLE
//! watcher, the outbox drain). A profile daemon stops a minute after its last
//! client and starts with the next command, so it asks the server again at
//! every start, up to three logins each time, however often the server
//! refused the password before; the default profile's daemon does not stop
//! when idle, so only a manual restart or a reinstall forgets its holds. The
//! list is not kept on disk.
//!
//! # What the clients read
//!
//! The health check and `account.credentials` read no secret: they report a
//! login refused while the row of the secret it was last attempted with
//! holds, so the SMTP login of a shared password is reported once it was
//! attempted within the hold, and a dial in flight is not reported
//! (`a_dial_in_flight_holds_the_others_of_its_row`). `config.probe` dials
//! past the gate: a probe is the user asking the server.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use mp_protocol::account::RejectedLogin;
use sha2::{Digest, Sha256};

use crate::config::{AccountConfig, AuthMethod, ServerLogin};

/// How long a password refused once in a row is held.
pub const FIRST_HOLD: Duration = Duration::from_secs(2 * 60);

/// How long a password refused twice in a row is held.
pub const SECOND_HOLD: Duration = Duration::from_secs(10 * 60);

/// How long a password refused three times or more in a row is held, and a
/// Graph sign-in from its first refusal.
pub const LONG_HOLD: Duration = Duration::from_secs(60 * 60);

/// How long a dial of a login may wait for the server's answer before it is
/// given up on as no answer, which is no refusal (PERSO-296), but counts as a
/// step of the hold of a password refused before ([`Dial::unanswered`]).
///
/// The IMAP dial has it from the end of its TCP connect and fails at it; an
/// SMTP submission, which cannot tell its login from the first recipient's
/// upload, has it from the start of the send, connection included, and goes
/// on past it; a Graph token refresh has it for its whole request and fails
/// at it. Generous on purpose, as lettre's 60 s connect timeout is: a slow
/// server on a bad link must not lose its login to it.
pub const LOGIN_DEADLINE: Duration = Duration::from_secs(60);

/// How long a dial's in-flight mark holds the other dials of its row: past
/// it the mark is a dial that outlived every deadline above (the IMAP
/// connect's 30 s and [`LOGIN_DEADLINE`] after it), and the row is free
/// again, so no hung dial can stop the mail of its row for longer.
const MARK_LIFETIME: Duration = Duration::from_secs(LOGIN_DEADLINE.as_secs() + 2 * 60);

/// How long `login`, refused `in_a_row` times in a row, is held before the
/// server is asked again.
///
/// A password is held 2 minutes, then 10, then an hour: a server may refuse
/// a correct password for a minute, and a long first hold would stop the
/// account's mail for that long. A Graph sign-in is held the hour from the
/// first refusal, since `invalid_grant` says the refresh token is revoked or
/// expired and asking again sooner cannot change the answer.
pub fn hold(login: &Login, in_a_row: u32) -> Duration {
    match (login, in_a_row) {
        (Login::Graph(_), _) => LONG_HOLD,
        (_, 0 | 1) => FIRST_HOLD,
        (_, 2) => SECOND_HOLD,
        _ => LONG_HOLD,
    }
}

/// One login an account makes, without its secret: what the list is keyed by,
/// and what the health check and `account.credentials` look a refusal up by
/// without reading a secret.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Login {
    /// The IMAP login of a password account.
    Imap(ServerLogin),
    /// The SMTP login of a password account.
    Smtp(ServerLogin),
    /// A Graph account's sign-in, by the account's name, which its token
    /// cache is kept under.
    Graph(String),
    /// The EWS login of an account whose calendar is EWS (PERSO-256): the
    /// endpoint's host, the user without its `DOMAIN\\` (the directory
    /// account, as the IMAP login presents it), and which stored password it
    /// presents.
    Ews(ServerLogin, crate::config::PasswordSource),
    /// The CalDAV login of an account whose calendar is CalDAV (PERSO-257):
    /// the URL's host, the user as `[accounts.caldav]` names it, and which
    /// stored password it presents. It sends the password with every
    /// request (HTTP Basic), so each request dials the gate.
    Caldav(ServerLogin, crate::config::PasswordSource),
}

impl Login {
    /// The account the login is made for, which a refused secret is kept
    /// under.
    pub fn account(&self) -> &str {
        match self {
            Login::Imap(server)
            | Login::Smtp(server)
            | Login::Ews(server, _)
            | Login::Caldav(server, _) => &server.account,
            Login::Graph(account) => account,
        }
    }

    /// What the user is told was refused.
    pub fn kind(&self) -> RejectedLogin {
        match self {
            Login::Imap(_) => RejectedLogin::Imap,
            Login::Smtp(_) => RejectedLogin::Smtp,
            Login::Graph(_) => RejectedLogin::Graph,
            Login::Ews(..) => RejectedLogin::Ews,
            Login::Caldav(..) => RejectedLogin::Caldav,
        }
    }

    /// The EWS login of `account`, which `login` names.
    pub fn ews(account: &str, login: &crate::config::EwsLogin) -> Login {
        let user = match login.username.split_once('\\') {
            Some((_domain, user)) => user,
            None => login.username.as_str(),
        };
        let port = reqwest::Url::parse(&login.endpoint)
            .ok()
            .and_then(|url| url.port_or_known_default())
            .unwrap_or(443);
        Login::Ews(
            ServerLogin {
                account: account.to_string(),
                host: login.host.clone(),
                port,
                username: user.to_string(),
            },
            login.password_from,
        )
    }

    /// The CalDAV login of `account`, which `login` names.
    pub fn caldav(account: &str, login: &crate::config::CaldavLogin) -> Login {
        let port = reqwest::Url::parse(&login.url)
            .ok()
            .and_then(|url| url.port_or_known_default())
            .unwrap_or(443);
        Login::Caldav(
            ServerLogin {
                account: account.to_string(),
                host: login.host.clone(),
                port,
                username: login.username.clone(),
            },
            login.password_from,
        )
    }

    /// `account`'s login of `kind`, `None` when the account makes no such
    /// login: a local-only account makes no mail login, a password account
    /// no Graph sign-in, a Graph account no IMAP or SMTP login, an account
    /// whose calendar is not EWS, or whose `[accounts.ews]` lacks a field, no
    /// EWS login, and an account naming the retired `oauth2` mode no mail
    /// login.
    pub fn of(account: &AccountConfig, kind: RejectedLogin) -> Option<Login> {
        match (&account.auth_method, kind) {
            // The calendar's login, apart from the mail's.
            (_, RejectedLogin::Ews) => {
                if account.calendar_backend() != crate::config::CalendarBackendKind::Ews {
                    return None;
                }
                let login = crate::config::EwsLogin::of(account).ok()?;
                Some(Login::ews(&account.name, &login))
            }
            (_, RejectedLogin::Caldav) => {
                if account.calendar_backend() != crate::config::CalendarBackendKind::Caldav {
                    return None;
                }
                let login = crate::config::CaldavLogin::of(account).ok()?;
                Some(Login::caldav(&account.name, &login))
            }
            _ if account.is_local_only() => None,
            (AuthMethod::Password, RejectedLogin::Imap) => {
                Some(Login::Imap(ServerLogin::imap(account)))
            }
            (AuthMethod::Password, RejectedLogin::Smtp) => {
                Some(Login::Smtp(ServerLogin::smtp(account)))
            }
            (AuthMethod::Graph, RejectedLogin::Graph) => Some(Login::Graph(account.name.clone())),
            _ => None,
        }
    }

    /// The login `account`'s mail goes through, which its sync, its IDLE
    /// watcher and its queued changes need: the IMAP login of a password
    /// account, the sign-in of a Graph one.
    pub fn of_mail(account: &AccountConfig) -> Option<Login> {
        let kind = match account.auth_method {
            AuthMethod::Graph => RejectedLogin::Graph,
            _ => RejectedLogin::Imap,
        };
        Login::of(account, kind)
    }

    /// The logins a sync of `account` needs, which a sync the user starts
    /// lets go of: [`Login::of_mail`], and the EWS login of an account whose
    /// calendar is EWS, since the sync reads the calendar after the mail.
    pub fn of_sync(account: &AccountConfig) -> Vec<Login> {
        Login::of_mail(account)
            .into_iter()
            .chain(Login::of(account, RejectedLogin::Ews))
            .chain(Login::of(account, RejectedLogin::Caldav))
            .collect()
    }

    /// The login `account`'s sends go through: the SMTP login of a password
    /// account, the sign-in of a Graph one.
    pub fn of_send(account: &AccountConfig) -> Option<Login> {
        let kind = match account.auth_method {
            AuthMethod::Graph => RejectedLogin::Graph,
            _ => RejectedLogin::Smtp,
        };
        Login::of(account, kind)
    }
}

/// A login the server refused, either just now or within the hold.
///
/// Its text is the server's answer behind the words the failure has always
/// surfaced as (`IMAP login failed`, `SMTP login failed`); one the gate
/// answered from the list says so, says at which login the server refused the
/// password when it was the account's other one, and says when the server is
/// asked again, or that another login with it is being tried right now.
#[derive(Clone, Debug)]
pub struct LoginRejected {
    /// Which login was refused.
    kind: RejectedLogin,
    /// The login the server refused the secret at: `kind` itself, or the
    /// account's other password login that shares the password.
    refused_at: RejectedLogin,
    /// The server's answer.
    answer: String,
    /// Which entry of the list this refusal is, `None` until it is recorded.
    entry: Option<u64>,
    /// Why the gate answered without dialling, `None` for an answer the
    /// server sent.
    held: Option<Held>,
    /// The hold's last step is a login the server did not answer, after the
    /// refusal `answer` is.
    unanswered: bool,
}

/// Why the gate answered a dial without dialling.
#[derive(Clone, Copy, Debug)]
enum Held {
    /// The hold runs, and the server is asked again at this time.
    Until(SystemTime),
    /// The hold ended and another dial of the row is asking the server now.
    Trying,
}

impl LoginRejected {
    /// The refusal of a `kind` login the server just sent.
    pub fn new(kind: RejectedLogin, answer: String) -> Self {
        Self {
            kind,
            refused_at: kind,
            answer,
            entry: None,
            held: None,
            unanswered: false,
        }
    }

    /// Which login was refused.
    pub fn kind(&self) -> RejectedLogin {
        self.kind
    }

    /// The list entry this refusal belongs to: two errors with the same entry
    /// are one refusal, which a caller that logs every failure logs once.
    pub fn entry(&self) -> Option<u64> {
        self.entry
    }

    /// Whether the gate answered from the list, without asking the server.
    pub fn from_list(&self) -> bool {
        self.held.is_some()
    }
}

impl fmt::Display for LoginRejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            RejectedLogin::Imap => write!(f, "IMAP login failed: {}", self.answer)?,
            RejectedLogin::Smtp => write!(f, "SMTP login failed: {}", self.answer)?,
            RejectedLogin::Graph => write!(f, "OAuth2 sign-in refused: {}", self.answer)?,
            RejectedLogin::Ews => write!(f, "EWS login failed: {}", self.answer)?,
            RejectedLogin::Caldav => write!(f, "CalDAV login failed: {}", self.answer)?,
        }
        if let Some(held) = self.held {
            let (who, what, attempt, again) = match self.kind {
                RejectedLogin::Imap => (
                    "the server",
                    "this password",
                    "a login",
                    "a sync is started",
                ),
                RejectedLogin::Smtp => (
                    "the server",
                    "this password",
                    "a login",
                    "a message is sent",
                ),
                RejectedLogin::Graph => (
                    "Microsoft",
                    "this sign-in",
                    "a sign-in",
                    "a sync or a send is started",
                ),
                RejectedLogin::Ews | RejectedLogin::Caldav => (
                    "the server",
                    "this password",
                    "a login",
                    "a sync is started",
                ),
            };
            let elsewhere = match self.refused_at {
                at if at == self.kind => "",
                RejectedLogin::Imap => " at the IMAP login",
                RejectedLogin::Smtp => " at the SMTP login",
                RejectedLogin::Ews => " at the EWS login",
                RejectedLogin::Caldav => " at the CalDAV login",
                RejectedLogin::Graph => "",
            };
            let set = match self.kind {
                RejectedLogin::Graph => "the account signs in again",
                _ => "the password is set again",
            };
            // The step the hold is at may be a later login the server did not
            // answer by its deadline, which counts as one but is no refusal.
            let noun = attempt.trim_start_matches("a ");
            let (refused, then) = match self.unanswered {
                false => (format!("{who} refused {what}{elsewhere} earlier"), " and"),
                true => (
                    format!(
                        "{who} refused {what}{elsewhere} earlier and has not answered a later \
                         {noun}"
                    ),
                    "; it",
                ),
            };
            match held {
                Held::Until(at) => {
                    let at = chrono::DateTime::<chrono::Local>::from(at).format("%H:%M");
                    write!(
                        f,
                        " ({refused}{then} is asked again at {at}, or at once after {set} or \
                         {again})"
                    )?;
                }
                Held::Trying => {
                    let and = if self.unanswered { ", and" } else { " and" };
                    write!(
                        f,
                        " ({refused}{and} {attempt} with it is being tried right now; {who} is \
                         asked again at once after {set} or {again})"
                    )?
                }
            }
        }
        Ok(())
    }
}

impl std::error::Error for LoginRejected {}

/// The refused login behind `error`, wherever in its chain it sits.
pub fn login_rejected(error: &anyhow::Error) -> Option<&LoginRejected> {
    error.chain().find_map(|cause| cause.downcast_ref())
}

/// Whether the list holds a running refusal of the secret `login` was last
/// attempted with: what the health check and `account.credentials` read,
/// neither of which may read a secret. A login not yet attempted with a
/// refused password is not reported, even when its next attempt would be
/// held.
pub fn is_refused(login: &Login) -> bool {
    refusals().holds(login, Instant::now())
}

/// Whether the password account named `account` logs in to IMAP and SMTP
/// with one password (PERSO-297): no IMAP password is stored (the IMAP login
/// falls back to the SMTP one), no SMTP one is, or the two are equal. A
/// password the backend cannot read counts as not stored. Read from the
/// secrets backend, compared here, and never handed out.
pub fn shared_password(account: &str) -> bool {
    let stored = |kind: &str| crate::config::get_secret(&format!("{kind}-password-{account}")).ok();
    match (stored("imap"), stored("smtp")) {
        (Some(imap), Some(smtp)) => imap == smtp,
        _ => true,
    }
}

/// What every surface says about `account`'s refused `login`
/// ([`mp_core::mp_command::login_rejected_detail`]), with the kind-less
/// set-password command when the account uses one password for both logins;
/// `calendar_password` is the password an EWS or CalDAV login presents,
/// unread for the others.
pub fn rejected_detail(
    account: &str,
    login: RejectedLogin,
    calendar_password: Option<crate::config::PasswordSource>,
) -> String {
    let shared = login != RejectedLogin::Graph && shared_password(account);
    mp_core::mp_command::login_rejected_detail(account, login, shared, calendar_password)
}

/// Every login kind, in the order of [`RejectedLogin`].
const KINDS: [RejectedLogin; 5] = [
    RejectedLogin::Imap,
    RejectedLogin::Smtp,
    RejectedLogin::Graph,
    RejectedLogin::Ews,
    RejectedLogin::Caldav,
];

/// The logins of `account` the list holds a running refusal of, in the order
/// of [`RejectedLogin`].
pub fn rejected_logins(account: &AccountConfig) -> Vec<RejectedLogin> {
    KINDS
        .into_iter()
        .filter_map(|kind| Login::of(account, kind))
        .filter(is_refused)
        .map(|login| login.kind())
        .collect()
}

/// End the hold of the secret `login` dials with, read from where the dial
/// reads it ([`stored_secret`]), for every login sharing its row, and let go
/// of a dial of the row in flight, so the next attempt asks the server; the
/// count of refusals in a row stays, since the user acting is no success. A
/// secret that cannot be read is the one `login` was last attempted with, if
/// any. The hold of any other secret
/// runs on: a send does not let go of a different IMAP password.
pub fn forget(login: &Login) {
    let stored = stored_secret(login).map(|secret| fingerprint(&secret));
    refusals().release(login, stored, Instant::now());
}

/// End the hold of every login `account` makes, which a stored password
/// asks for: the IMAP login falls back to the SMTP password, so either
/// password may be the one a refused login needed.
pub fn forget_account(account: &AccountConfig) {
    for kind in KINDS {
        if let Some(login) = Login::of(account, kind) {
            forget(&login);
        }
    }
}

/// End the hold of `account`'s calendar login, which a calendar rebuild the
/// user starts asks for: the EWS login of an account whose calendar is EWS,
/// and nothing for any other.
pub fn forget_calendar(account: &AccountConfig) {
    for kind in [RejectedLogin::Ews, RejectedLogin::Caldav] {
        if let Some(login) = Login::of(account, kind) {
            forget(&login);
        }
    }
}

/// The secret `login` dials with, read as its dial reads it: the IMAP
/// password falling back to the SMTP one ([`crate::config::ImapConfig::load`]),
/// the SMTP password, the refresh token of the Graph sign-in's token cache,
/// or the password `[accounts.ews]` names for the EWS login, with no
/// fallback, as `calendar_backend::backend_for` reads it.
fn stored_secret(login: &Login) -> Option<String> {
    match login {
        Login::Ews(server, source) | Login::Caldav(server, source) => {
            crate::config::get_secret(&source.secret_key(&server.account)).ok()
        }
        Login::Imap(server) => crate::config::imap_password_of(&server.account).ok(),
        Login::Smtp(server) => {
            crate::config::get_secret(&format!("smtp-password-{}", server.account)).ok()
        }
        Login::Graph(account) => {
            crate::oauth2::load_token_cache(account).map(|cache| cache.refresh_token)
        }
    }
}

/// Record a refusal of `login`, as a refused dial does, for a test outside
/// this module that needs the gate to hold one.
#[cfg(test)]
pub(crate) fn refuse_for_test(login: Login) {
    let rejected = LoginRejected::new(login.kind(), "no response: LOGIN failed.".into());
    record(&login, "refused", &rejected);
}

/// The refusals in a row of `login`'s `secret`, 0 when the list holds none,
/// for a test outside this module that needs the count.
#[cfg(test)]
pub(crate) fn in_a_row_for_test(login: &Login, secret: &str) -> u32 {
    refusals()
        .rows
        .get(&RowKey::of(login, &fingerprint(secret)))
        .map_or(0, |row| row.in_a_row)
}

/// Ask the gate to dial `login` with `secret`: the refusal to answer at once
/// when the row of the secret holds, or a dial in flight of a secret the
/// server refused before, and else a [`Dial`] to report the answer through.
///
/// A dial of a secret the server refused before marks its row in flight
/// until it answers or is dropped, so the tasks that come meanwhile (the sync
/// tick, the IDLE watcher, the outbox drain, a held hold ending for all of
/// them at once) are answered as held rather than dialling beside it. A
/// secret never refused is dialled by as many tasks at once as ask, as the
/// pool does.
pub fn dial(login: &Login, secret: &str) -> Result<Dial, LoginRejected> {
    let secret = fingerprint(secret);
    let mark = refusals().begin(login, &secret, Instant::now(), SystemTime::now())?;
    Ok(Dial {
        login: login.clone(),
        secret,
        mark,
    })
}

/// One dial the gate let through. Report its answer with [`Dial::accepted`]
/// or [`Dial::refused`]; dropped on any other outcome (another error, a
/// timeout, a cancelled task), it frees the row it marked in flight.
pub struct Dial {
    login: Login,
    secret: [u8; 32],
    /// The token of the in-flight mark on the row of the secret, when it had
    /// a row.
    mark: Option<u64>,
}

impl Dial {
    /// The server took the login, so whatever the list held about the
    /// secret, the count of refusals in a row included, no longer describes
    /// the server, for every login of its row.
    pub fn accepted(&mut self) {
        let mut list = refusals();
        list.accept(&self.login, &self.secret);
        if let Some(mark) = self.mark.take() {
            list.end(&self.login, &self.secret, mark);
        }
    }

    /// The server refused the login: record it, and answer the refusal with
    /// its entry.
    pub fn refused(&mut self, rejected: &LoginRejected) -> LoginRejected {
        let mut list = refusals();
        let recorded = list.record(self.login.clone(), self.secret, rejected, Instant::now());
        if let Some(mark) = self.mark.take() {
            list.end(&self.login, &self.secret, mark);
        }
        recorded
    }

    /// The login got no answer about the password, by its deadline or before
    /// it (a connection lost, an answer about something else, a cancelled
    /// task), once it may have reached the server. A password the list holds a refusal of counts it as one more
    /// step of the row's hold, since the missing answer may well have been
    /// a refusal; a password never refused is only let go of.
    pub fn unanswered(&mut self) {
        let mark = self.mark.take();
        refusals().unanswered(&self.login, &self.secret, mark, Instant::now());
    }

    /// Whether the dial still marks its row in flight.
    pub fn marked(&self) -> bool {
        self.mark.is_some()
    }
}

impl Drop for Dial {
    fn drop(&mut self) {
        if let Some(mark) = self.mark.take() {
            refusals().end(&self.login, &self.secret, mark);
        }
    }
}

/// Record that the server refused `login` with `secret`, as a refused dial
/// does, for a test outside this module.
#[cfg(test)]
pub(crate) fn record(login: &Login, secret: &str, rejected: &LoginRejected) -> LoginRejected {
    refusals().record(login.clone(), fingerprint(secret), rejected, Instant::now())
}

/// The refused secret, as the list compares it: never the secret itself.
fn fingerprint(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

fn refusals() -> MutexGuard<'static, Refusals> {
    static REFUSALS: OnceLock<Mutex<Refusals>> = OnceLock::new();
    // A panic while the lock was held cannot leave the maps half written:
    // every critical section leaves them consistent between its writes.
    REFUSALS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// What a refused secret is kept under: the login identity and the secret,
/// not the login, so every login that presents the same user and password
/// shares one row, whatever its host and whichever account it is configured
/// in.
///
/// The identity of a password login is its user name, ASCII-lowercased (mail
/// servers compare it so); a Graph sign-in's is its account's name, which its
/// token cache is kept under, and `sign_in` keeps it apart from a password.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RowKey {
    identity: String,
    sign_in: bool,
    secret: [u8; 32],
}

impl RowKey {
    fn of(login: &Login, secret: &[u8; 32]) -> Self {
        Self {
            identity: identity(login),
            sign_in: matches!(login, Login::Graph(_)),
            secret: *secret,
        }
    }
}

/// The identity `login` presents to its server, apart from its secret.
fn identity(login: &Login) -> String {
    match login {
        Login::Imap(server)
        | Login::Smtp(server)
        | Login::Ews(server, _)
        | Login::Caldav(server, _) => {
            server.username.to_ascii_lowercase()
        }
        Login::Graph(account) => account.clone(),
    }
}

/// One refused secret of one login identity: its schedule, shared by every
/// login that presents them.
struct Row {
    /// When the hold ends and the server is asked again.
    until: Instant,
    /// The refusals of the secret in a row, at any login of the row, this
    /// one included.
    in_a_row: u32,
    entry: u64,
    /// The login the server last refused the secret at, and its answer.
    refused_at: RejectedLogin,
    answer: String,
    /// The step is a login the server did not answer by the deadline, not a
    /// refusal, which the answer from the list says.
    unanswered: bool,
    /// The dial of the secret in flight since the hold ended, which holds
    /// every other dial of the row until it answers or its mark goes stale.
    in_flight: Option<Mark>,
}

/// A dial's in-flight mark on its row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mark {
    /// Which dial took it.
    token: u64,
    /// When it was taken.
    taken: Instant,
}

impl Row {
    fn holds(&self, now: Instant) -> bool {
        now < self.until
    }

    /// Whether a dial of the row is in flight at `now`: a mark older than
    /// [`MARK_LIFETIME`] is a dial that hung past every deadline, and holds
    /// nothing.
    fn in_flight(&self, now: Instant) -> bool {
        self.in_flight
            .is_some_and(|mark| now.saturating_duration_since(mark.taken) < MARK_LIFETIME)
    }
}

/// The list itself, with the clock passed in so a test can step past a hold
/// without waiting for it.
#[derive(Default)]
struct Refusals {
    /// The refused secrets, by login identity and secret.
    rows: HashMap<RowKey, Row>,
    /// The secret each login was last attempted with, which a caller that
    /// reads no secret (the health check) and the user's action find the
    /// login's row by.
    seen: HashMap<Login, [u8; 32]>,
    next_entry: u64,
    next_mark: u64,
}

impl Refusals {
    /// Note that `login` is attempted with `secret`, and drop the rows no
    /// login is attempted with any more: a password replaced is a row nothing
    /// reads.
    fn see(&mut self, login: &Login, secret: &[u8; 32]) {
        if self.seen.get(login) == Some(secret) {
            return;
        }
        self.seen.insert(login.clone(), *secret);
        let live: Vec<RowKey> = self
            .seen
            .iter()
            .map(|(seen, secret)| RowKey::of(seen, secret))
            .collect();
        self.rows.retain(|key, _| live.contains(key));
    }

    /// The answer the gate gives a `login` with `secret` at `now`, if the hold
    /// of the secret runs, whichever login of the row it was refused at; `wall` is the wall clock at `now`, which the answer's time is told
    /// in.
    fn refused(
        &mut self,
        login: &Login,
        secret: &[u8; 32],
        now: Instant,
        wall: SystemTime,
    ) -> Option<LoginRejected> {
        self.see(login, secret);
        let row = self.rows.get(&RowKey::of(login, secret))?;
        (row.holds(now) || row.in_flight(now)).then(|| LoginRejected {
            kind: login.kind(),
            refused_at: row.refused_at,
            answer: row.answer.clone(),
            entry: Some(row.entry),
            unanswered: row.unanswered,
            held: Some(if row.holds(now) {
                Held::Until(wall + row.until.saturating_duration_since(now))
            } else {
                // The hold ended, and a dial in flight is asking the server.
                Held::Trying
            }),
        })
    }

    /// Let a dial of `login` with `secret` through at `now`, or answer it
    /// as [`Refusals::refused`] does; a dial of a secret with a row marks the
    /// row in flight and answers the mark's token.
    fn begin(
        &mut self,
        login: &Login,
        secret: &[u8; 32],
        now: Instant,
        wall: SystemTime,
    ) -> Result<Option<u64>, LoginRejected> {
        if let Some(held) = self.refused(login, secret, now, wall) {
            return Err(held);
        }
        let Some(row) = self.rows.get_mut(&RowKey::of(login, secret)) else {
            return Ok(None);
        };
        self.next_mark += 1;
        row.in_flight = Some(Mark {
            token: self.next_mark,
            taken: now,
        });
        Ok(Some(self.next_mark))
    }

    /// The dial marked `mark` answered or was dropped: its row, if its mark
    /// is still this dial's, is free for the next dial. A later dial's mark,
    /// taken once this one's went stale, stays.
    fn end(&mut self, login: &Login, secret: &[u8; 32], mark: u64) {
        if let Some(row) = self.rows.get_mut(&RowKey::of(login, secret)) {
            if row.in_flight.is_some_and(|held| held.token == mark) {
                row.in_flight = None;
            }
        }
    }

    fn record(
        &mut self,
        login: Login,
        secret: [u8; 32],
        rejected: &LoginRejected,
        now: Instant,
    ) -> LoginRejected {
        let entry = self.step(login, secret, Some(&rejected.answer), now);
        LoginRejected {
            entry: Some(entry),
            ..rejected.clone()
        }
    }

    /// Move the row of `login`'s `secret` to its next step at `now`, for the
    /// server's refusal `answer` or, with `None`, a login of a refused secret
    /// it did not answer by the deadline; answer the row's entry.
    ///
    /// Two dials that raced each other past the gate, at one login or at
    /// both, and were refused or went unanswered, are one step: the second
    /// keeps the first's entry, so a caller logs it once, and its hold. A
    /// dial's mark stays on the row it marked, for [`Refusals::end`] to
    /// clear, so a step cannot take the mark of a later dial with it.
    fn step(&mut self, login: Login, secret: [u8; 32], answer: Option<&str>, now: Instant) -> u64 {
        self.see(&login, &secret);
        let key = RowKey::of(&login, &secret);
        let previous = self.rows.get(&key);
        if let Some(row) = previous.filter(|row| row.holds(now)) {
            return row.entry;
        }
        let in_a_row = previous.map_or(1, |row| row.in_a_row + 1);
        let unanswered = answer.is_none();
        let (refused_at, answer) = match (answer, previous) {
            (Some(answer), _) => (login.kind(), answer.to_string()),
            (None, Some(row)) => (row.refused_at, row.answer.clone()),
            // An unanswered login steps only a row that exists.
            (None, None) => (login.kind(), String::new()),
        };
        let row = Row {
            until: now + hold(&login, in_a_row),
            in_a_row,
            entry: self.next_entry + 1,
            refused_at,
            answer,
            unanswered,
            in_flight: previous.and_then(|row| row.in_flight),
        };
        self.next_entry += 1;
        self.rows.insert(key, row);
        self.next_entry
    }

    /// The dial marked `mark` (if any) of `login` with `secret` got no answer
    /// by its deadline at `now`.
    ///
    /// A secret with a row moves to the row's next step and holds from `now`,
    /// as a refusal would ([`Refusals::step`]), keeping the answer the server
    /// last refused it with; a secret with no row was never refused, and its
    /// dial is only let go of.
    fn unanswered(&mut self, login: &Login, secret: &[u8; 32], mark: Option<u64>, now: Instant) {
        if self.rows.contains_key(&RowKey::of(login, secret)) {
            self.step(login.clone(), *secret, None, now);
        }
        if let Some(mark) = mark {
            self.end(login, secret, mark);
        }
    }

    /// End at `now` the hold of the row of `login`'s secret, keeping its
    /// count: `stored`, the secret its next dial reads, or the one it was
    /// last attempted with when that cannot be read. Nothing else is let go.
    ///
    /// The mark of a dial in flight goes too, so the user's own dial asks the
    /// server at once, beside it: one more login per user action. The
    /// superseded dial's end then finds another mark, or none, and leaves it
    /// ([`Refusals::end`]).
    fn release(&mut self, login: &Login, stored: Option<[u8; 32]>, now: Instant) {
        let Some(secret) = stored.or_else(|| self.seen.get(login).copied()) else {
            return;
        };
        if let Some(row) = self.rows.get_mut(&RowKey::of(login, &secret)) {
            row.until = row.until.min(now);
            row.in_flight = None;
        }
    }

    /// `login` succeeded with `secret`: drop its row, count and all, for
    /// every login that shares it.
    fn accept(&mut self, login: &Login, secret: &[u8; 32]) {
        self.see(login, secret);
        self.rows.remove(&RowKey::of(login, secret));
    }

    fn holds(&self, login: &Login, now: Instant) -> bool {
        self.seen
            .get(login)
            .and_then(|secret| self.rows.get(&RowKey::of(login, secret)))
            .is_some_and(|row| row.holds(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The IMAP login of `account` on `host`.
    fn imap_of(account: &str, host: &str) -> Login {
        Login::Imap(ServerLogin {
            account: account.into(),
            host: host.into(),
            port: 993,
            username: "alpha@example.com".into(),
        })
    }

    /// The SMTP login of `account` on `host`.
    fn smtp_of(account: &str, host: &str) -> Login {
        Login::Smtp(ServerLogin {
            account: account.into(),
            host: host.into(),
            port: 465,
            username: "alpha@example.com".into(),
        })
    }

    /// `login` as `user`.
    fn as_user(login: Login, user: &str) -> Login {
        match login {
            Login::Imap(server) => Login::Imap(ServerLogin {
                username: user.into(),
                ..server
            }),
            Login::Smtp(server) => Login::Smtp(ServerLogin {
                username: user.into(),
                ..server
            }),
            graph => graph,
        }
    }

    /// The IMAP and the SMTP login of the account `tum`, on two hosts as the
    /// TUM's are.
    fn imap() -> Login {
        imap_of("tum", "imap.tum.test")
    }

    fn smtp() -> Login {
        smtp_of("tum", "smtp.tum.test")
    }

    fn rejected(login: &Login) -> LoginRejected {
        LoginRejected::new(login.kind(), "no response: LOGIN failed.".into())
    }

    const SECOND: Duration = Duration::from_secs(1);
    const MINUTE: Duration = Duration::from_secs(60);

    fn wall() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    /// Refuse `login` with `secret` at `at` and answer how long the gate
    /// then holds it: the first instant from `at` on, to the second, when
    /// the same login with the same secret is asked again.
    fn held_for(list: &mut Refusals, login: &Login, secret: &str, at: Instant) -> Duration {
        list.record(login.clone(), fingerprint(secret), &rejected(login), at);
        let mut held = Duration::ZERO;
        while list
            .refused(login, &fingerprint(secret), at + held, wall())
            .is_some()
        {
            held += SECOND;
        }
        held
    }

    /// A refusal holds the secret it refused for its hold and no longer;
    /// another secret, or another account's login, is asked.
    #[test]
    fn a_refusal_holds_its_password_for_the_hold_and_then_lapses() {
        let mut list = Refusals::default();
        let now = Instant::now();
        let (wrong, other) = (fingerprint("wrong"), fingerprint("other"));
        let recorded = list.record(imap(), wrong, &rejected(&imap()), now);

        let held = list
            .refused(&imap(), &wrong, now + SECOND, wall())
            .expect("the same password is refused from the list");
        assert_eq!(held.entry(), recorded.entry());
        assert!(held.from_list());
        assert!(list.holds(&imap(), now + SECOND));
        assert!(list.refused(&imap(), &other, now, wall()).is_none());
        let someone_else = as_user(imap(), "bob@example.com");
        assert!(list.refused(&someone_else, &wrong, now, wall()).is_none());

        assert!(list
            .refused(&imap(), &wrong, now + FIRST_HOLD, wall())
            .is_none());
        assert!(!list.holds(&imap(), now + FIRST_HOLD));
    }

    /// The answer from the list names the time the server is asked again,
    /// the end of the hold on the wall clock, not a stretch it may not be.
    #[test]
    fn a_held_refusal_names_the_time_the_server_is_asked_again() {
        let mut list = Refusals::default();
        let now = Instant::now();
        list.record(imap(), fingerprint("wrong"), &rejected(&imap()), now);
        let held = list
            .refused(&imap(), &fingerprint("wrong"), now + 30 * SECOND, wall())
            .expect("held");
        let again = chrono::DateTime::<chrono::Local>::from(wall() + FIRST_HOLD - 30 * SECOND)
            .format("%H:%M")
            .to_string();
        assert!(
            held.to_string().contains(&format!(
                "(the server refused this password earlier and is asked again at {again}, \
                 or at once after the password is set again or a sync is started)"
            )),
            "{held}"
        );
        assert!(!held.to_string().contains("hour"), "{held}");
    }

    /// The hold of a password grows with its refusals in a row: 2 minutes
    /// after the first, 10 after the second, an hour from the third on.
    #[test]
    fn a_password_is_held_two_minutes_then_ten_then_an_hour() {
        let mut list = Refusals::default();
        let mut at = Instant::now();
        let mut holds = Vec::new();
        for _ in 0..5 {
            let held = held_for(&mut list, &imap(), "wrong", at);
            holds.push(held);
            at += held;
        }
        assert_eq!(
            holds,
            [FIRST_HOLD, SECOND_HOLD, LONG_HOLD, LONG_HOLD, LONG_HOLD]
        );
        assert_eq!(FIRST_HOLD, 2 * MINUTE);
        assert_eq!(SECOND_HOLD, 10 * MINUTE);
        assert_eq!(LONG_HOLD, 60 * MINUTE);
    }

    /// One password the IMAP and the SMTP login of an account share is one
    /// row: refused at the IMAP login, the SMTP login with it fails from the
    /// list without dialling, on another host too, and says it was the IMAP
    /// login the server refused it at.
    #[test]
    fn a_password_refused_at_the_imap_login_holds_the_smtp_login() {
        let mut list = Refusals::default();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        list.record(imap(), wrong, &rejected(&imap()), now);
        assert!(
            !list.holds(&smtp(), now),
            "a login not yet attempted with the password is not reported refused"
        );

        let held = list
            .refused(&smtp(), &wrong, now + SECOND, wall())
            .expect("the SMTP login with the refused password is not dialled");
        assert_eq!(held.kind(), RejectedLogin::Smtp);
        let text = held.to_string();
        assert!(
            text.starts_with(
                "SMTP login failed: no response: LOGIN failed. (the server refused \
                 this password at the IMAP login earlier and is asked again at "
            ),
            "{text}"
        );
        assert!(text.ends_with("or a message is sent)"), "{text}");
        assert!(
            list.holds(&smtp(), now + SECOND),
            "once attempted, the SMTP login is reported refused beside the IMAP one"
        );
        assert!(list
            .refused(&smtp(), &fingerprint("its own"), now + SECOND, wall())
            .is_none());
    }

    /// The EWS login of `account`, presenting the user the IMAP login does
    /// with the password `[accounts.ews]` names.
    fn ews_of(account: &str) -> Login {
        Login::Ews(
            ServerLogin {
                account: account.into(),
                host: "mail.tum.test".into(),
                port: 443,
                username: "ALPHA@example.com".into(),
            },
            crate::config::PasswordSource::Imap,
        )
    }

    /// A refused EWS login is one of the account's `rejected_logins`, which
    /// `account.credentials` answers, and the user storing a password ends
    /// its hold.
    #[test]
    fn an_ews_refusal_is_one_of_the_accounts_rejected_logins() {
        let account = AccountConfig {
            name: "ews-credentials".into(),
            calendar_backend: Some(crate::config::CalendarBackendKind::Ews),
            ews: Some(crate::config::EwsSettings {
                endpoint: "https://mail.tum.de/ews/exchange.asmx".into(),
                username: "ews-credentials-user".into(),
                password_from: Some(crate::config::PasswordSource::Imap),
                delegate_calendars: Vec::new(),
            }),
            ..Default::default()
        };
        assert!(rejected_logins(&account).is_empty());
        refuse_for_test(Login::of(&account, RejectedLogin::Ews).unwrap());
        assert_eq!(rejected_logins(&account), [RejectedLogin::Ews]);
        forget_account(&account);
        assert!(rejected_logins(&account).is_empty());
    }

    /// A sync the user starts ends the hold of the logins it needs: the
    /// mail login and, on an EWS calendar account, the EWS login; a calendar
    /// rebuild the EWS login alone.
    #[test]
    fn a_sync_the_user_starts_ends_the_hold_of_its_mail_and_ews_logins() {
        let account = AccountConfig {
            name: "ews-sync".into(),
            calendar_backend: Some(crate::config::CalendarBackendKind::Ews),
            ews: Some(crate::config::EwsSettings {
                endpoint: "https://mail.tum.de/ews/exchange.asmx".into(),
                username: "ews-sync-user".into(),
                password_from: Some(crate::config::PasswordSource::Imap),
                delegate_calendars: Vec::new(),
            }),
            ..Default::default()
        };
        let mut account = account;
        account.imap.host = "imap.tum.test".into();
        account.smtp.host = "smtp.tum.test".into();
        let ews = Login::of(&account, RejectedLogin::Ews).unwrap();
        assert_eq!(
            Login::of_sync(&account),
            [Login::of_mail(&account).unwrap(), ews.clone()]
        );
        refuse_for_test(ews.clone());
        assert!(is_refused(&ews));
        forget_calendar(&account);
        assert!(!is_refused(&ews));
        refuse_for_test(ews.clone());
        for login in Login::of_sync(&account) {
            forget(&login);
        }
        assert!(!is_refused(&ews));
    }

    /// The EWS login shares its row with the IMAP and SMTP logins of the
    /// same user and password, the user name compared as the others are: a
    /// password refused at the EWS login holds the IMAP login, and says so,
    /// and one refused at the IMAP login holds the EWS login, on the
    /// password schedule.
    #[test]
    fn an_ews_login_shares_the_row_of_the_imap_login_of_its_user_and_password() {
        let mut list = Refusals::default();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let ews = ews_of("tum");
        assert_eq!(ews.kind(), RejectedLogin::Ews);
        assert_eq!(ews.account(), "tum");
        list.record(ews.clone(), wrong, &rejected(&ews), now);
        let held = list
            .refused(&imap(), &wrong, now + SECOND, wall())
            .expect("the IMAP login of the same user and password is held");
        assert!(
            held.to_string()
                .contains("(the server refused this password at the EWS login earlier"),
            "{held}"
        );

        let mut list = Refusals::default();
        list.record(imap(), wrong, &rejected(&imap()), now);
        let held = list
            .refused(&ews, &wrong, now + SECOND, wall())
            .expect("the EWS login of the same user and password is held");
        let text = held.to_string();
        assert!(
            text.starts_with(
                "EWS login failed: no response: LOGIN failed. (the server refused this \
                 password at the IMAP login earlier and is asked again at "
            ),
            "{text}"
        );
        assert!(text.ends_with("or a sync is started)"), "{text}");
        assert_eq!(
            held_for(&mut list, &ews, "wrong", now + FIRST_HOLD),
            SECOND_HOLD
        );
    }

    /// An account whose calendar is EWS makes an EWS login as its
    /// `[accounts.ews]` names it, the domain of a `DOMAIN\\user` name left
    /// out since the directory account is the user; any other account, and
    /// an EWS one whose table lacks a field, makes none.
    #[test]
    fn an_ews_account_makes_the_ews_login_its_table_names() {
        let ews = AccountConfig {
            name: "tum".into(),
            calendar_backend: Some(crate::config::CalendarBackendKind::Ews),
            ews: Some(crate::config::EwsSettings {
                endpoint: "https://mail.tum.de/ews/exchange.asmx".into(),
                username: "ADS\\ab12cde".into(),
                password_from: Some(crate::config::PasswordSource::Smtp),
                delegate_calendars: Vec::new(),
            }),
            ..Default::default()
        };
        assert_eq!(
            Login::of(&ews, RejectedLogin::Ews),
            Some(Login::Ews(
                ServerLogin {
                    account: "tum".into(),
                    host: "mail.tum.de".into(),
                    port: 443,
                    username: "ab12cde".into(),
                },
                crate::config::PasswordSource::Smtp,
            ))
        );
        let bare = AccountConfig {
            ews: None,
            ..ews.clone()
        };
        assert_eq!(Login::of(&bare, RejectedLogin::Ews), None);
        let mail = AccountConfig {
            calendar_backend: None,
            ..ews
        };
        assert_eq!(Login::of(&mail, RejectedLogin::Ews), None);
    }

    /// An account whose calendar is CalDAV makes a CalDAV login as its
    /// `[accounts.caldav]` names it (PERSO-257), which shares its row with
    /// the IMAP login of the same user and password, is one of the account's
    /// `rejected_logins` once refused, and is let go of by a sync and a
    /// calendar rebuild; any other account makes none.
    #[test]
    fn a_caldav_account_makes_the_caldav_login_its_table_names() {
        let mut account = AccountConfig {
            name: "caldav-login".into(),
            calendar_backend: Some(crate::config::CalendarBackendKind::Caldav),
            caldav: Some(crate::config::CaldavSettings {
                url: "https://Dav.Example.org/".into(),
                username: "caldav-login-user@example.org".into(),
                password_from: Some(crate::config::PasswordSource::Imap),
            }),
            ..Default::default()
        };
        account.imap.host = "imap.example.org".into();
        account.imap.username = "Caldav-Login-User@example.org".into();
        let caldav = Login::of(&account, RejectedLogin::Caldav).unwrap();
        assert_eq!(
            caldav,
            Login::Caldav(
                ServerLogin {
                    account: "caldav-login".into(),
                    host: "dav.example.org".into(),
                    port: 443,
                    username: "caldav-login-user@example.org".into(),
                },
                crate::config::PasswordSource::Imap,
            )
        );
        assert_eq!(caldav.kind(), RejectedLogin::Caldav);
        assert_eq!(
            Login::of_sync(&account),
            [Login::of_mail(&account).unwrap(), caldav.clone()]
        );

        let mut list = Refusals::default();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        list.record(caldav.clone(), wrong, &rejected(&caldav), now);
        let imap = Login::of(&account, RejectedLogin::Imap).unwrap();
        let held = list
            .refused(&imap, &wrong, now + SECOND, wall())
            .expect("the IMAP login of the same user and password is held");
        assert!(
            held.to_string()
                .contains("(the server refused this password at the CalDAV login earlier"),
            "{held}"
        );

        assert!(rejected_logins(&account).is_empty());
        refuse_for_test(caldav.clone());
        assert_eq!(rejected_logins(&account), [RejectedLogin::Caldav]);
        forget_calendar(&account);
        assert!(rejected_logins(&account).is_empty());

        let bare = AccountConfig {
            caldav: None,
            ..account.clone()
        };
        assert_eq!(Login::of(&bare, RejectedLogin::Caldav), None);
        let mail = AccountConfig {
            calendar_backend: None,
            ..account
        };
        assert_eq!(Login::of(&mail, RejectedLogin::Caldav), None);
    }

    /// A refusal at either login is the next in the one row, and the hold it
    /// sets holds both.
    #[test]
    fn a_refusal_at_either_login_counts_for_both() {
        let mut list = Refusals::default();
        let at = Instant::now();
        let first = held_for(&mut list, &imap(), "wrong", at);
        assert_eq!(first, FIRST_HOLD);
        let second = held_for(&mut list, &smtp(), "wrong", at + first);
        assert_eq!(
            second, SECOND_HOLD,
            "the SMTP refusal is the second in the row"
        );
        let then = at + first + SECOND;
        assert!(
            list.refused(&imap(), &fingerprint("wrong"), then, wall())
                .is_some(),
            "the SMTP refusal holds the IMAP login too"
        );
        assert_eq!(
            held_for(&mut list, &imap(), "wrong", at + first + second),
            LONG_HOLD
        );
    }

    /// A success at either login resets the row for both, since the server
    /// just took that password.
    #[test]
    fn a_success_at_either_login_resets_both() {
        let mut list = Refusals::default();
        let at = Instant::now();
        let first = held_for(&mut list, &imap(), "wrong", at);
        let second = held_for(&mut list, &smtp(), "wrong", at + first);
        let now = at + first + second;
        list.accept(&smtp(), &fingerprint("wrong"));
        assert!(list
            .refused(&imap(), &fingerprint("wrong"), now, wall())
            .is_none());
        assert_eq!(held_for(&mut list, &imap(), "wrong", now), FIRST_HOLD);
    }

    /// The identity case (a): one account, one user and one password on two
    /// hosts, the university's IMAP and SMTP servers, is one row.
    #[test]
    fn one_user_and_password_on_two_hosts_is_one_row() {
        let mut list = Refusals::default();
        let at = Instant::now();
        assert_ne!(imap(), smtp());
        let first = held_for(&mut list, &imap(), "wrong", at);
        assert_eq!(
            held_for(&mut list, &smtp(), "wrong", at + first),
            SECOND_HOLD
        );
    }

    /// The identity case (b): one account whose IMAP and SMTP users differ
    /// (a typo in one) but share a password is two rows: the wrong user's
    /// refusal holds nothing of the right one, and the right one's success
    /// resets nothing of the wrong one.
    #[test]
    fn two_users_with_one_password_are_two_rows() {
        let mut list = Refusals::default();
        let at = Instant::now();
        let typo = as_user(imap(), "alpha@exmaple.com");
        let wrong = fingerprint("shared");
        let first = held_for(&mut list, &typo, "shared", at);
        assert!(
            list.refused(&smtp(), &wrong, at + SECOND, wall()).is_none(),
            "the right user is not held by the typo's refusal"
        );
        list.accept(&smtp(), &wrong);
        assert!(
            list.refused(&typo, &wrong, at + SECOND, wall()).is_some(),
            "the right user's success let go of nothing"
        );
        assert_eq!(
            held_for(&mut list, &typo, "shared", at + first),
            SECOND_HOLD,
            "the typo's count went on"
        );
    }

    /// The identity case (c): two configured accounts logging in as the
    /// same user on the same server with the same wrong password are one
    /// row, so together they reach the server 3 times in the first hour and
    /// once an hour after.
    #[test]
    fn two_accounts_as_one_user_are_one_row() {
        let mut list = Refusals::default();
        let start = Instant::now();
        let (work, copy) = (
            imap_of("work", "imap.tum.test"),
            imap_of("copy", "imap.tum.test"),
        );
        let wrong = fingerprint("wrong");
        let mut dials_per_hour = [0u32; 3];
        let mut t = Duration::ZERO;
        while t < 3 * LONG_HOLD {
            for login in [&work, &copy] {
                if list.refused(login, &wrong, start + t, wall()).is_none() {
                    dials_per_hour[(t.as_secs() / 3600) as usize] += 1;
                    list.record(login.clone(), wrong, &rejected(login), start + t);
                }
            }
            t += 30 * SECOND;
        }
        assert_eq!(dials_per_hour, [3, 1, 1]);
    }

    /// A password no login is attempted with any more is a row nothing
    /// reads, and it goes: the same password tried again later starts a new
    /// row.
    #[test]
    fn a_replaced_password_drops_its_row() {
        let mut list = Refusals::default();
        let at = Instant::now();
        let first = held_for(&mut list, &imap(), "old", at);
        held_for(&mut list, &imap(), "old", at + first);
        assert!(list
            .refused(&imap(), &fingerprint("new"), at + first, wall())
            .is_none());
        assert_eq!(
            held_for(&mut list, &imap(), "old", at + LONG_HOLD),
            FIRST_HOLD,
            "the old password's count went with its row"
        );
    }

    /// A password changed at one login only is a row of its own: the other
    /// login keeps its row and its count.
    #[test]
    fn a_password_changed_at_one_login_follows_its_own_row() {
        let mut list = Refusals::default();
        let at = Instant::now();
        let first = held_for(&mut list, &imap(), "old", at);
        let now = at + first;
        assert_eq!(held_for(&mut list, &smtp(), "new", now), FIRST_HOLD);
        assert!(list
            .refused(&imap(), &fingerprint("old"), now + SECOND, wall())
            .is_none());
        assert_eq!(
            held_for(&mut list, &imap(), "old", now + SECOND),
            SECOND_HOLD,
            "the old password's row kept its count"
        );
        assert!(list.holds(&smtp(), now + SECOND));
    }

    /// The user acting ends the hold at once, for both logins of the
    /// password, and keeps the row, so a refusal right after is the next in
    /// it rather than the first of a new one.
    #[test]
    fn the_user_acting_ends_the_hold_for_both_logins_and_keeps_the_row() {
        let mut list = Refusals::default();
        let at = Instant::now();
        list.record(imap(), fingerprint("wrong"), &rejected(&imap()), at);
        let now = at + SECOND;
        list.release(&imap(), None, now);
        assert!(!list.holds(&imap(), now));
        for login in [imap(), smtp()] {
            assert!(list
                .refused(&login, &fingerprint("wrong"), now, wall())
                .is_none());
        }
        assert_eq!(held_for(&mut list, &smtp(), "wrong", now), SECOND_HOLD);
    }

    /// The user acting on a login the gate has not seen dialled yet ends the
    /// hold of the secret that login dials with, read where the dial reads
    /// it, and of no other: a send started while the IMAP password A is held
    /// for an hour and the SMTP password is B lets A's hold run, and one
    /// started when both use A ends it.
    #[test]
    fn the_user_acting_on_a_login_not_seen_yet_ends_only_its_own_secrets_hold() {
        let at = Instant::now();
        let now = at + SECOND;
        let a = fingerprint("password A");

        let mut list = Refusals::default();
        list.record(imap(), a, &rejected(&imap()), at);
        list.release(&smtp(), Some(fingerprint("password B")), now);
        assert!(
            list.refused(&imap(), &a, now, wall()).is_some(),
            "a send on another password lets the IMAP hold run"
        );
        list.release(&smtp(), None, now);
        assert!(
            list.refused(&imap(), &a, now, wall()).is_some(),
            "nor does a send whose password cannot be read"
        );
        list.release(&smtp(), Some(a), now);
        assert!(
            list.refused(&imap(), &a, now, wall()).is_none(),
            "a send on the same password ends the shared hold"
        );
    }

    /// A Graph sign-in is held an hour from its first refusal: Entra's
    /// `invalid_grant` does not change by being asked again.
    #[test]
    fn a_graph_sign_in_is_held_an_hour_from_the_first_refusal() {
        let graph = Login::Graph("hines".into());
        assert_eq!(hold(&graph, 1), LONG_HOLD);
        assert_eq!(hold(&graph, 2), LONG_HOLD);
        assert_eq!(hold(&imap(), 1), FIRST_HOLD);
        assert_eq!(hold(&smtp(), 2), SECOND_HOLD);
        assert_eq!(hold(&smtp(), 3), LONG_HOLD);
        let mut list = Refusals::default();
        let at = Instant::now();
        assert_eq!(held_for(&mut list, &graph, "revoked", at), LONG_HOLD);
    }

    /// The worst case the module doc promises, under the race: one wrong
    /// password the IMAP and the SMTP login share, with the sync tick
    /// dialling IMAP every minute, the IDLE watcher every 30 s and the
    /// outbox drain dialling SMTP every 30 s, all three asking the gate
    /// before any of them hears back, reaches the server 3 times in the
    /// first hour after its first refusal and once an hour after.
    #[test]
    fn one_wrong_password_is_asked_three_times_in_the_first_hour_and_once_an_hour_after() {
        let mut list = Refusals::default();
        let start = Instant::now();
        let wrong = fingerprint("wrong");
        // The first refusal, which starts the row.
        list.record(imap(), wrong, &rejected(&imap()), start);
        let mut dials_per_hour = [1u32, 0, 0, 0, 0];
        let mut t = 30 * SECOND;
        while t < 5 * LONG_HOLD {
            let now = start + t;
            let mut racing = vec![imap(), smtp()];
            if t.as_secs().is_multiple_of(60) {
                racing.push(imap());
            }
            // Every task asks before any dial answers.
            let through: Vec<(Login, u64)> = racing
                .into_iter()
                .filter_map(|login| match list.begin(&login, &wrong, now, wall()) {
                    Ok(mark) => Some((login, mark.expect("the row is marked"))),
                    Err(_) => None,
                })
                .collect();
            for (login, mark) in through {
                dials_per_hour[(t.as_secs() / 3600) as usize] += 1;
                list.record(login.clone(), wrong, &rejected(&login), now);
                list.end(&login, &wrong, mark);
            }
            t += 30 * SECOND;
        }
        assert_eq!(dials_per_hour, [3, 1, 1, 1, 1]);
    }

    /// A dial of a secret refused before marks its row in flight: every
    /// other dial of the row, at either login, is held until it answers or
    /// is dropped, and then the next one is let through.
    #[test]
    fn a_dial_in_flight_holds_the_others_of_its_row() {
        let mut list = Refusals::default();
        let at = Instant::now();
        let wrong = fingerprint("wrong");
        list.record(imap(), wrong, &rejected(&imap()), at);
        let now = at + FIRST_HOLD;
        let mark = list
            .begin(&imap(), &wrong, now, wall())
            .expect("the hold ended")
            .expect("the row is marked");
        for login in [imap(), smtp()] {
            let held = list.begin(&login, &wrong, now, wall()).unwrap_err();
            assert!(held.from_list(), "{held}");
        }
        assert!(
            !list.holds(&imap(), now),
            "a dial in flight is no refusal the health check reports"
        );
        list.end(&imap(), &wrong, mark);
        assert!(list.begin(&smtp(), &wrong, now, wall()).is_ok());
    }

    /// The user acting gets past a dial in flight: the release clears its
    /// mark, so the user's own dial asks the server at once, and the late
    /// end of the superseded dial leaves the user's mark alone.
    #[test]
    fn the_user_acting_gets_past_a_dial_in_flight() {
        let mut list = Refusals::default();
        let at = Instant::now();
        let wrong = fingerprint("wrong");
        list.record(imap(), wrong, &rejected(&imap()), at);
        let now = at + FIRST_HOLD;
        let superseded = list
            .begin(&imap(), &wrong, now, wall())
            .expect("the hold ended")
            .expect("the row is marked");

        list.release(&smtp(), Some(wrong), now);
        let user = list
            .begin(&smtp(), &wrong, now, wall())
            .expect("the user's send asks the server at once")
            .expect("and marks the row");
        list.end(&imap(), &wrong, superseded);
        assert!(
            list.begin(&imap(), &wrong, now, wall()).is_err(),
            "the superseded dial's end left the user's mark"
        );
        list.end(&smtp(), &wrong, user);
        assert!(list.begin(&imap(), &wrong, now, wall()).is_ok());
    }

    /// A dial held only because another dial of its row is in flight is
    /// told so, not given a time the server is asked again at.
    #[test]
    fn a_dial_held_by_one_in_flight_says_a_login_is_being_tried() {
        let mut list = Refusals::default();
        let at = Instant::now();
        let wrong = fingerprint("wrong");
        list.record(imap(), wrong, &rejected(&imap()), at);
        let now = at + FIRST_HOLD;
        list.begin(&imap(), &wrong, now, wall()).unwrap();
        let held = list.begin(&smtp(), &wrong, now, wall()).unwrap_err();
        assert!(held.from_list());
        let text = held.to_string();
        assert!(
            text.ends_with(
                "(the server refused this password at the IMAP login earlier and a login with it \
                 is being tried right now; the server is asked again at once after the password \
                 is set again or a message is sent)"
            ),
            "{text}"
        );
    }

    /// A login unanswered by its deadline, with a password the list holds a
    /// refusal of, is one more step of the row's hold, holding from then on,
    /// and the answer from the list says the server did not answer; with a
    /// password never refused it records nothing.
    #[test]
    fn an_unanswered_login_of_a_refused_password_is_a_step_of_its_hold() {
        let mut list = Refusals::default();
        let at = Instant::now();
        let wrong = fingerprint("wrong");
        let first = list.record(imap(), wrong, &rejected(&imap()), at);
        let now = at + FIRST_HOLD;
        let mark = list.begin(&smtp(), &wrong, now, wall()).unwrap();
        list.unanswered(&smtp(), &wrong, mark, now);

        let held = list
            .begin(&imap(), &wrong, now + SECOND, wall())
            .expect_err("the unanswered login holds the row");
        assert_ne!(held.entry(), first.entry(), "a step of its own");
        let again = chrono::DateTime::<chrono::Local>::from(wall() + SECOND_HOLD - SECOND)
            .format("%H:%M")
            .to_string();
        assert!(
            held.to_string().ends_with(&format!(
                "(the server refused this password earlier and has not answered a later login; \
                 it is asked again at {again}, or at once after the password is set again or a \
                 sync is started)"
            )),
            "{held}"
        );
        assert!(list
            .refused(&imap(), &wrong, now + SECOND_HOLD - SECOND, wall())
            .is_some());
        assert!(
            list.refused(&imap(), &wrong, now + SECOND_HOLD, wall())
                .is_none(),
            "held for the second step, from the unanswered login on"
        );
        assert_eq!(
            held_for(&mut list, &imap(), "wrong", now + SECOND_HOLD),
            LONG_HOLD,
            "a refusal after it is the third in the row"
        );

        let right = fingerprint("right");
        let mark = list.begin(&imap(), &right, now, wall()).unwrap();
        list.unanswered(&imap(), &right, mark, now);
        assert!(
            list.begin(&imap(), &right, now, wall()).is_ok(),
            "a password never refused is not held for no answer"
        );
    }

    /// A mark older than [`MARK_LIFETIME`] is a dial that hung past every
    /// deadline, and the row is free for the next dial; the hung dial's late
    /// end leaves the newer mark alone.
    #[test]
    fn a_mark_older_than_any_dial_is_free() {
        let mut list = Refusals::default();
        let at = Instant::now();
        let wrong = fingerprint("wrong");
        list.record(imap(), wrong, &rejected(&imap()), at);
        let now = at + FIRST_HOLD;
        let hung = list
            .begin(&imap(), &wrong, now, wall())
            .expect("the hold ended")
            .expect("the row is marked");
        let before = now + MARK_LIFETIME - SECOND;
        assert!(list.refused(&smtp(), &wrong, before, wall()).is_some());
        assert!(list.begin(&smtp(), &wrong, before, wall()).is_err());

        let then = now + MARK_LIFETIME;
        assert!(
            list.refused(&smtp(), &wrong, then, wall()).is_none(),
            "a stale mark holds nothing"
        );
        let next = list
            .begin(&smtp(), &wrong, then, wall())
            .expect("a stale mark is free")
            .expect("the row is marked again");
        list.end(&imap(), &wrong, hung);
        assert!(
            list.begin(&imap(), &wrong, then, wall()).is_err(),
            "the hung dial's end left the new mark"
        );
        list.end(&smtp(), &wrong, next);
        assert!(list.begin(&imap(), &wrong, then, wall()).is_ok());
    }

    /// A secret the server never refused is dialled by every task that
    /// asks, unmarked, as the pool opens its sessions; so is a secret whose
    /// row a success dropped.
    #[test]
    fn a_secret_never_refused_is_dialled_concurrently() {
        let mut list = Refusals::default();
        let now = Instant::now();
        let right = fingerprint("right");
        for _ in 0..4 {
            assert_eq!(list.begin(&imap(), &right, now, wall()).unwrap(), None);
        }
    }

    /// The race the mark cannot close: a password never refused before is
    /// dialled by the tasks that ask together, so its first refusal may come
    /// back from as many dials as were in flight. The step after is one dial.
    #[test]
    fn the_first_refusal_of_a_new_password_is_met_by_the_dials_under_way() {
        let mut list = Refusals::default();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let through = [imap(), imap(), smtp()]
            .iter()
            .filter(|login| list.begin(login, &wrong, now, wall()).is_ok())
            .count();
        assert_eq!(through, 3);
        let first = list.record(imap(), wrong, &rejected(&imap()), now);
        let raced = list.record(smtp(), wrong, &rejected(&smtp()), now);
        assert_eq!(first.entry(), raced.entry(), "counted as one refusal");
        let then = now + FIRST_HOLD;
        let next = [imap(), smtp()]
            .iter()
            .filter(|login| list.begin(login, &wrong, then, wall()).is_ok())
            .count();
        assert_eq!(next, 1);
    }

    /// Two refusals of one secret inside the hold are one entry, a new
    /// refusal after the hold was let go is a new one.
    #[test]
    fn a_second_refusal_of_the_same_password_keeps_its_entry() {
        let mut list = Refusals::default();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let first = list.record(imap(), wrong, &rejected(&imap()), now);
        let raced = list.record(imap(), wrong, &rejected(&imap()), now);
        let sibling = list.record(smtp(), wrong, &rejected(&smtp()), now);
        assert_eq!(first.entry(), raced.entry());
        assert_eq!(first.entry(), sibling.entry());
        assert!(
            !list.holds(&imap(), now + FIRST_HOLD),
            "the race kept the first refusal's hold"
        );
        list.release(&imap(), None, now);
        assert!(!list.holds(&imap(), now));
        let again = list.record(imap(), wrong, &rejected(&imap()), now);
        assert_ne!(first.entry(), again.entry());
    }

    /// The chain is searched, so a context added on the way up does not hide
    /// the refusal from the caller that has to act on it.
    #[test]
    fn a_refusal_is_found_under_a_context() {
        use anyhow::Context;
        let error = Err::<(), _>(rejected(&imap()))
            .context("listing the folders")
            .unwrap_err();
        assert!(login_rejected(&error).is_some());
        assert!(login_rejected(&anyhow::anyhow!("IMAP login failed: no")).is_none());
    }

    /// A refused SMTP login is what `account.credentials` and the health
    /// check read for the account, and a stored password lets go of it.
    #[test]
    fn a_refused_smtp_login_is_the_accounts_rejected_login_until_forgotten() {
        let config: crate::config::GlobalConfig = toml::from_str(
            "[[accounts]]\nname = \"held\"\n[accounts.imap]\nhost = \"imap.held-smtp.test\"\n\
             [accounts.smtp]\nhost = \"smtp.held-smtp.test\"\nusername = \"held\"\n",
        )
        .unwrap();
        let account = &config.accounts[0];
        assert!(rejected_logins(account).is_empty());
        refuse_for_test(Login::of_send(account).unwrap());
        assert_eq!(rejected_logins(account), [RejectedLogin::Smtp]);
        forget_account(account);
        assert!(rejected_logins(account).is_empty());
    }

    /// A password account makes an IMAP and an SMTP login, a Graph account
    /// its sign-in, and a local-only account none.
    #[test]
    fn each_kind_of_account_makes_its_own_logins() {
        let config: crate::config::GlobalConfig = toml::from_str(
            "[[accounts]]\nname = \"tum\"\n[accounts.imap]\nhost = \"imap.tum.test\"\n\
             [accounts.smtp]\nhost = \"smtp.tum.test\"\n\n\
             [[accounts]]\nname = \"hines\"\nauth_method = \"graph\"\n\n\
             [[accounts]]\nname = \"notes\"\n",
        )
        .unwrap();
        let [tum, hines, notes] = &config.accounts[..] else {
            panic!("three accounts");
        };
        assert!(matches!(Login::of_mail(tum), Some(Login::Imap(_))));
        assert!(matches!(Login::of_send(tum), Some(Login::Smtp(_))));
        assert_eq!(Login::of(tum, RejectedLogin::Graph), None);
        assert_eq!(Login::of_mail(hines), Some(Login::Graph("hines".into())));
        assert_eq!(Login::of_send(hines), Some(Login::Graph("hines".into())));
        assert_eq!(Login::of(hines, RejectedLogin::Imap), None);
        assert_eq!(Login::of_mail(notes), None);
        assert_eq!(Login::of_send(notes), None);
    }
}
