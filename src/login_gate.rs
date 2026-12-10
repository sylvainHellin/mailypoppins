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
//! and when no login is attempted with its identity and secret any more
//! (`a_replaced_password_drops_its_row`). A new secret has no row, so it is
//! asked at once.
//!
//! # A restart keeps the list
//!
//! The daemon keeps the list in `<data_dir>/login-holds.json` ([`keep`],
//! `holds_file`, PERSO-309), so the daemon that starts next holds a refused
//! password for what is left of its hold and counts the next refusal as the
//! next step, where a restart would otherwise send the password up to three
//! times again, one per task that dials, and a profile daemon, which stops a
//! minute after its last client, at every start
//! (`a_refused_password_is_held_by_the_next_daemon_of_the_data_directory`,
//! `the_step_of_a_hold_survives_a_restart`, and end to end
//! `tests/daemon_diagnostics.rs`'s
//! `a_restarted_daemon_does_not_send_the_refused_password_again`). A row
//! reaches the file under the lock that changed it, and leaves it when it
//! ends in the list (`a_login_the_server_took_leaves_nothing_for_the_next_daemon`,
//! `a_changed_password_drops_its_row_from_the_file`); the health check
//! reports the refusal from the first moment of the next daemon, before any
//! dial.
//!
//! - The file is one per data directory, which a profile has to itself, so
//!   a profile's daemon and the default one never read each other's holds,
//!   an account both configure included
//!   (`two_data_directories_and_two_users_keep_their_holds_apart`). It is
//!   not in a store: a row is a user name and a secret that two accounts may
//!   share, and a store is one account's and is deleted and rebuilt.
//! - No secret is in it. The list compares, and the file keeps,
//!   HMAC-SHA256 of the secret under 32 random bytes that only the active
//!   secrets backend holds ([`KEY_SECRET`]), so testing a guess against the
//!   file takes what reading the password itself takes: the machine's ID
//!   and the user for the encrypted file, the unlocked keyring for the
//!   keyring, where a key derived from the machine alone would make the
//!   file the first thing on disk a password can be guessed from
//!   (`the_file_holds_no_secret_and_no_unkeyed_hash_of_one`,
//!   `the_key_is_random_and_of_the_secrets_backend_alone`, and end to end
//!   `a_kept_refusal_is_keyed_by_a_key_the_secrets_backend_holds`). The
//!   daemon reads the key at [`keep`], and a backend that holds none gets
//!   one with the first row that is kept, so a daemon that meets no refusal
//!   stores nothing (`the_first_kept_row_puts_the_key_into_the_secrets_backend`).
//!   A backend that lost its key while no daemon held it (a reboot with
//!   the kernel keyring, a secrets file that no longer decrypts) leaves a
//!   file written under another key, which holds nothing and is removed at
//!   that start (`a_file_written_under_another_key_holds_nothing_here`);
//!   one that cannot be read, or takes no key, leaves the list in memory.
//!   `mp config reset-secrets` empties the backend under the running
//!   daemon, which holds the key: the list stays as it is, and the key goes
//!   back with the next row that is kept, at once when the list holds one,
//!   after a reset that failed on a file it could not remove too, so with
//!   the encrypted-file backend, while a row is held, every reset that ran
//!   is followed by a secrets file whose one entry is the key (the keyring
//!   is not emptied by a reset and keeps its key); a reset refused for its
//!   parameters does nothing
//!   ([`secrets_reset`],
//!   `a_reset_of_the_secrets_puts_the_key_back_for_the_rows_the_list_holds`,
//!   `a_reset_of_the_secrets_does_not_wait_for_the_retry_of_a_save_that_failed`,
//!   and end to end the `a_refusal_..._reset_...` and `..._reset_...`
//!   tests of `tests/daemon_diagnostics.rs`). A daemon whose secrets file
//!   did not decrypt opened no backend and holds its list in memory until
//!   that reset, which keeps it under the key the process has hashed under
//!   since its first login, whichever login that was
//!   (`a_key_made_before_the_list_was_kept_is_taken_by_a_backend_that_holds_none`,
//!   `the_rows_of_a_list_kept_late_reach_the_file`).
//! - The file tells the end of a hold on the wall clock and the list counts
//!   on the monotonic one. At a start a hold runs for the time the file
//!   leaves it, and for the length of its step at most. A wall clock set
//!   back while no daemon ran therefore holds a password for one step from
//!   the first start after it and no longer: that start tells the file the
//!   end the hold has now, so the starts after it go on from what is left
//!   of that step. A hold that ended is held again by a clock set back to
//!   before its end, for what is then left of it and a step at most; a row
//!   written again after its hold ended keeps the time the hold ended, so
//!   the write does not move that end forward. One set forward ends a hold
//!   early, at the cost of one login
//!   (`a_wall_clock_set_back_holds_a_password_no_longer_than_its_step`,
//!   `a_hold_cut_to_its_step_is_not_started_again_by_the_next_start`,
//!   `a_row_written_again_after_its_hold_ended_is_not_held_again_by_a_clock_set_back`).
//!   A dial's in-flight mark is not kept.
//! - A file that cannot be read, is no list or was written under another
//!   key is logged and starts the daemon with no row, and a save that fails
//!   is logged once and tried again [`SAVE_RETRY`] later, the list holding
//!   on in memory (`a_holds_file_that_cannot_be_read_starts_with_no_holds`,
//!   `a_save_that_failed_is_tried_again_later`).
//! - Two daemons may share a data directory for a moment, one stopping
//!   while the next starts: a save changes only the rows its list changed,
//!   under a lock beside the file
//!   (`two_daemons_of_one_data_directory_keep_each_others_rows`,
//!   `saves_at_once_neither_break_the_file_nor_drop_a_row`). Only an answer
//!   of the server writes a whole row, a refusal or a login it did not
//!   answer, and only a login it took or a password replaced ends one. What
//!   a list learns otherwise (another login presents the password, the user
//!   ended the hold, the hold was cut at the start) is told to a row the
//!   file still has, its logins and an earlier end of the same step, so a
//!   row the other daemon ended is not written back and a step it recorded
//!   stays (`a_row_one_daemon_ended_is_not_written_back_by_the_other`,
//!   `a_row_the_other_daemon_stepped_keeps_its_step_and_takes_the_logins`).
//! - A row whose hold ended more than [`FORGOTTEN_AFTER`] ago is dropped at
//!   a start: a login no daemon attempts any more (an account removed from
//!   the configuration) would keep its row for good
//!   (`a_row_no_daemon_touched_for_a_month_is_forgotten`).
//!
//! Only the daemon keeps its list, and from one of three moments, each a
//! call of [`keep`] that finds a secrets backend open: its start, the
//! reload that brings it its first configuration
//! (`a_daemon_configured_after_its_start_keeps_its_refusals`), and a
//! `config.reset_secrets` that ran, which is where a daemon that started
//! over a secrets file it could not decrypt begins. A backend
//! that some other method opens on the way (a password stored, a
//! credentials read) starts nothing: the list stays in memory until the
//! next of those three. A process that never calls [`keep`] holds its list
//! in memory under a random key of its own, and so does a unit test of this
//! crate, in which [`keep`] does nothing: its list is every test's, and
//! the paths a test sets are of its own thread
//! (`the_list_of_a_test_process_is_never_kept`).
//!
//! # What the clients read
//!
//! The health check and `account.credentials` read no secret: they report a
//! login refused while the row of the secret it was last attempted with
//! holds, so the SMTP login of a shared password is reported once it was
//! attempted within the hold, and a dial in flight is not reported
//! (`a_dial_in_flight_holds_the_others_of_its_row`). `config.probe` dials
//! past the gate: a probe is the user asking the server.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Context;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use hmac::{Hmac, Mac};
use log::{debug, info, warn};
use mp_protocol::account::RejectedLogin;
use sha2::Sha256;

use crate::config::{AccountConfig, AuthMethod, ServerLogin};
use crate::secrets::SecretsBackend;

mod holds_file;

/// How long a password refused once in a row is held.
pub const FIRST_HOLD: Duration = Duration::from_secs(2 * 60);

/// How long a password refused twice in a row is held.
pub const SECOND_HOLD: Duration = Duration::from_secs(10 * 60);

/// How long a password refused three times or more in a row is held, and a
/// Graph sign-in from its first refusal.
pub const LONG_HOLD: Duration = Duration::from_secs(60 * 60);

/// The file name of the kept list under the data directory.
pub const HOLDS_FILE: &str = "login-holds.json";

/// `<data_dir>/login-holds.json`.
pub fn holds_path() -> PathBuf {
    crate::config::mailypoppins_data_dir().join(HOLDS_FILE)
}

/// How long after its hold ended a row of the file is still taken up by a
/// daemon that starts. A row nothing stepped, took or replaced for this long
/// is of a login no daemon has attempted since (an account removed from the
/// configuration, or no daemon run at all), and without this it would stay
/// in the file for good.
pub const FORGOTTEN_AFTER: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Keep the list in [`holds_path`] from here on, and take up the rows the
/// daemon before this one left there. The daemon calls it once its secrets
/// backend is open, at its start and at a configuration that opens one, and
/// before the dials that follow; a call after the list is kept does
/// nothing, and a process that never calls it holds its list in memory
/// only.
///
/// The key the secrets are hashed under is read from the secrets backend
/// here ([`KEY_SECRET`]). A backend that holds none yet gets one with the
/// first row that is kept, and one that cannot be read leaves the list in
/// memory, logged once: no start fails over the list. A file that cannot be
/// read, or was written under another key, is logged and starts the daemon
/// with no row.
///
/// A login may have asked the gate before any backend could be asked, which
/// fixed a key of this process's own ([`key`]): a Graph account does at its
/// first tick, token cache or none, in a daemon whose secrets file does not
/// decrypt. A backend that holds no key takes that one, and the rows
/// recorded under it reach the file ([`Key::home`]); one that holds another
/// leaves the list in memory until the daemon's next start.
///
/// It does nothing in a unit test of this crate. The list of a test
/// process is the one of every test in it, and the daemon calls this on a
/// blocking thread ([`crate::daemon::config::login_gate_task`]), where the
/// paths a test set for its own thread do not hold: a test that swaps a
/// configuration in process would keep the rows of every test in the user's
/// own data directory and put the key into the user's own secrets. A test
/// of the kept list builds its own [`Refusals`] over a path and a backend
/// of its own ([`Refusals::keep_at`]), and the daemon tests run the built
/// binary (`the_list_of_a_test_process_is_never_kept`).
pub fn keep() {
    if cfg!(test) {
        return;
    }
    if refusals().keeping.is_some() {
        return;
    }
    if crate::secrets::active_backend().is_none() {
        debug!("[login-gate] no secrets backend is open: the refused logins are in memory");
        return;
    }
    let key = KEY.get_or_init(|| Key::kept_in(&ProcessSecrets));
    let store = match key.home(&ProcessSecrets) {
        Ok(store) => store,
        Err(why) => {
            // Once per reason, not at every reload and reset that asks.
            static TOLD: Mutex<Option<String>> = Mutex::new(None);
            let mut told = TOLD.lock().unwrap_or_else(PoisonError::into_inner);
            if told.as_ref() != Some(&why) {
                warn!("[login-gate] the refused logins are kept in memory only: {why}");
                *told = Some(why);
            }
            return;
        }
    };
    let mut list = refusals();
    if list.keeping.is_some() {
        // Another call kept it meanwhile.
        return;
    }
    list.keep_at(holds_path(), Instant::now(), SystemTime::now());
    if let (true, Some(keeping)) = (store, &mut list.keeping) {
        keeping.secrets = Some(Box::new(ProcessSecrets));
    }
}

