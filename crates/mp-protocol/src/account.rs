//! The result of `account.credentials`: whether each account's secrets are
//! there, never what they are.
//!
//! `config.get` reports `<redacted>` for every password whether one is stored
//! or not, by contract: a redacted read may not go and look a secret up. This
//! is the separate question a settings screen asks, answered by the process
//! that owns the secrets backend and the token caches, with booleans and a
//! token verdict only. No value, length, prefix or key name travels.

use serde::{Deserialize, Serialize};

/// What the OAuth2 token cache of a `graph` account holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TokenState {
    /// A cached token that has not expired.
    Valid,
    /// A cached token past its expiry; the next use refreshes it or asks for
    /// a new sign-in.
    Expired,
    /// A cache file that is there and does not decrypt or parse.
    Invalid,
    /// No cache file: the account was never signed in on this machine.
    NotCached,
}

/// One account's secrets, as presence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AccountCredential {
    /// The configured account name.
    pub account: String,
    /// `password` or `graph`, the account's `auth_method`; `oauth2` for an
    /// account that still names the retired mode, which reports no secret.
    pub auth_method: String,
    /// Whether `smtp-password-<account>` is stored; `null` for any account
    /// but a password one.
    pub smtp_password: Option<bool>,
    /// Whether `imap-password-<account>` is stored, the IMAP key alone: an
    /// account without one falls back to the SMTP password, which a client
    /// says itself from the two booleans. `null` for any account but a
    /// password one.
    pub imap_password: Option<bool>,
    /// Whether the IMAP and the SMTP login use one password (PERSO-297): no
    /// IMAP password is stored, so the IMAP login falls back to the SMTP one,
    /// no SMTP one is, or the two are equal. A client names the kind-less
    /// `mp config set-password -A <name>`, which stores one password as both,
    /// when it is true, and the kind of the password otherwise. Compared in
    /// the daemon, so no value travels. `null` for any account but a password
    /// one, and when absent, so an older daemon's answer still parses.
    #[serde(default)]
    pub shared_password: Option<bool>,
    /// The token cache's verdict for a `graph` account, `null` for any
    /// other.
    pub token: Option<TokenState>,
    /// The scopes the account's server calendar needs and its sign-in was
    /// not granted, by short name (`Calendars.ReadWrite`): a token from
    /// before the calendar joined the sign-in, which a new sign-in fixes.
    /// Empty for every account whose calendar is not Graph's, and for one
    /// with no readable token, whose `token` already says it needs a sign-in.
    #[serde(default)]
    pub missing_scopes: Vec<String>,
    /// The account's logins the server refused whose hold still runs, which
    /// the daemon is not making again until the hold ends (2 minutes after a
    /// password's first refusal in a row, 10 after its second, an hour after
    /// any later one or a Graph sign-in's, the logins presenting one user
    /// name and password counted together) or the user acts (PERSO-296): sets
    /// the password, signs in again, or starts a sync or a send. In the order
    /// of [`RejectedLogin`], empty when none was refused, and when absent, so
    /// an older daemon's answer still parses.
    #[serde(default)]
    pub rejected_logins: Vec<RejectedLogin>,
}

/// A login of an account that the server refused (PERSO-296), named by what
/// the user does about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum RejectedLogin {
    /// The IMAP password of a password account: no mail moves until a
    /// password the server takes is set (`mp config set-password imap`).
    Imap,
    /// The SMTP password of a password account: queued messages wait in the
    /// outbox until a password the server takes is set
    /// (`mp config set-password smtp`).
    Smtp,
    /// The sign-in of a Graph account, whose refresh token Microsoft no
    /// longer takes (revoked or expired): nothing reaches the mailbox until
    /// the user signs in again (`mp config oauth2-login`).
    Graph,
    /// The Exchange Web Services login of an account whose calendar is EWS
    /// (PERSO-256), made with the IMAP or SMTP password its `[accounts.ews]`
    /// names: the calendar does not sync until a password the server takes
    /// is set.
    Ews,
    /// The CalDAV login of an account whose calendar is CalDAV (PERSO-257),
    /// made with the IMAP or SMTP password its `[accounts.caldav]` names:
    /// the calendar does not sync until a password the server takes is set.
    Caldav,
}

/// The `result` of `account.credentials`: every configured account in the
/// file's order, or the one the call named.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AccountCredentials {
    /// One entry per account.
    pub accounts: Vec<AccountCredential>,
}