/// The secrets backend was emptied under the running daemon
/// (`config.reset_secrets`), and the key of the list went with what it held.
///
/// The reset changes nothing about what a server refused, so the list stays
/// as it is, in memory and in its file: a password stored again after it
/// keeps its count, and another one ends its row as any replaced password
/// does. The key is put back into the backend with the next row that is
/// kept, and at once when the list holds a row, so the daemon that starts
/// next reads the file; a list with no row puts nothing back. A daemon whose
/// backend opened only with the reset, over a secrets file it could not
/// decrypt, keeps its list from here on, whatever login asked the gate
/// before ([`keep`]).
///
/// The daemon calls it after every `config.reset_secrets` that ran, one
/// that failed on a file it could not remove included, since the secrets
/// file is the first thing a reset removes; a reset refused for its
/// parameters removed nothing and does not get here. With the
/// encrypted-file backend, while the list holds a row, each reset that ran
/// is therefore followed at once by a new secrets file whose one entry is
/// the key; a reset does not empty the keyring, which keeps its key.
/// Nothing in a unit test, whose list is never kept ([`keep`]).
pub fn secrets_reset() {
    keep();
    refusals().rearm(Box::new(ProcessSecrets));
}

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
    hold_of(matches!(login, Login::Graph(_)), in_a_row)
}

/// [`hold`] of a row, which knows of its logins only whether they are a
/// sign-in.
fn hold_of(sign_in: bool, in_a_row: u32) -> Duration {
    match (sign_in, in_a_row) {
        (true, _) => LONG_HOLD,
        (false, 0 | 1) => FIRST_HOLD,
        (false, 2) => SECOND_HOLD,
        (false, _) => LONG_HOLD,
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

/// The refused secret, as the list compares it and as its file keeps it:
/// never the secret itself, and a hash no guess can be tested against
/// without [`key`], which only the secrets backend holds.
fn fingerprint(secret: &str) -> [u8; 32] {
    keyed(&key().bytes, secret)
}

/// HMAC-SHA256 of `text` under `key`.
fn keyed(key: &[u8; 32], text: &str) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(text.as_bytes());
    mac.finalize().into_bytes().into()
}

/// The name the key is kept under in the secrets backend, as base64. No
/// account's password can be stored under it: those are
/// `imap-password-<account>` and `smtp-password-<account>`.
const KEY_SECRET: &str = "login-gate-key";

/// What this process hashes every secret under: 32 random bytes.
struct Key {
    bytes: [u8; 32],
    origin: KeyOrigin,
}

/// Where a [`Key`] is from, which says whether a later daemon can have it.
enum KeyOrigin {
    /// The secrets backend held it: the key of the daemons before this one.
    Stored,
    /// The secrets backend held none, so this process made it; it is put
    /// there before the first row hashed under it reaches the file
    /// ([`store_key`]).
    New,
    /// This process made it for a login that asked the gate before any
    /// secrets backend could be asked ([`key`]). A backend that holds no key
    /// takes it as it takes a [`KeyOrigin::New`] one ([`Key::home`]).
    Early,
    /// This process's alone, with the reason, so no later daemon could read
    /// a list kept under it and the list stays in memory.
    Unkept(String),
}

impl Key {
    /// The key `secrets` holds, a new one when it holds none, or one of this
    /// process alone when it cannot be read.
    fn kept_in(secrets: &dyn SecretsBackend) -> Self {
        match stored_key(secrets) {
            Ok(Some(bytes)) => Self {
                bytes,
                origin: KeyOrigin::Stored,
            },
            Ok(None) => Self {
                bytes: rand::random(),
                origin: KeyOrigin::New,
            },
            Err(e) => Self {
                bytes: rand::random(),
                origin: KeyOrigin::Unkept(format!("{e:#}")),
            },
        }
    }

    /// Whether a list hashed under the key can be kept, `secrets` being the
    /// backend: `Ok(false)` when it holds the key, `Ok(true)` when it holds
    /// none and is given this one with the first row that is kept, and the
    /// reason when the list stays in memory.
    ///
    /// A key made before the backend could be asked is asked about here, at
    /// every call: a backend that holds none takes it, so a list is kept
    /// whatever login asked the gate first, and one that holds another key
    /// cannot, since this process hashed under its own and the file of that
    /// other key is another daemon's to read.
    fn home(&self, secrets: &dyn SecretsBackend) -> Result<bool, String> {
        match &self.origin {
            KeyOrigin::Stored => Ok(false),
            KeyOrigin::New => Ok(true),
            KeyOrigin::Unkept(why) => Err(why.clone()),
            KeyOrigin::Early => match stored_key(secrets) {
                Ok(None) => Ok(true),
                Ok(Some(stored)) if stored == self.bytes => Ok(false),
                Ok(Some(_)) => Err(
                    "a login was attempted before the secrets backend was open, and the \
                     backend holds another key than the one made for that login"
                        .into(),
                ),
                Err(e) => Err(format!("{e:#}")),
            },
        }
    }
}

/// The key `secrets` holds for the list, `None` when it holds none or holds
/// under the name what is no key, which the next [`store_key`] replaces.
fn stored_key(secrets: &dyn SecretsBackend) -> anyhow::Result<Option<[u8; 32]>> {
    match secrets.get(KEY_SECRET) {
        Ok(text) => {
            let key = BASE64
                .decode(text.trim())
                .ok()
                .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok());
            if key.is_none() {
                warn!("[login-gate] the secrets backend holds no key under '{KEY_SECRET}'");
            }
            Ok(key)
        }
        Err(e) if crate::secrets::is_missing(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Put `key` into `secrets` for the daemons after this one. A key another
/// daemon put there meanwhile stays, and is an error: this process hashed
/// under its own, so what it would write no later daemon could read.
fn store_key(secrets: &dyn SecretsBackend, key: &[u8; 32]) -> anyhow::Result<()> {
    match stored_key(secrets)? {
        Some(stored) if stored == *key => Ok(()),
        Some(_) => anyhow::bail!(
            "another daemon put another key into the secrets backend since this one started"
        ),
        None => secrets.set(KEY_SECRET, &BASE64.encode(key)),
    }
}

/// The secrets backend this process opened.
struct ProcessSecrets;

impl SecretsBackend for ProcessSecrets {
    fn get(&self, key: &str) -> anyhow::Result<String> {
        crate::config::get_secret(key)
    }

    fn set(&self, key: &str, value: &str) -> anyhow::Result<()> {
        crate::config::set_secret(key, value)
    }

    fn delete(&self, key: &str) -> anyhow::Result<()> {
        crate::secrets::delete(key)
    }
}

static KEY: OnceLock<Key> = OnceLock::new();

/// The key of this process: the one [`keep`] read from the secrets backend
/// or made for it, and in a process that hashes a secret before that, a
/// test or a daemon whose backend was not open at its first login, a random
/// one made here, which [`keep`] takes for the list's if the backend holds
/// none when it is asked.
fn key() -> &'static Key {
    KEY.get_or_init(|| Key {
        bytes: rand::random(),
        origin: KeyOrigin::Early,
    })
}

fn refusals() -> Locked<'static> {
    static REFUSALS: OnceLock<Mutex<Refusals>> = OnceLock::new();
    Locked::of(REFUSALS.get_or_init(Mutex::default))
}

/// The list, locked. What its holder changed is in the list's file by the
/// time the lock is let go ([`Refusals::save`]), so no caller can change the
/// list and leave the file behind.
struct Locked<'a>(MutexGuard<'a, Refusals>);

impl<'a> Locked<'a> {
    fn of(list: &'a Mutex<Refusals>) -> Self {
        // A panic while the lock was held cannot leave the maps half
        // written: every critical section leaves them consistent between
        // its writes.
        Self(list.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Deref for Locked<'_> {
    type Target = Refusals;

    fn deref(&self) -> &Refusals {
        &self.0
    }
}

impl DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut Refusals {
        &mut self.0
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        self.0.save(Instant::now(), SystemTime::now());
    }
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
        | Login::Caldav(server, _) => server.username.to_ascii_lowercase(),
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
    /// The file the list is kept in, `None` for a list held in memory only.
    keeping: Option<Keeping>,
}

/// The file a list is kept in ([`holds_file`]), and what of the list the
/// file does not tell yet.
struct Keeping {
    path: PathBuf,
    /// The rows the server's answers moved since the last save: stepped by
    /// a refusal or a login it did not answer, or ended. A save writes these
    /// whole, or ends them, whatever the file tells of them.
    changed: HashSet<RowKey>,
    /// The rows this list learnt something else about since the last save:
    /// another set of logins presents the secret, the user ended the hold,
    /// or the hold was cut to its step at the start. A save tells that to a
    /// row the file still has and writes none back: another daemon of the
    /// data directory may have ended the row on a login the server took.
    amended: HashSet<RowKey>,
    /// The file was no list this daemon reads when it started, so the next
    /// save replaces the whole of it.
    replace: bool,
    /// Where the key is put before the next row hashed under it reaches
    /// the file: the secrets backend that held none when the daemon started,
    /// or was emptied since ([`Refusals::rearm`]). `None` once the key is
    /// there.
    secrets: Option<Box<dyn SecretsBackend>>,
    /// The last save's failure and when it is tried again: logged once, and
    /// not met again by every dial in between.
    failed: Option<(String, Instant)>,
    /// How long a save waits for another daemon's save to end:
    /// [`holds_file::LOCK_WAIT`], which a test of saves made at once lifts.
    lock_wait: Duration,
}

/// How long after a save that failed the next one is tried.
const SAVE_RETRY: Duration = Duration::from_secs(30);

impl Refusals {
    /// Note that `login` is attempted with `secret`, and drop the rows no
    /// login is attempted with any more: a password replaced is a row nothing
    /// reads.
    fn see(&mut self, login: &Login, secret: &[u8; 32]) {
        if self.seen.get(login) == Some(secret) {
            return;
        }
        let previous = self.seen.insert(login.clone(), *secret);
        // A row is kept with the logins that present it: the one this login
        // presented, which may end below, and the one it presents now.
        let presented = previous.map(|previous| RowKey::of(login, &previous));
        for key in presented.into_iter().chain([RowKey::of(login, secret)]) {
            if self.rows.contains_key(&key) {
                self.amended(key);
            }
        }
        let live: Vec<RowKey> = self
            .seen
            .iter()
            .map(|(seen, secret)| RowKey::of(seen, secret))
            .collect();
        let mut dropped = Vec::new();
        self.rows.retain(|key, _| {
            let presented = live.contains(key);
            if !presented {
                dropped.push(key.clone());
            }
            presented
        });
        for key in dropped {
            self.changed(key);
        }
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
        // Saturating, since the count may come from a file anyone wrote.
        let in_a_row = previous.map_or(1, |row| row.in_a_row.saturating_add(1));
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
        self.rows.insert(key.clone(), row);
        self.changed(key);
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
        let key = RowKey::of(login, &secret);
        if let Some(row) = self.rows.get_mut(&key) {
            row.until = row.until.min(now);
            row.in_flight = None;
            self.amended(key);
        }
    }

    /// `login` succeeded with `secret`: drop its row, count and all, for
    /// every login that shares it.
    fn accept(&mut self, login: &Login, secret: &[u8; 32]) {
        self.see(login, secret);
        let key = RowKey::of(login, secret);
        if self.rows.remove(&key).is_some() {
            self.changed(key);
        }
    }

    fn holds(&self, login: &Login, now: Instant) -> bool {
        self.seen
            .get(login)
            .and_then(|secret| self.rows.get(&RowKey::of(login, secret)))
            .is_some_and(|row| row.holds(now))
    }

    /// Note that the server's answer moved the row of `key`, stepped or
    /// ended, which the next save writes to the list's file.
    fn changed(&mut self, key: RowKey) {
        if let Some(keeping) = &mut self.keeping {
            keeping.changed.insert(key);
        }
    }

    /// Note that the row of `key` has other logins or an earlier end than
    /// the list's file tells, which the next save tells a row the file
    /// still has.
    fn amended(&mut self, key: RowKey) {
        if let Some(keeping) = &mut self.keeping {
            keeping.amended.insert(key);
        }
    }

    /// Keep the list in `path` from here on, and take up the rows it holds
    /// at `now`, `wall` on the wall clock: what [`keep`] does. A list that
    /// was not kept until now may hold rows of its own, recorded since the
    /// process started: they are the newer word on their logins, and reach
    /// the file with the save that follows. They were hashed under a key
    /// made before any secrets backend could be asked, and a file this list
    /// can read under that key is one it wrote itself, after this call, so
    /// none of them is of a user and secret the file holds a row of. Only a
    /// login whose whole exchange with the server fell between [`keep`]
    /// reading a stored key and this call would be, and the file's row then
    /// stands for it.
    ///
    /// The file tells the end of a hold on the wall clock, the one clock two
    /// daemons share, and the list counts on the monotonic one. A hold with
    /// time left runs for that time, and for the length of its step at most:
    /// a wall clock set back while no daemon ran would otherwise hold the
    /// password for the stretch it went back. A hold cut so is saved with
    /// the end it has now. A hold that ended keeps its
    /// row and its count, so the next refusal is the next step, unless it
    /// ended more than [`FORGOTTEN_AFTER`] ago.
    ///
    /// Answers how many rows it took up from the file, which it logs.
    fn keep_at(&mut self, path: PathBuf, now: Instant, wall: SystemTime) -> usize {
        let mut keeping = Keeping {
            path,
            changed: HashSet::new(),
            amended: HashSet::new(),
            replace: false,
            secrets: None,
            failed: None,
            lock_wait: holds_file::LOCK_WAIT,
        };
        // What the server answered this process before the list was kept.
        keeping.changed.extend(self.rows.keys().cloned());
        // The rows of the file that reached the list.
        let mut read = Vec::new();
        match holds_file::read(&keeping.path, &key().bytes) {
            Ok(rows) => {
                for kept in rows {
                    let left = match kept.until.duration_since(wall) {
                        Ok(left) => {
                            let step = hold_of(kept.key.sign_in, kept.in_a_row);
                            if left > step {
                                // The file is told the end the hold has
                                // now, or every start after this one would
                                // cut it again and hold a step of its own.
                                keeping.amended.insert(kept.key.clone());
                            }
                            left.min(step)
                        }
                        Err(ended) if ended.duration() > FORGOTTEN_AFTER => {
                            keeping.changed.insert(kept.key);
                            continue;
                        }
                        Err(_) => Duration::ZERO,
                    };
                    for login in kept.logins {
                        // A login attempted since the start presents what
                        // it was attempted with.
                        self.seen.entry(login).or_insert(kept.key.secret);
                    }
                    read.push(kept.key.clone());
                    self.next_entry += 1;
                    let row = Row {
                        until: now + left,
                        in_a_row: kept.in_a_row,
                        entry: self.next_entry,
                        refused_at: kept.refused_at,
                        answer: kept.answer,
                        unanswered: kept.unanswered,
                        in_flight: None,
                    };
                    self.rows.insert(kept.key, row);
                }
            }
            Err(e) => {
                warn!("[login-gate] starting with no refused logins: {e:#}");
                keeping.replace = true;
            }
        }
        // A row is one a login presents ([`Refusals::see`]); a file that
        // names none for a row, or one login for two, tells a row nothing
        // would ever end.
        let live: Vec<RowKey> = self
            .seen
            .iter()
            .map(|(seen, secret)| RowKey::of(seen, secret))
            .collect();
        self.rows.retain(|key, _| {
            let presented = live.contains(key);
            if !presented {
                keeping.changed.insert(key.clone());
            }
            presented
        });
        // Not the rows the list recorded itself before it was kept, nor a
        // row of the file no login presents.
        let taken = read
            .iter()
            .filter(|key| self.rows.contains_key(key))
            .count();
        if taken > 0 {
            info!(
                "[login-gate] took up {taken} refused login(s) from {}",
                keeping.path.display()
            );
        }
        self.keeping = Some(keeping);
        taken
    }

    /// `secrets` may hold the key no longer: it is put there again before
    /// the next row reaches the file, and by the save that follows when the
    /// list holds a row, each of which is told to the file again as it is.
    /// Nothing for a list held in memory only.
    fn rearm(&mut self, secrets: Box<dyn SecretsBackend>) {
        let Some(keeping) = &mut self.keeping else {
            return;
        };
        keeping.secrets = Some(secrets);
        keeping.amended.extend(self.rows.keys().cloned());
        // The reset's own save is not put off by one that failed before it.
        keeping.failed = None;
    }

    /// Tell the list's file what changed since the last save, at `now`,
    /// `wall` on the wall clock: nothing for a list held in memory only, and
    /// nothing when nothing changed, which is nearly every call. A row the
    /// server's answer moved is written whole or ended; one this list only
    /// learnt something else about is told to the file's row, if it still
    /// has one ([`holds_file::update`]).
    ///
    /// A save that fails is logged and tried again by the next one; the list
    /// holds on in memory as it did before it was kept.
    fn save(&mut self, now: Instant, wall: SystemTime) {
        let Self {
            keeping: Some(keeping),
            rows,
            seen,
            ..
        } = self
        else {
            return;
        };
        if keeping.changed.is_empty() && keeping.amended.is_empty() && !keeping.replace {
            return;
        }
        if matches!(&keeping.failed, Some((_, again)) if now < *again) {
            return;
        }
        // A key no daemon after this one can read keeps nothing, so it is
        // in the secrets backend before a row hashed under it is written.
        let stored = match &keeping.secrets {
            Some(secrets) if !rows.is_empty() => store_key(secrets.as_ref(), &key().bytes)
                .context("the key of the refused logins is not in the secrets backend"),
            _ => Ok(()),
        };
        if stored.is_ok() && !rows.is_empty() {
            keeping.secrets = None;
        }
        let saved = stored.and_then(|()| loop {
            let list = rows
                .iter()
                .filter(|(key, _)| {
                    keeping.replace
                        || keeping.changed.contains(key)
                        || keeping.amended.contains(key)
                })
                .map(|(key, row)| holds_file::Kept {
                    key: key.clone(),
                    in_a_row: row.in_a_row,
                    // A hold that ended is told at the time it ended, so a
                    // wall clock set back later does not start it again.
                    until: match row.until.checked_duration_since(now) {
                        Some(left) => wall + left,
                        None => wall
                            .checked_sub(now.duration_since(row.until))
                            .unwrap_or(SystemTime::UNIX_EPOCH),
                    },
                    refused_at: row.refused_at,
                    answer: row.answer.clone(),
                    unanswered: row.unanswered,
                    logins: seen
                        .iter()
                        .filter(|(login, secret)| RowKey::of(login, secret) == *key)
                        .map(|(login, _)| login.clone())
                        .collect(),
                })
                .collect();
            let update = holds_file::Update {
                replace: keeping.replace,
                list,
                changed: &keeping.changed,
                lock_wait: keeping.lock_wait,
            };
            match holds_file::update(&keeping.path, &key().bytes, update) {
                // The file stopped being a list while the daemon ran: the
                // whole list replaces it, as at a start that found it so.
                Err(e) if !keeping.replace && e.is::<holds_file::NoList>() => {
                    warn!("[login-gate] replacing the refused logins: {e:#}");
                    keeping.replace = true;
                }
                result => break result,
            }
        });
        match saved {
            Ok(()) => {
                keeping.changed.clear();
                keeping.amended.clear();
                keeping.replace = false;
                keeping.failed = None;
            }
            Err(e) => {
                let failure = format!("{e:#}");
                if !matches!(&keeping.failed, Some((last, _)) if *last == failure) {
                    warn!("[login-gate] could not keep the refused logins: {failure}");
                }
                keeping.failed = Some((failure, now + SAVE_RETRY));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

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

    /// A directory standing for a daemon's data directory, and the file its
    /// list is kept in.
    fn holds_file() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(HOLDS_FILE);
        (dir, file)
    }

    /// The list of a daemon that starts at `now`, `wall` on the wall clock,
    /// and keeps its list in `file`.
    fn kept(file: &std::path::Path, now: Instant, wall: SystemTime) -> Refusals {
        let mut list = Refusals::default();
        list.keep_at(file.to_path_buf(), now, wall);
        list
    }

    /// How long from `at` the list goes on answering `login` with `secret`
    /// itself, to the second, with no new refusal.
    fn still_held(list: &mut Refusals, login: &Login, secret: &str, at: Instant) -> Duration {
        let mut held = Duration::ZERO;
        while list
            .refused(login, &fingerprint(secret), at + held, wall())
            .is_some()
        {
            held += SECOND;
        }
        held
    }

    /// The restart PERSO-309 is about: a password the server refused is not
    /// sent again by the daemon that starts next over the same data
    /// directory. Its health check reports the refusal before any dial, the
    /// hold ends when it would have, and another password is asked at once.
    #[test]
    fn a_refused_password_is_held_by_the_next_daemon_of_the_data_directory() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let (wrong, other) = (fingerprint("wrong"), fingerprint("other"));
        let mut first = kept(&file, now, wall());
        first.record(imap(), wrong, &rejected(&imap()), now);
        first.save(now, wall());
        drop(first);

        let (later, later_wall) = (now + 30 * SECOND, wall() + 30 * SECOND);
        let mut second = kept(&file, later, later_wall);
        assert!(
            second.holds(&imap(), later),
            "the health check reads the refusal before any dial"
        );
        let held = second
            .refused(&imap(), &wrong, later, later_wall)
            .expect("the password refused before the restart is not sent again");
        assert!(held.from_list());
        let again = chrono::DateTime::<chrono::Local>::from(wall() + FIRST_HOLD)
            .format("%H:%M")
            .to_string();
        assert!(
            held.to_string().starts_with(&format!(
                "IMAP login failed: no response: LOGIN failed. (the server refused this \
                 password earlier and is asked again at {again}, "
            )),
            "{held}"
        );
        let smtp_held = second
            .refused(&smtp(), &wrong, later, later_wall)
            .expect("nor at the account's other login");
        assert!(
            smtp_held.to_string().contains("at the IMAP login earlier"),
            "{smtp_held}"
        );
        assert!(second
            .refused(&imap(), &wrong, now + FIRST_HOLD, wall() + FIRST_HOLD)
            .is_none());
        assert!(
            second.refused(&smtp(), &other, later, later_wall).is_none(),
            "another password is asked at once"
        );
    }

    /// The count of refusals in a row is kept with the hold: a daemon that
    /// starts within the hold holds for what is left of it, and one that
    /// starts after it asks the server at once and holds its next refusal at
    /// the next step.
    #[test]
    fn the_step_of_a_hold_survives_a_restart() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let mut first = kept(&file, now, wall());
        assert_eq!(held_for(&mut first, &imap(), "wrong", now), FIRST_HOLD);
        let (at, at_wall) = (now + FIRST_HOLD, wall() + FIRST_HOLD);
        assert_eq!(held_for(&mut first, &imap(), "wrong", at), SECOND_HOLD);
        first.save(at, at_wall);
        drop(first);

        let (mid, mid_wall) = (at + 3 * MINUTE, at_wall + 3 * MINUTE);
        let mut within = kept(&file, mid, mid_wall);
        assert_eq!(
            still_held(&mut within, &imap(), "wrong", mid),
            SECOND_HOLD - 3 * MINUTE
        );
        drop(within);

        let day = 24 * 60 * MINUTE;
        let (late, late_wall) = (at + day, at_wall + day);
        let mut after = kept(&file, late, late_wall);
        assert!(!after.holds(&imap(), late));
        assert!(
            after
                .refused(&imap(), &fingerprint("wrong"), late, late_wall)
                .is_none(),
            "a hold that ended while no daemon ran holds nothing"
        );
        assert_eq!(
            held_for(&mut after, &imap(), "wrong", late),
            LONG_HOLD,
            "the refusal after the restart is the third in a row"
        );
    }

    /// A login the server took ends the row in the file too, so the next
    /// daemon knows neither the hold nor the count, and a list with no row
    /// leaves no file.
    #[test]
    fn a_login_the_server_took_leaves_nothing_for_the_next_daemon() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let mut first = kept(&file, now, wall());
        first.record(imap(), wrong, &rejected(&imap()), now);
        first.record(imap(), wrong, &rejected(&imap()), now + FIRST_HOLD);
        first.save(now + FIRST_HOLD, wall() + FIRST_HOLD);
        assert!(file.exists(), "the refusal is in the file");
        first.accept(&smtp(), &wrong);
        first.save(now + FIRST_HOLD, wall() + FIRST_HOLD);
        assert!(!file.exists(), "a list with no row leaves no file");
        drop(first);

        let (later, later_wall) = (now + FIRST_HOLD + SECOND, wall() + FIRST_HOLD + SECOND);
        let mut second = kept(&file, later, later_wall);
        assert!(!second.holds(&imap(), later));
        assert!(second.refused(&imap(), &wrong, later, later_wall).is_none());
        assert_eq!(
            held_for(&mut second, &imap(), "wrong", later),
            FIRST_HOLD,
            "the count ended with the row"
        );
    }

    /// A password replaced drops its row from the file, whether the login
    /// first presents the new one to the daemon that recorded the refusal or
    /// to the one that starts after it.
    #[test]
    fn a_changed_password_drops_its_row_from_the_file() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let (wrong, new) = (fingerprint("wrong"), fingerprint("new"));
        let mut first = kept(&file, now, wall());
        first.record(imap(), wrong, &rejected(&imap()), now);
        first.save(now, wall());
        assert!(file.exists());
        assert!(first.refused(&imap(), &new, now, wall()).is_none());
        first.save(now, wall());
        assert!(!file.exists(), "replaced while the daemon ran");

        first.record(imap(), wrong, &rejected(&imap()), now);
        first.save(now, wall());
        drop(first);
        let (later, later_wall) = (now + SECOND, wall() + SECOND);
        let mut second = kept(&file, later, later_wall);
        assert!(second.holds(&imap(), later));
        assert!(
            second.refused(&imap(), &new, later, later_wall).is_none(),
            "the new password is asked at once"
        );
        assert!(!second.holds(&imap(), later));
        assert!(second.rows.is_empty());
        second.save(later, later_wall);
        assert!(!file.exists(), "replaced while no daemon ran");
    }

    /// The logins a row was attempted at are kept with it, so after a restart
    /// a password replaced at one login of a shared row leaves the row to
    /// the login that still presents it.
    #[test]
    fn a_row_two_logins_share_is_kept_for_the_one_that_still_presents_it() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let (wrong, new) = (fingerprint("wrong"), fingerprint("new"));
        let mut first = kept(&file, now, wall());
        first.record(imap(), wrong, &rejected(&imap()), now);
        assert!(first.refused(&smtp(), &wrong, now, wall()).is_some());
        first.save(now, wall());
        drop(first);

        let mut second = kept(&file, now, wall());
        assert!(second.holds(&smtp(), now));
        assert!(second.refused(&smtp(), &new, now, wall()).is_none());
        assert!(
            second.refused(&imap(), &wrong, now, wall()).is_some(),
            "the IMAP login still presents the refused password"
        );
        assert!(!second.holds(&smtp(), now));
    }

    /// The file tells the time a hold ends on the wall clock, which may be
    /// set back while no daemon runs: the next daemon then holds the
    /// password for the length of its step at most, never for the stretch
    /// the clock went back.
    #[test]
    fn a_wall_clock_set_back_holds_a_password_no_longer_than_its_step() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let day = 24 * 60 * MINUTE;
        let mut first = kept(&file, now, wall());
        first.record(imap(), fingerprint("wrong"), &rejected(&imap()), now);
        first.save(now, wall());
        drop(first);

        let mut second = kept(&file, now, wall() - day);
        assert_eq!(still_held(&mut second, &imap(), "wrong", now), FIRST_HOLD);
        // The file it writes tells the time on its own clock.
        let (at, at_wall) = (now + FIRST_HOLD, wall() - day + FIRST_HOLD);
        assert_eq!(held_for(&mut second, &imap(), "wrong", at), SECOND_HOLD);
        second.save(at, at_wall);
        drop(second);

        let mut third = kept(&file, at + MINUTE, at_wall + MINUTE);
        assert_eq!(
            still_held(&mut third, &imap(), "wrong", at + MINUTE),
            SECOND_HOLD - MINUTE
        );
    }

    /// A file that cannot be read or is no list starts the daemon with no
    /// holds, and the list works on: its next refusal replaces the file.
    #[test]
    fn a_holds_file_that_cannot_be_read_starts_with_no_holds() {
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let broken: [&[u8]; 6] = [
            b"",
            b"not a list",
            b"\x00\xff\xfe",
            br#"{"version": 99, "rows": []}"#,
            br#"{"version": 1, "rows": [{"identity": 3}]}"#,
            br#"["rows"]"#,
        ];
        for bytes in broken {
            let (_dir, file) = holds_file();
            std::fs::write(&file, bytes).unwrap();
            let mut list = kept(&file, now, wall());
            assert!(list.rows.is_empty(), "{bytes:?}");
            assert!(list.seen.is_empty(), "{bytes:?}");
            list.save(now, wall());
            assert!(!file.exists(), "a file that is no list is not left behind");

            list.record(imap(), wrong, &rejected(&imap()), now);
            list.save(now, wall());
            let mut next = kept(&file, now, wall());
            assert!(next.refused(&imap(), &wrong, now, wall()).is_some());
        }

        // A directory in the file's place can be neither read nor replaced:
        // the list holds in memory, as it did before it was kept.
        let (_dir, file) = holds_file();
        std::fs::create_dir(&file).unwrap();
        let mut list = kept(&file, now, wall());
        assert!(list.rows.is_empty());
        list.record(imap(), wrong, &rejected(&imap()), now);
        list.save(now, wall());
        assert!(list.refused(&imap(), &wrong, now, wall()).is_some());
        assert!(file.is_dir());
    }

    /// Each daemon keeps its list in its own data directory, which a profile
    /// has to itself (`mp_core::profile::root_under`), so the default
    /// profile's daemon and a profile's never read each other's holds; and
    /// in one file two users are two rows, as in memory.
    #[test]
    fn two_data_directories_and_two_users_keep_their_holds_apart() {
        let (_main_dir, main) = holds_file();
        let (_profile_dir, profile) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let bob = as_user(imap_of("work", "imap.work.test"), "bob@example.com");

        let mut list = kept(&main, now, wall());
        list.record(imap(), wrong, &rejected(&imap()), now);
        list.record(bob.clone(), wrong, &rejected(&bob), now);
        list.save(now, wall());
        drop(list);

        let mut other = kept(&profile, now, wall());
        assert!(other.rows.is_empty());
        assert!(other.refused(&imap(), &wrong, now, wall()).is_none());
        other.save(now, wall());
        assert!(!profile.exists());

        let mut list = kept(&main, now, wall());
        assert_eq!(list.rows.len(), 2);
        list.accept(&imap(), &wrong);
        list.save(now, wall());
        drop(list);
        let mut list = kept(&main, now, wall());
        assert!(list.refused(&imap(), &wrong, now, wall()).is_none());
        assert!(
            list.refused(&bob, &wrong, now, wall()).is_some(),
            "the other user's row is its own"
        );

        let _data_dir = crate::config::test_env::DataDirOverride::set("/var/tmp/mp-holds-of-a");
        assert_eq!(
            holds_path(),
            PathBuf::from("/var/tmp/mp-holds-of-a/login-holds.json")
        );
    }

    /// Nothing of a refused secret reaches the file: not the secret, not a
    /// hash of it anyone can compute from a guess, and the file is the
    /// user's alone.
    #[test]
    fn the_file_holds_no_secret_and_no_unkeyed_hash_of_one() {
        use base64::Engine;
        use sha2::Digest;

        let (_dir, file) = holds_file();
        let now = Instant::now();
        let password = "correct horse battery staple";
        let token = "0.AXoA-refresh-token-revoked-yesterday";
        let graph = Login::Graph("hines".into());
        let mut list = kept(&file, now, wall());
        list.record(imap(), fingerprint(password), &rejected(&imap()), now);
        list.record(graph.clone(), fingerprint(token), &rejected(&graph), now);
        list.save(now, wall());

        let bytes = std::fs::read(&file).unwrap();
        let text = String::from_utf8(bytes.clone()).expect("the file is text");
        for secret in [password, token] {
            assert!(!text.contains(secret), "{text}");
            for word in secret.split([' ', '-']).filter(|word| word.len() > 3) {
                assert!(!text.contains(word), "{word}: {text}");
            }
            let plain = sha2::Sha256::digest(secret.as_bytes());
            let hex: String = plain.iter().map(|byte| format!("{byte:02x}")).collect();
            let base64 = base64::engine::general_purpose::STANDARD.encode(plain);
            assert!(!text.to_ascii_lowercase().contains(&hex), "{text}");
            assert!(!text.contains(&base64), "{text}");
            assert!(!text.contains(base64.trim_end_matches('=')), "{text}");
            assert!(
                !bytes
                    .windows(plain.len())
                    .any(|run| run == plain.as_slice()),
                "{text}"
            );
        }
        assert!(text.contains("alpha@example.com"), "{text}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    /// What the user did about a hold before a restart holds after it: the
    /// hold stays ended, and the count stays, so a refusal right after is
    /// the next in the row.
    #[test]
    fn a_hold_the_user_ended_stays_ended_after_a_restart_and_keeps_its_count() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let mut first = kept(&file, now, wall());
        first.record(imap(), wrong, &rejected(&imap()), now);
        first.save(now, wall());
        first.release(&imap(), None, now + SECOND);
        first.save(now + SECOND, wall() + SECOND);
        drop(first);

        let (later, later_wall) = (now + 2 * SECOND, wall() + 2 * SECOND);
        let mut second = kept(&file, later, later_wall);
        assert!(second.refused(&imap(), &wrong, later, later_wall).is_none());
        assert_eq!(held_for(&mut second, &imap(), "wrong", later), SECOND_HOLD);
    }

    /// Every kind of login comes back from the file as the login it was: a
    /// Graph sign-in with its hour, an EWS and a CalDAV login with the
    /// password they name, and a step that was a login the server did not
    /// answer says so after the restart too.
    #[test]
    fn every_kind_of_login_and_an_unanswered_step_come_back_from_the_file() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let (wrong, token) = (fingerprint("wrong"), fingerprint("token"));
        let graph = Login::Graph("hines".into());
        let ews = ews_of("tum");
        let caldav = Login::Caldav(
            ServerLogin {
                account: "dav".into(),
                host: "dav.example.test".into(),
                port: 443,
                username: "carol".into(),
            },
            crate::config::PasswordSource::Smtp,
        );
        let mut first = kept(&file, now, wall());
        first.record(graph.clone(), token, &rejected(&graph), now);
        first.record(ews.clone(), wrong, &rejected(&ews), now);
        assert!(first.refused(&imap(), &wrong, now, wall()).is_some());
        let at = now + FIRST_HOLD;
        first.unanswered(&imap(), &wrong, None, at);
        // Another user's row, refused when the first hold of the others ends.
        first.record(caldav.clone(), wrong, &rejected(&caldav), at);
        first.save(at, wall() + FIRST_HOLD);
        drop(first);

        let (later, later_wall) = (at + SECOND, wall() + FIRST_HOLD + SECOND);
        let mut second = kept(&file, later, later_wall);
        for login in [&graph, &ews, &caldav, &imap()] {
            assert!(second.holds(login, later), "{login:?}");
        }
        assert!(!second.holds(&smtp(), later));
        assert_eq!(
            still_held(&mut second, &graph, "token", now),
            LONG_HOLD,
            "a sign-in is held its hour"
        );
        let held = second
            .refused(&ews, &wrong, later, later_wall)
            .expect("held at the second step");
        assert!(
            held.to_string().starts_with(
                "EWS login failed: no response: LOGIN failed. (the server refused this \
                 password earlier and has not answered a later login; it is asked again at "
            ),
            "{held}"
        );
        assert_eq!(
            still_held(&mut second, &imap(), "wrong", at),
            SECOND_HOLD,
            "the unanswered login was the second step"
        );
    }

    /// Two daemons run over one data directory for a moment, one stopping
    /// while the next starts. A save puts in what its own list changed and
    /// leaves the rest of the file, so neither drops the other's refusal,
    /// and a row one of them ended is not written back by the other, which
    /// still holds it.
    #[test]
    fn two_daemons_of_one_data_directory_keep_each_others_rows() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let bob = as_user(imap_of("work", "imap.work.test"), "bob@example.com");
        let mut stopping = kept(&file, now, wall());
        let mut starting = kept(&file, now, wall());
        stopping.record(imap(), wrong, &rejected(&imap()), now);
        stopping.save(now, wall());
        starting.record(bob.clone(), wrong, &rejected(&bob), now);
        starting.save(now, wall());
        drop((stopping, starting));

        let mut stopping = kept(&file, now, wall());
        let mut starting = kept(&file, now, wall());
        for list in [&mut stopping, &mut starting] {
            assert!(list.refused(&imap(), &wrong, now, wall()).is_some());
            assert!(list.refused(&bob, &wrong, now, wall()).is_some());
        }
        stopping.accept(&imap(), &wrong);
        stopping.save(now, wall());
        let (at, at_wall) = (now + FIRST_HOLD, wall() + FIRST_HOLD);
        starting.record(bob.clone(), wrong, &rejected(&bob), at);
        starting.save(at, at_wall);
        drop((stopping, starting));

        let mut next = kept(&file, at, at_wall);
        assert_eq!(next.rows.len(), 1, "the login the server took stays ended");
        assert!(next.refused(&imap(), &wrong, at, at_wall).is_none());
        assert_eq!(still_held(&mut next, &bob, "wrong", at), SECOND_HOLD);
    }

    /// Saves made at once, each by a list of its own over one file, leave a
    /// file that reads at every moment and holds the last row of each.
    #[test]
    fn saves_at_once_neither_break_the_file_nor_drop_a_row() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let users: Vec<Login> = (0..4)
            .map(|n| as_user(imap(), &format!("user{n}@example.com")))
            .collect();
        std::thread::scope(|scope| {
            for user in &users {
                let file = &file;
                scope.spawn(move || {
                    let mut list = kept(file, now, wall());
                    // Each save waits for the others however long they take
                    // on a loaded machine (PERSO-406): a save that gives up
                    // is the next test's.
                    list.keeping.as_mut().unwrap().lock_wait = Duration::MAX;
                    for _ in 0..5 {
                        list.record(user.clone(), wrong, &rejected(user), now);
                        list.save(now, wall());
                        holds_file::read(file, &key().bytes).expect("the file reads");
                        list.accept(user, &wrong);
                        list.save(now, wall());
                    }
                    list.record(user.clone(), wrong, &rejected(user), now);
                    list.save(now, wall());
                    let failed = &list.keeping.as_ref().unwrap().failed;
                    assert!(failed.is_none(), "{user:?}: {failed:?}");
                });
            }
        });
        let mut next = kept(&file, now, wall());
        assert_eq!(next.rows.len(), users.len());
        for user in &users {
            assert!(
                next.refused(user, &wrong, now, wall()).is_some(),
                "{user:?}"
            );
        }
    }

    /// A save that finds another daemon's save holding the file's lock for
    /// longer than it waits gives up and leaves the file as it is; the save
    /// [`SAVE_RETRY`] later, once the lock is free, writes the row.
    #[test]
    fn a_save_kept_waiting_by_another_gives_up_until_the_retry() {
        use std::os::unix::io::AsRawFd;

        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let mut list = kept(&file, now, wall());
        list.keeping.as_mut().unwrap().lock_wait = Duration::ZERO;
        let other = std::fs::File::create(holds_file::lock_path(&file)).unwrap();
        // SAFETY: `flock` takes a valid open file descriptor, owned by
        // `other`, which outlives the call; the lock ends when it is dropped.
        assert_eq!(
            unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX) },
            0,
            "the other daemon's save takes the lock"
        );

        list.record(imap(), wrong, &rejected(&imap()), now);
        list.save(now, wall());
        let failed = &list.keeping.as_ref().unwrap().failed;
        assert!(
            failed
                .as_ref()
                .is_some_and(|(why, _)| why.contains("held by another daemon's save")),
            "{failed:?}"
        );
        assert!(!file.exists(), "the save that gave up wrote nothing");

        drop(other);
        let (later, later_wall) = (now + SAVE_RETRY, wall() + SAVE_RETRY);
        list.save(later, later_wall);
        let failed = &list.keeping.as_ref().unwrap().failed;
        assert!(failed.is_none(), "{failed:?}");
        let mut next = kept(&file, later, later_wall);
        assert!(next.refused(&imap(), &wrong, later, later_wall).is_some());
    }

    /// A row written again after its hold ended is kept at the time the
    /// hold ended, not at the time of the write, so a wall clock set back
    /// after that does not start the hold again. A hold that ended with no
    /// write of its row after it is not covered here: the file keeps the
    /// end it had, and a clock set back to before it holds again for what
    /// is then left, a step at most.
    #[test]
    fn a_row_written_again_after_its_hold_ended_is_not_held_again_by_a_clock_set_back() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let mut first = kept(&file, now, wall());
        first.record(imap(), wrong, &rejected(&imap()), now);
        first.save(now, wall());
        // The SMTP login presents the password a minute after the hold
        // ended, which writes the row again.
        let (at, at_wall) = (now + FIRST_HOLD + MINUTE, wall() + FIRST_HOLD + MINUTE);
        assert!(first.refused(&smtp(), &wrong, at, at_wall).is_none());
        first.save(at, at_wall);
        drop(first);

        let back = at_wall - 30 * SECOND;
        let mut second = kept(&file, at, back);
        assert!(second.refused(&imap(), &wrong, at, back).is_none());
        assert_eq!(held_for(&mut second, &imap(), "wrong", at), SECOND_HOLD);
    }

    /// A row nothing stepped, took or replaced for [`FORGOTTEN_AFTER`] past
    /// its hold is of a login no daemon attempts any more, and the daemon
    /// that starts then drops it from the file; until then it keeps its
    /// count.
    #[test]
    fn a_row_no_daemon_touched_for_a_month_is_forgotten() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let mut first = kept(&file, now, wall());
        first.record(imap(), wrong, &rejected(&imap()), now);
        first.save(now, wall());
        drop(first);

        let ended = wall() + FIRST_HOLD;
        let mut within = kept(&file, now, ended + FORGOTTEN_AFTER);
        assert_eq!(within.rows.len(), 1);
        assert_eq!(held_for(&mut within, &imap(), "wrong", now), SECOND_HOLD);
        drop(within);

        let late = ended + FORGOTTEN_AFTER + SECOND;
        let mut after = kept(&file, now, late);
        assert!(after.rows.is_empty());
        assert!(after.seen.is_empty());
        after.save(now, late);
        assert!(!file.exists());
        assert_eq!(held_for(&mut after, &imap(), "wrong", now), FIRST_HOLD);
    }

    /// The hashes of a file are keyed by the key the secrets backend held
    /// when it was written, so a data directory copied to another machine,
    /// or one whose backend lost the key, holds nothing: no row could ever
    /// match a password, and the first save replaces the file.
    #[test]
    fn a_file_written_under_another_key_holds_nothing_here() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let theirs = [7u8; 32];
        let key = RowKey::of(&imap(), &keyed(&theirs, "wrong"));
        let update = holds_file::Update {
            replace: true,
            list: vec![holds_file::Kept {
                key: key.clone(),
                in_a_row: 3,
                until: wall() + LONG_HOLD,
                refused_at: RejectedLogin::Imap,
                answer: "no response: LOGIN failed.".into(),
                unanswered: false,
                logins: vec![imap()],
            }],
            changed: &HashSet::from([key]),
            lock_wait: holds_file::LOCK_WAIT,
        };
        holds_file::update(&file, &theirs, update).unwrap();
        assert_eq!(holds_file::read(&file, &theirs).unwrap().len(), 1);

        let mut list = kept(&file, now, wall());
        assert!(list.rows.is_empty());
        assert!(!list.holds(&imap(), now));
        list.save(now, wall());
        assert!(!file.exists());
    }

    /// A save that failed is tried again [`SAVE_RETRY`] later and not at
    /// every dial in between, and what the list changed meanwhile is in the
    /// file then.
    #[test]
    fn a_save_that_failed_is_tried_again_later() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        std::fs::create_dir(&file).unwrap();
        let mut list = kept(&file, now, wall());
        list.record(imap(), wrong, &rejected(&imap()), now);
        list.save(now, wall());
        std::fs::remove_dir(&file).unwrap();
        list.save(now + SECOND, wall() + SECOND);
        assert!(!file.exists(), "not at the next dial");
        list.save(now + SAVE_RETRY, wall() + SAVE_RETRY);
        drop(list);

        let mut next = kept(&file, now + SAVE_RETRY, wall() + SAVE_RETRY);
        assert_eq!(
            still_held(&mut next, &imap(), "wrong", now + SAVE_RETRY),
            FIRST_HOLD - SAVE_RETRY
        );
    }

    /// A hold cut to the length of its step at a start is told to the file
    /// at that start, so the daemons that start after it go on from what is
    /// left of that one step: a profile daemon, which starts with a command
    /// and stops a minute after it without a dial, would otherwise find the
    /// far end in the file at every start and hold a whole step from each.
    #[test]
    fn a_hold_cut_to_its_step_is_not_started_again_by_the_next_start() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let day = 24 * 60 * MINUTE;
        let mut first = kept(&file, now, wall());
        first.record(imap(), wrong, &rejected(&imap()), now);
        first.save(now, wall());
        drop(first);

        // The wall clock is set back a day. The daemon that starts then
        // dials nothing and stops; `keep` saves as it lets go of the list.
        let back = wall() - day;
        let mut second = kept(&file, now, back);
        second.save(now, back);
        drop(second);

        let (later, later_wall) = (now + MINUTE, back + MINUTE);
        let mut third = kept(&file, later, later_wall);
        assert_eq!(
            still_held(&mut third, &imap(), "wrong", later),
            FIRST_HOLD - MINUTE,
            "the step that started at the first start after the clock went back"
        );
        third.save(later, later_wall);
        drop(third);

        let (after, after_wall) = (now + FIRST_HOLD, back + FIRST_HOLD);
        let mut fourth = kept(&file, after, after_wall);
        assert!(
            fourth.refused(&imap(), &wrong, after, after_wall).is_none(),
            "one step after the clock went back, the server is asked"
        );
        assert_eq!(held_for(&mut fourth, &imap(), "wrong", after), SECOND_HOLD);
    }

    /// Two daemons of one data directory both hold a row, and the server
    /// takes its password from one of them, which ends the row in the file.
    /// What the other then learns about the row without a refusal of its
    /// own (another of its logins presents the password, the user acts on
    /// the hold) is told only to a row the file still has, so the password
    /// the server took is not held by the daemon that starts next.
    #[test]
    fn a_row_one_daemon_ended_is_not_written_back_by_the_other() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let mut first = kept(&file, now, wall());
        first.record(imap(), wrong, &rejected(&imap()), now);
        first.save(now, wall());
        drop(first);

        let mut stopping = kept(&file, now, wall());
        let mut starting = kept(&file, now, wall());
        starting.accept(&imap(), &wrong);
        starting.save(now, wall());
        assert!(!file.exists(), "the server took the password");

        let (at, at_wall) = (now + 3 * SECOND, wall() + 3 * SECOND);
        assert!(
            stopping.refused(&smtp(), &wrong, at, at_wall).is_some(),
            "the other daemon holds on in memory"
        );
        stopping.save(at, at_wall);
        assert!(
            !file.exists(),
            "another login of the row writes nothing back"
        );
        stopping.release(&imap(), None, at);
        stopping.save(at, at_wall);
        assert!(!file.exists(), "nor does the user acting on its hold");
        drop((stopping, starting));

        let mut next = kept(&file, at, at_wall);
        assert!(next.rows.is_empty());
        assert!(next.refused(&imap(), &wrong, at, at_wall).is_none());
        assert_eq!(
            held_for(&mut next, &imap(), "wrong", at),
            FIRST_HOLD,
            "the count ended with the row"
        );
    }

    /// A row the other daemon stepped keeps that step when this one tells
    /// the file which logins present its password, and the logins reach the
    /// row all the same.
    #[test]
    fn a_row_the_other_daemon_stepped_keeps_its_step_and_takes_the_logins() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let mut first = kept(&file, now, wall());
        first.record(imap(), wrong, &rejected(&imap()), now);
        first.save(now, wall());
        drop(first);

        let mut stopping = kept(&file, now, wall());
        let mut starting = kept(&file, now, wall());
        let (at, at_wall) = (now + FIRST_HOLD, wall() + FIRST_HOLD);
        starting.record(imap(), wrong, &rejected(&imap()), at);
        starting.save(at, at_wall);
        assert!(
            stopping.refused(&smtp(), &wrong, at, at_wall).is_none(),
            "its own hold of the first step ended"
        );
        stopping.save(at, at_wall);
        drop((stopping, starting));

        let mut next = kept(&file, at, at_wall);
        assert!(
            next.holds(&smtp(), at),
            "the SMTP login is one of the row's"
        );
        assert_eq!(
            still_held(&mut next, &imap(), "wrong", at),
            SECOND_HOLD,
            "the second step is the other daemon's, and stays"
        );
    }

    /// A secrets backend held in memory, which a test can stop taking a
    /// write or answering a read.
    #[derive(Clone, Default)]
    struct FakeSecrets(std::sync::Arc<FakeSecretsState>);

    #[derive(Default)]
    struct FakeSecretsState {
        entries: Mutex<HashMap<String, String>>,
        takes_no_write: AtomicBool,
        answers_no_read: AtomicBool,
    }

    impl FakeSecrets {
        fn entries(&self) -> HashMap<String, String> {
            self.0.entries.lock().unwrap().clone()
        }
    }

    impl SecretsBackend for FakeSecrets {
        fn get(&self, key: &str) -> anyhow::Result<String> {
            if self.0.answers_no_read.load(Ordering::Relaxed) {
                anyhow::bail!("the keyring is locked");
            }
            self.entries().get(key).cloned().ok_or_else(|| {
                anyhow::Error::new(crate::secrets::MissingSecret::new(
                    key,
                    crate::secrets::SecretsBackendKind::Keyring,
                ))
            })
        }

        fn set(&self, key: &str, value: &str) -> anyhow::Result<()> {
            if self.0.takes_no_write.load(Ordering::Relaxed) {
                anyhow::bail!("the keyring takes no entry");
            }
            let mut entries = self.0.entries.lock().unwrap();
            entries.insert(key.to_string(), value.to_string());
            Ok(())
        }

        fn delete(&self, key: &str) -> anyhow::Result<()> {
            self.0.entries.lock().unwrap().remove(key);
            Ok(())
        }
    }

    /// The key is 32 random bytes of the secrets backend and of nothing
    /// else: two backends on one machine, under one user, give one secret
    /// two hashes, so the machine's ID, the user and the file together test
    /// no guess. A backend keeps the key it was given first, replaces what
    /// is no key, and one that cannot be read leaves the list in memory.
    #[test]
    fn the_key_is_random_and_of_the_secrets_backend_alone() {
        let (one, two) = (FakeSecrets::default(), FakeSecrets::default());
        let (first, second) = (Key::kept_in(&one), Key::kept_in(&two));
        assert!(matches!(first.origin, KeyOrigin::New));
        assert_ne!(first.bytes, second.bytes);
        assert_ne!(keyed(&first.bytes, "wrong"), keyed(&second.bytes, "wrong"));
        assert!(
            one.entries().is_empty(),
            "a key is stored with its first row"
        );

        store_key(&one, &first.bytes).unwrap();
        let entries = one.entries();
        assert_eq!(entries.keys().collect::<Vec<_>>(), [KEY_SECRET]);
        assert_eq!(BASE64.decode(&entries[KEY_SECRET]).unwrap(), first.bytes);
        let again = Key::kept_in(&one);
        assert!(matches!(again.origin, KeyOrigin::Stored));
        assert_eq!(again.bytes, first.bytes);
        store_key(&one, &first.bytes).expect("the key it holds, again");
        let other = store_key(&one, &second.bytes).expect_err("another daemon's key stays");
        assert!(other.to_string().contains("another key"), "{other}");
        assert_eq!(stored_key(&one).unwrap(), Some(first.bytes));

        one.set(KEY_SECRET, "not a key").unwrap();
        assert!(matches!(Key::kept_in(&one).origin, KeyOrigin::New));
        store_key(&one, &second.bytes).expect("what is no key is replaced");
        assert_eq!(stored_key(&one).unwrap(), Some(second.bytes));

        one.0.answers_no_read.store(true, Ordering::Relaxed);
        let alone = Key::kept_in(&one);
        assert!(
            matches!(&alone.origin, KeyOrigin::Unkept(why) if why.contains("locked")),
            "a backend that cannot be read leaves the list in memory"
        );
        assert_ne!(alone.bytes, second.bytes);
        assert!(store_key(&one, &alone.bytes).is_err());
    }

    /// The encrypted file holds the key beside the passwords, under a name
    /// no account's password has, and answers a missing key as missing, so
    /// the first start makes one and writes no file for it.
    #[test]
    fn the_encrypted_secrets_file_holds_the_key_beside_the_passwords() {
        use crate::secrets::EncryptedFileBackend;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secrets.enc");
        let open = || EncryptedFileBackend::open_with_ikm_for_test(path.clone(), b"ikm").unwrap();
        let secrets = open();
        let key = Key::kept_in(&secrets);
        assert!(matches!(key.origin, KeyOrigin::New));
        assert!(!path.exists(), "a key that keeps no row yet writes no file");

        secrets.set("imap-password-tum", "hunter2").unwrap();
        store_key(&secrets, &key.bytes).unwrap();
        let reopened = open();
        let stored = Key::kept_in(&reopened);
        assert!(matches!(stored.origin, KeyOrigin::Stored));
        assert_eq!(stored.bytes, key.bytes);
        assert_eq!(reopened.get("imap-password-tum").unwrap(), "hunter2");
        assert!(crate::secrets::is_missing(
            &reopened.get("imap-password-login-gate-key").unwrap_err()
        ));
    }

    /// The key reaches the secrets backend with the first row kept under it
    /// and not before: a daemon that meets no refusal stores nothing, and a
    /// row is not written under a key no later daemon could read. While the
    /// backend takes no key, or holds another daemon's, the list holds in
    /// memory and the save is tried again.
    #[test]
    fn the_first_kept_row_puts_the_key_into_the_secrets_backend() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let secrets = FakeSecrets::default();
        let mut list = kept(&file, now, wall());
        list.keeping.as_mut().unwrap().secrets = Some(Box::new(secrets.clone()));
        list.save(now, wall());
        assert!(secrets.entries().is_empty(), "no row, no key");

        secrets.0.takes_no_write.store(true, Ordering::Relaxed);
        list.record(imap(), wrong, &rejected(&imap()), now);
        list.save(now, wall());
        assert!(!file.exists(), "no row under a key that is stored nowhere");
        assert!(list.refused(&imap(), &wrong, now, wall()).is_some());

        secrets.0.takes_no_write.store(false, Ordering::Relaxed);
        let (later, later_wall) = (now + SAVE_RETRY, wall() + SAVE_RETRY);
        list.save(later, later_wall);
        assert_eq!(stored_key(&secrets).unwrap(), Some(key().bytes));
        assert!(list.keeping.as_ref().unwrap().secrets.is_none());
        drop(list);
        let mut next = kept(&file, later, later_wall);
        assert!(next.refused(&imap(), &wrong, later, later_wall).is_some());
        drop(next);

        // Another daemon stored its key first: this one's rows stay out of
        // the file, and the key stays the other's.
        let (_dir, file) = holds_file();
        let theirs = FakeSecrets::default();
        store_key(&theirs, &[7u8; 32]).unwrap();
        let mut list = kept(&file, now, wall());
        list.keeping.as_mut().unwrap().secrets = Some(Box::new(theirs.clone()));
        list.record(imap(), wrong, &rejected(&imap()), now);
        list.save(now, wall());
        assert!(!file.exists());
        assert_eq!(stored_key(&theirs).unwrap(), Some([7u8; 32]));
        assert!(list.refused(&imap(), &wrong, now, wall()).is_some());
    }

    /// A file that stopped being a list while the daemon ran is replaced by
    /// the whole list at the next save, the rows that save was not about
    /// included.
    #[test]
    fn a_file_that_stopped_being_a_list_is_replaced_by_the_whole_list() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let bob = as_user(imap_of("work", "imap.work.test"), "bob@example.com");
        let mut list = kept(&file, now, wall());
        list.record(imap(), wrong, &rejected(&imap()), now);
        list.record(bob.clone(), wrong, &rejected(&bob), now);
        list.save(now, wall());

        std::fs::write(&file, b"not a list").unwrap();
        let (at, at_wall) = (now + FIRST_HOLD, wall() + FIRST_HOLD);
        list.record(bob.clone(), wrong, &rejected(&bob), at);
        list.save(at, at_wall);
        drop(list);

        let mut next = kept(&file, at, at_wall);
        assert_eq!(next.rows.len(), 2, "the row the save was not about is kept");
        assert_eq!(still_held(&mut next, &bob, "wrong", at), SECOND_HOLD);
        assert_eq!(
            held_for(&mut next, &imap(), "wrong", at),
            SECOND_HOLD,
            "and keeps its count"
        );
    }

    /// A secrets backend emptied under the running daemon (`mp config
    /// reset-secrets`) takes the key with it while the daemon still hashes
    /// under it. The list stays as it is: with a row, the key is back in
    /// the backend by the save that follows, so the daemon that starts next
    /// reads the file; with none, nothing is put back until a row is kept.
    #[test]
    fn a_reset_of_the_secrets_puts_the_key_back_for_the_rows_the_list_holds() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let secrets = FakeSecrets::default();
        let mut list = kept(&file, now, wall());
        list.keeping.as_mut().unwrap().secrets = Some(Box::new(secrets.clone()));
        assert_eq!(held_for(&mut list, &imap(), "wrong", now), FIRST_HOLD);
        list.save(now, wall());
        assert_eq!(stored_key(&secrets).unwrap(), Some(key().bytes));

        secrets.delete(KEY_SECRET).unwrap();
        let (at, at_wall) = (now + FIRST_HOLD, wall() + FIRST_HOLD);
        list.record(imap(), wrong, &rejected(&imap()), at);
        list.save(at, at_wall);
        assert!(
            secrets.entries().is_empty(),
            "a list that is told nothing takes the key for stored"
        );

        list.rearm(Box::new(secrets.clone()));
        list.save(at, at_wall);
        assert_eq!(stored_key(&secrets).unwrap(), Some(key().bytes));
        assert!(list.keeping.as_ref().unwrap().secrets.is_none());
        drop(list);
        let mut next = kept(&file, at, at_wall);
        assert_eq!(
            still_held(&mut next, &imap(), "wrong", at),
            SECOND_HOLD,
            "the row is as it was before the reset"
        );
        next.accept(&imap(), &wrong);
        next.save(at, at_wall);

        // With no row there is nothing to read, and nothing is put back
        // until a refusal is kept.
        secrets.delete(KEY_SECRET).unwrap();
        next.rearm(Box::new(secrets.clone()));
        next.save(at, at_wall);
        assert!(secrets.entries().is_empty(), "no row, no key");
        next.record(imap(), wrong, &rejected(&imap()), at);
        next.save(at, at_wall);
        assert_eq!(stored_key(&secrets).unwrap(), Some(key().bytes));
        assert!(file.exists());

        // A list held in memory only is told nothing.
        let mut alone = Refusals::default();
        alone.rearm(Box::new(secrets.clone()));
        assert!(alone.keeping.is_none());
    }

    /// A login may ask the gate before any secrets backend can be asked (a
    /// Graph account's first tick in a daemon whose secrets file does not
    /// decrypt), which fixes a key of the process's own. A backend that
    /// holds no key when the list is kept takes that one, as it takes a key
    /// made at the start; one that holds another cannot, and the list stays
    /// in memory; one that cannot be read is asked again at the next call.
    #[test]
    fn a_key_made_before_the_list_was_kept_is_taken_by_a_backend_that_holds_none() {
        assert!(matches!(key().origin, KeyOrigin::Early));
        let secrets = FakeSecrets::default();
        let early = Key {
            bytes: [3u8; 32],
            origin: KeyOrigin::Early,
        };
        assert_eq!(early.home(&secrets), Ok(true), "stored with the first row");
        assert!(secrets.entries().is_empty());

        secrets.0.answers_no_read.store(true, Ordering::Relaxed);
        let locked = early
            .home(&secrets)
            .expect_err("a backend that cannot be read");
        assert!(locked.contains("locked"), "{locked}");
        secrets.0.answers_no_read.store(false, Ordering::Relaxed);
        assert_eq!(
            early.home(&secrets),
            Ok(true),
            "asked again at the next call"
        );

        store_key(&secrets, &early.bytes).unwrap();
        assert_eq!(early.home(&secrets), Ok(false), "the backend holds it now");

        store_key(&secrets, &early.bytes).unwrap();
        let theirs = FakeSecrets::default();
        store_key(&theirs, &[7u8; 32]).unwrap();
        let other = early.home(&theirs).expect_err("another daemon's key stays");
        assert!(other.contains("another key"), "{other}");
        assert_eq!(stored_key(&theirs).unwrap(), Some([7u8; 32]));

        // The keys of a start ask nothing of the backend.
        theirs.0.answers_no_read.store(true, Ordering::Relaxed);
        let of = |origin| Key {
            bytes: [3u8; 32],
            origin,
        };
        assert_eq!(of(KeyOrigin::Stored).home(&theirs), Ok(false));
        assert_eq!(of(KeyOrigin::New).home(&theirs), Ok(true));
        assert_eq!(
            of(KeyOrigin::Unkept("the keyring is locked".into())).home(&theirs),
            Err("the keyring is locked".into())
        );
    }

    /// A list kept only after it recorded a refusal (its secrets backend
    /// opened late) tells the file the rows it holds, over no file and over
    /// one written under a key nobody holds, and what a login was attempted
    /// with since the start stands over what a file tells of that login.
    #[test]
    fn the_rows_of_a_list_kept_late_reach_the_file() {
        let now = Instant::now();
        let (wrong, new) = (fingerprint("wrong"), fingerprint("new"));
        let bob = as_user(imap_of("work", "imap.work.test"), "bob@example.com");

        let (_dir, file) = holds_file();
        let mut list = Refusals::default();
        list.record(imap(), wrong, &rejected(&imap()), now);
        list.save(now, wall());
        assert!(!file.exists(), "a list in memory writes nothing");
        list.keep_at(file.clone(), now, wall());
        list.save(now, wall());
        drop(list);
        let mut next = kept(&file, now, wall());
        assert_eq!(still_held(&mut next, &imap(), "wrong", now), FIRST_HOLD);
        drop(next);

        // A file under a key nobody holds is replaced by the list.
        let (_dir, file) = holds_file();
        let theirs = [7u8; 32];
        let key = RowKey::of(&bob, &keyed(&theirs, "wrong"));
        let update = holds_file::Update {
            replace: true,
            list: vec![holds_file::Kept {
                key: key.clone(),
                in_a_row: 3,
                until: wall() + LONG_HOLD,
                refused_at: RejectedLogin::Imap,
                answer: "no response: LOGIN failed.".into(),
                unanswered: false,
                logins: vec![bob.clone()],
            }],
            changed: &HashSet::from([key]),
            lock_wait: holds_file::LOCK_WAIT,
        };
        holds_file::update(&file, &theirs, update).unwrap();
        let mut list = Refusals::default();
        list.record(imap(), wrong, &rejected(&imap()), now);
        list.keep_at(file.clone(), now, wall());
        list.save(now, wall());
        drop(list);
        let mut next = kept(&file, now, wall());
        assert_eq!(next.rows.len(), 1);
        assert!(next.refused(&imap(), &wrong, now, wall()).is_some());
        drop(next);

        // The file's row of a login this process has since attempted with
        // another password is a replaced password's, and ends.
        let mut late = Refusals::default();
        assert!(late.refused(&imap(), &new, now, wall()).is_none());
        late.record(bob.clone(), wrong, &rejected(&bob), now);
        late.keep_at(file.clone(), now, wall());
        assert_eq!(late.seen.get(&imap()), Some(&new));
        late.save(now, wall());
        drop(late);
        let mut next = kept(&file, now, wall());
        assert_eq!(next.rows.len(), 1);
        assert!(next.refused(&imap(), &wrong, now, wall()).is_none());
        assert!(next.refused(&bob, &wrong, now, wall()).is_some());
    }

    /// A save that failed is tried again [`SAVE_RETRY`] later, but a reset
    /// of the secrets does not wait for that: its own save puts the key
    /// back and tells the file at once, since the daemon may stop within
    /// the half minute and the next one would find a list nobody can read.
    #[test]
    fn a_reset_of_the_secrets_does_not_wait_for_the_retry_of_a_save_that_failed() {
        let (_dir, file) = holds_file();
        let now = Instant::now();
        let wrong = fingerprint("wrong");
        let secrets = FakeSecrets::default();
        let mut list = kept(&file, now, wall());
        list.keeping.as_mut().unwrap().secrets = Some(Box::new(secrets.clone()));
        secrets.0.takes_no_write.store(true, Ordering::Relaxed);
        list.record(imap(), wrong, &rejected(&imap()), now);
        list.save(now, wall());
        assert!(list.keeping.as_ref().unwrap().failed.is_some());
        assert!(!file.exists());

        secrets.0.takes_no_write.store(false, Ordering::Relaxed);
        let (at, at_wall) = (now + SECOND, wall() + SECOND);
        list.save(at, at_wall);
        assert!(!file.exists(), "a save of its own waits for the retry");

        list.rearm(Box::new(secrets.clone()));
        list.save(at, at_wall);
        assert_eq!(stored_key(&secrets).unwrap(), Some(key().bytes));
        drop(list);
        let mut next = kept(&file, at, at_wall);
        assert_eq!(
            still_held(&mut next, &imap(), "wrong", at),
            FIRST_HOLD - SECOND
        );
    }

    /// What a list says it took up from its file is what the file held and
    /// the list holds now: not the rows the list recorded itself before it
    /// was kept, over no file at all, and not a file's row no login
    /// presents any more.
    #[test]
    fn a_list_takes_up_from_its_file_only_the_rows_the_file_held() {
        let now = Instant::now();
        let (wrong, new) = (fingerprint("wrong"), fingerprint("new"));
        let bob = as_user(imap_of("work", "imap.work.test"), "bob@example.com");

        let (_dir, file) = holds_file();
        let mut late = Refusals::default();
        late.record(imap(), wrong, &rejected(&imap()), now);
        assert_eq!(
            late.keep_at(file.clone(), now, wall()),
            0,
            "no file, and one row of its own"
        );
        late.record(bob.clone(), wrong, &rejected(&bob), now);
        late.save(now, wall());
        drop(late);

        let mut next = Refusals::default();
        assert_eq!(
            next.keep_at(file.clone(), now, wall()),
            2,
            "an ordinary start"
        );
        drop(next);

        // One row of its own, one it adds its count to, and none for the
        // file's row of a login it has since attempted with another secret.
        let carol = as_user(imap_of("home", "imap.home.test"), "carol@example.com");
        let mut late = Refusals::default();
        late.record(carol.clone(), wrong, &rejected(&carol), now);
        late.record(imap(), wrong, &rejected(&imap()), now);
        assert!(late.refused(&bob, &new, now, wall()).is_none());
        assert_eq!(late.keep_at(file, now, wall()), 1);
        assert_eq!(late.rows.len(), 2);
    }

    /// The list of a unit test's process is never kept. That list is the
    /// one of every test in the process, and a test that swaps a
    /// configuration or resets the secrets in process reaches [`keep`] and
    /// [`secrets_reset`] on a blocking thread, where no path a test set for
    /// its own thread holds: the data directory there is the user's own, and
    /// so is the secrets file of a backend opened there. The rows of the
    /// tests went into the user's `login-holds.json`, and the key into the
    /// user's secrets, before these two did nothing in a test (PERSO-309).
    #[test]
    fn the_list_of_a_test_process_is_never_kept() {
        let home = tempfile::tempdir().unwrap();
        let _config = crate::config::test_env::ConfigDirOverride::new(home.path());
        let _data = crate::config::test_env::TestDataDir::new();
        // A backend open for the process, as a test that swaps a
        // configuration leaves one.
        if crate::secrets::init(crate::secrets::SecretsBackendKind::EncryptedFile).is_err() {
            // No machine ID to open one with: nothing can be kept.
            return;
        }
        // As the daemon calls them, off this thread.
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                crate::daemon::config::login_gate_task(keep).await;
                crate::daemon::config::login_gate_task(secrets_reset).await;
            });
        let kept_at = refusals().keeping.as_ref().map(|k| k.path.clone());
        assert_eq!(kept_at, None, "the list of the test process is kept");
    }
}
