//! The Settings view's reads and writes of the daemon's configuration
//! (ACC-01, ACC-02, ACC-05, ACC-06, #0131): `config.get`, `config.reload`,
//! `config.set_password`, the account wizard's `config.probe`, `config.init`
//! and `config.add_account`, and the device-code sign-in `config.oauth2_login`.
//!
//! There is no per-key writer (a tenth `config.*` method is pinned shut):
//! settings are edited in `config.toml` through the editor, then reloaded.
//! `config.get` is decoded leniently into [`EffectiveConfig`], which keeps
//! the handful of keys the view shows and defaults every one a daemon left
//! out, so a daemon that grows or drops a key never breaks the view.
//!
//! A reload the daemon refuses answers `-32007` after it published
//! `config.invalid` with the file, the line and the reason; the command
//! passes the refusal on as a protocol error carrying the daemon's own
//! sentence, and the event carries the line.
//!
//! A password crosses this layer once, from the webview to the daemon. It is
//! never in a `Debug` ([`SetPassword`]'s is hand-written, as the daemon's
//! `SetPasswordParams`), a `tracing` field, the fixture's journal or a
//! [`GuiError`]: a refusal names the account and the kind, never the value.
//!
//! The wizard's [`AccountDraft`] carries no secret at all: it serialises to
//! exactly the keys the daemon's `account_block` reads
//! (src/daemon/methods/config.rs), and a password follows as a second call
//! to `config.set_password` once the account exists, as the daemon's own
//! design asks (one path into the secrets backend).
//!
//! Before it writes, the wizard tests the candidate as the CLI wizard does
//! (src/config_cmd/init.rs): `config.probe` dials the draft's servers with
//! the password the user typed, or reaches Graph with the token the
//! candidate's own sign-in staged (`config.oauth2_login` with the draft as
//! `candidate`), and
//! lists the server's mailboxes for the mailbox step. The probe's password is
//! a [`ProbeRequest`], whose `Debug` redacts it as [`SetPassword`]'s does; a
//! server that refuses is an answer ([`ProbeAnswer`] with `ok: false`), not
//! an error.
//!
//! A sign-in is an operation the GUI awaits as `oauth2_login`. Its one
//! `operation.progress` has phase `device_code` and a message of two tokens,
//! the verification URL and the user code, split on their one space; it
//! settles as an [`OAuth2Stored`]. `operation_cancel` (`operation.cancel`)
//! settles it `cancelled`, but the daemon's provider poll runs on, so a sign-in finished in the
//! browser afterwards still caches its token.

use std::time::Duration;

use mp_protocol::account::AccountCredentials;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::State;

use crate::calendar::daemon_sentence;
use crate::commands::{call, decode, with_door, OperationStarted};
use crate::error::{Addressing, GuiError};
use crate::session::{Door, PendingKind, SessionHandle};

/// What stands for a password wherever one would otherwise be printed, the
/// daemon's `REDACTED`.
pub const REDACTED: &str = "<redacted>";

/// `config.get` reads memory only.
const GET_BUDGET: Duration = Duration::from_secs(5);

/// A reload re-reads the file, then stops and starts every account whose
/// configuration changed and waits for each to settle.
const RELOAD_BUDGET: Duration = Duration::from_secs(60);

/// Storing one secret: the backend is opened on first use, and a keyring
/// may ask the user first.
const SECRET_BUDGET: Duration = Duration::from_secs(30);

/// Writing a configuration: validate, write, then start the new account's
/// runtime and wait for it to settle, as a reload does.
const WRITE_BUDGET: Duration = Duration::from_secs(60);

/// Starting a device-code sign-in: the answer is the operation id, before
/// the provider is asked anything.
const LOGIN_START_BUDGET: Duration = Duration::from_secs(10);

/// One probe: the daemon connects, authenticates and, for `mailboxes`, lists
/// the server's mailboxes, under the transport's own timeouts.
const PROBE_BUDGET: Duration = Duration::from_secs(90);

/// The phase of the one `operation.progress` a sign-in reports, the daemon's
/// `DEVICE_CODE_PHASE`.
pub const DEVICE_CODE_PHASE: &str = "device_code";

// ---------------------------------------------------------------------------
// Shapes
// ---------------------------------------------------------------------------

/// `config.get`: the configuration the daemon serves, the revision it is at,
/// the file it was read from and whether that file loaded.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct ConfigSnapshot {
    /// The configuration revision: 0 at daemon start, one more per swap.
    pub revision: u64,
    /// The `config.toml` the daemon reads.
    pub path: String,
    /// `ok`, `absent` (no file yet) or `invalid` (the file exists and did
    /// not load when the daemon started).
    #[cfg_attr(test, ts(type = "\"ok\" | \"absent\" | \"invalid\""))]
    pub state: String,
    pub config: EffectiveConfig,
}

/// The part of the effective configuration the Settings view shows. Every
/// key is optional on the wire: a missing one is its default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct EffectiveConfig {
    /// `encrypted-file` or `keyring`.
    pub secrets_backend: String,
    pub email: ConfigEmail,
    pub accounts: Vec<ConfigAccount>,
}

/// `[email]`, the one key of it the view shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct ConfigEmail {
    /// How long a send waits before it leaves, in seconds; 0 sends at once.
    pub send_hold_secs: u64,
}

/// One `[[accounts]]` entry as the view shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct ConfigAccount {
    pub name: String,
    pub default_from: String,
    /// `password` or `graph`; `oauth2` for an account that still names the
    /// retired mode, which the daemon keeps blocked.
    pub auth_method: String,
    pub smtp: ConfigServer,
    pub imap: ConfigServer,
    /// The app registration of a `graph` account.
    pub oauth2: Option<ConfigOAuth2>,
    /// `graph`, `ews`, `caldav` or `none` as the file writes it; null when the
    /// auth method decides it.
    pub calendar_backend: Option<String>,
    /// The Exchange Web Services login of an `ews` calendar.
    pub ews: Option<ConfigEws>,
    /// The CalDAV login of a `caldav` calendar.
    pub caldav: Option<ConfigCaldav>,
}

/// `[accounts.ews]`: where and as whom the calendar logs in, and which
/// stored password it uses, named by its kind and never read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct ConfigEws {
    pub endpoint: String,
    pub username: String,
    /// `imap` or `smtp`.
    pub password_from: Option<String>,
    /// The room and other mailboxes whose calendar the account reads as a
    /// delegate.
    pub delegate_calendars: Vec<String>,
}

/// `[accounts.caldav]`: where discovery starts, as whom the calendar logs
/// in, and which stored password it uses, named by its kind and never read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct ConfigCaldav {
    /// The server, the principal or the calendar home.
    pub url: String,
    pub username: String,
    /// `imap` or `smtp`.
    pub password_from: Option<String>,
}

/// An SMTP or IMAP server; its password is never read, only redacted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct ConfigServer {
    pub host: String,
    pub port: u16,
    pub username: String,
}

/// An OAuth2 app registration: public identifiers, never redacted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct ConfigOAuth2 {
    pub client_id: String,
    pub tenant_id: String,
}

/// What a swap did: the accounts it started, restarted and stopped.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct ConfigSwap {
    pub added: Vec<String>,
    pub updated: Vec<String>,
    pub removed: Vec<String>,
}

/// Which password of an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(rename_all = "snake_case")]
pub enum SecretKind {
    Smtp,
    Imap,
}

impl SecretKind {
    /// The word it travels as.
    pub fn as_str(self) -> &'static str {
        match self {
            SecretKind::Smtp => "smtp",
            SecretKind::Imap => "imap",
        }
    }
}

/// `config.set_password`'s answer: where the secret went, never what it is.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct SecretStored {
    pub stored: bool,
    pub account: String,
    /// `smtp` or `imap`; empty for one password stored as both.
    pub kind: String,
    /// The secrets backend's key; empty for one password stored as both.
    pub key: String,
    /// Every password stored, in the order written: the named one, or
    /// `imap` then `smtp` for one password stored as both (PERSO-297).
    pub kinds: Vec<String>,
    /// The secrets backend's key of each of `kinds`.
    pub keys: Vec<String>,
}

/// How an account the wizard writes signs in, the daemon's `auth_method`.
/// The retired `oauth2` mode is not one: a draft naming it does not decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    Password,
    Graph,
}

/// One account the wizard writes, in the shape `config.init` and
/// `config.add_account` take as their `account` parameter.
///
/// Every key is one the daemon's `account_block` reads, and an absent one is
/// left out of the block (the daemon's default then applies). It carries no
/// secret: a password is stored after the account exists, through
/// `config.set_password`. Unknown keys from the webview are refused rather
/// than dropped, so a draft that grew a field the daemon would ignore fails
/// loudly here.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(deny_unknown_fields)]
pub struct AccountDraft {
    /// The account's slug, unique in the file.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub default_from: Option<String>,
    /// Absent for a password account, the daemon's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub auth_method: Option<AuthMethod>,
    /// The app registration of a `graph` account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub oauth2: Option<ConfigOAuth2>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub smtp: Option<AccountDraftServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub imap: Option<AccountDraftServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub mailboxes: Option<AccountDraftMailboxes>,
}

/// An SMTP or IMAP server of an [`AccountDraft`]; no password key exists.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(deny_unknown_fields)]
pub struct AccountDraftServer {
    /// Absent on IMAP, the SMTP host is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub port: Option<u16>,
    /// Absent on IMAP, the SMTP username is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub username: Option<String>,
    /// Proton Bridge's self-signed certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub accept_invalid_certs: Option<bool>,
}

/// The server names of the three standard mailboxes, the role folders a
/// server usually marks itself, and the policy overrides (#0141).
///
/// No extra mailboxes: the daemon syncs every folder the server lists, so the
/// wizard pins none. `drafts`, `trash` and `junk` are set only when the server
/// does not mark the folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(deny_unknown_fields)]
pub struct AccountDraftMailboxes {
    pub inbox: String,
    pub archive: String,
    pub sent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub drafts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub trash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub junk: Option<String>,
    /// Omitted on the wire when empty; the first match wins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<AccountDraftOverride>,
}

/// One `[[accounts.mailboxes.override]]` of an [`AccountDraftMailboxes`]: a
/// glob over the server name and the policy it gives the folders it matches.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(deny_unknown_fields)]
pub struct AccountDraftOverride {
    #[serde(rename = "match")]
    pub pattern: String,
    /// `sync`, `status-only` or `ignore`; the daemon refuses anything else.
    pub policy: String,
}

/// `config.init`'s answer: the swap that started the first account, and the
/// file it wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct ConfigInitialised {
    /// The `config.toml` written.
    #[serde(default)]
    pub path: String,
    #[serde(flatten)]
    #[cfg_attr(test, ts(flatten))]
    pub swap: ConfigSwap,
}

/// What `config.probe` checks of a candidate account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(rename_all = "snake_case")]
pub enum ProbeCheck {
    /// Connect to the SMTP server, authenticate, hang up, send nothing.
    Smtp,
    /// Log in to the IMAP server and log out.
    Imap,
    /// Acquire the Graph client with the staged token.
    Graph,
    /// The server's mailbox (IMAP) or folder (Graph) names.
    Mailboxes,
}

impl ProbeCheck {
    /// The word it travels as.
    pub fn as_str(self) -> &'static str {
        match self {
            ProbeCheck::Smtp => "smtp",
            ProbeCheck::Imap => "imap",
            ProbeCheck::Graph => "graph",
            ProbeCheck::Mailboxes => "mailboxes",
        }
    }
}

/// `config.probe`'s answer: whether the server accepted the session, the
/// server's or the transport's sentence when it did not, and the names a
/// `mailboxes` probe listed, in the server's order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct ProbeAnswer {
    pub ok: bool,
    pub error: Option<String>,
    pub mailboxes: Vec<String>,
}

/// One probe on its way to the daemon: the candidate, the check, and the
/// password of a password account. `Debug` is hand-written and prints
/// [`REDACTED`] where the password is.
#[derive(Clone)]
pub struct ProbeRequest {
    pub account: AccountDraft,
    pub check: ProbeCheck,
    password: Option<String>,
}

impl ProbeRequest {
    pub fn new(account: AccountDraft, check: ProbeCheck, password: Option<String>) -> Self {
        ProbeRequest {
            account,
            check,
            password,
        }
    }
}

impl std::fmt::Debug for ProbeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProbeRequest")
            .field("account", &self.account.name)
            .field("check", &self.check)
            .field("password", &self.password.as_ref().map(|_| REDACTED))
            .finish()
    }
}

/// What a finished sign-in settles with: where the token went, never what
/// it is. `kind` is `graph`, the one account that signs in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(default)]
pub struct OAuth2Stored {
    pub stored: bool,
    pub account: String,
    pub kind: String,
    /// The token cache's key, `oauth2-token-<account>`.
    pub key: String,
    /// A candidate's sign-in, kept aside until `config.init` or
    /// `config.add_account` writes the account and promotes it.
    pub staged: bool,
}

/// One password on its way to the daemon.
///
/// `Debug` is hand-written and prints [`REDACTED`] where the value is, as
/// the daemon's `SetPasswordParams` does: a derived one would print it the
/// day someone logs the struct.
#[derive(Clone)]
pub struct SetPassword {
    pub account: String,
    /// The password to set, `None` for one password stored as both the IMAP
    /// and the SMTP one (PERSO-297).
    pub kind: Option<SecretKind>,
    value: String,
}

impl SetPassword {
    pub fn new(account: impl Into<String>, kind: SecretKind, value: impl Into<String>) -> Self {
        Self::of(account, Some(kind), value)
    }

    /// The `kind` password, or with `None` one password for both.
    pub fn of(
        account: impl Into<String>,
        kind: Option<SecretKind>,
        value: impl Into<String>,
    ) -> Self {
        SetPassword {
            account: account.into(),
            kind,
            value: value.into(),
        }
    }
}

impl std::fmt::Debug for SetPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetPassword")
            .field("account", &self.account)
            .field("kind", &self.kind)
            .field("value", &REDACTED)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// The calls
// ---------------------------------------------------------------------------

/// The daemon's configuration, whatever its state.
pub fn config_get_on(door: &Door) -> Result<ConfigSnapshot, GuiError> {
    let answer = call(
        door,
        "config.get",
        json!({}),
        GET_BUDGET,
        Addressing::Resource,
    )?;
    decode("config.get", answer)
}

/// Whether each account's passwords and token are stored, never what they
/// are: `account.credentials`, which the Settings cards show beside each
/// server and under the sign-in (`ACC-03`).
pub fn account_credentials_on(door: &Door) -> Result<AccountCredentials, GuiError> {
    let answer = call(
        door,
        "account.credentials",
        json!({}),
        SECRET_BUDGET,
        Addressing::Resource,
    )?;
    decode("account.credentials", answer)
}

/// Re-read `config.toml` and swap it in. A file that does not load is a
/// protocol error with the daemon's sentence (code `-32007`); the daemon
/// keeps serving what it had, and its `config.invalid` names the line.
pub fn config_reload_on(door: &Door) -> Result<ConfigSwap, GuiError> {
    let answer = call(
        door,
        "config.reload",
        json!({}),
        RELOAD_BUDGET,
        Addressing::Params,
    )
    .map_err(daemon_sentence)?;
    decode("config.reload", answer)
}

/// Store one password through the daemon's secrets backend, or one value as
/// both the IMAP and the SMTP password by one `config.set_password` that
/// names no kind (PERSO-297).
pub fn config_set_password_on(
    door: &Door,
    password: &SetPassword,
) -> Result<SecretStored, GuiError> {
    let kind = password.kind.map_or("imap and smtp", SecretKind::as_str);
    let account = password.account.as_str();
    let mut params = json!({"account": account, "value": password.value});
    if let Some(named) = password.kind {
        params["kind"] = json!(named.as_str());
    }
    let answer = call(
        door,
        "config.set_password",
        params,
        SECRET_BUDGET,
        Addressing::Params,
    )
    .map_err(daemon_sentence);
    let answer = match answer {
        Ok(answer) => answer,
        Err(e) => {
            tracing::warn!("[config] storing the {kind} password of {account} failed: {e}");
            return Err(e);
        }
    };
    let stored: SecretStored = decode("config.set_password", answer)?;
    tracing::info!("[config] stored the {kind} password of {account}");
    Ok(stored)
}

/// Append one account to `config.toml`. The daemon refuses when no file
/// exists yet (then [`config_init_on`]) or the name is taken, with its own
/// sentence; a candidate that does not load is `-32007` and the file stays
/// as it was.
pub fn config_add_account_on(door: &Door, account: &AccountDraft) -> Result<ConfigSwap, GuiError> {
    let wire = serde_json::to_value(account).map_err(GuiError::internal)?;
    let answer = call(
        door,
        "config.add_account",
        json!({"account": wire}),
        WRITE_BUDGET,
        Addressing::Params,
    )
    .map_err(daemon_sentence)?;
    let swap: ConfigSwap = decode("config.add_account", answer)?;
    tracing::info!("[config] added the account {}", account.name);
    Ok(swap)
}

/// Write the first `config.toml`, holding one account. The daemon refuses
/// when a file exists already.
pub fn config_init_on(door: &Door, account: &AccountDraft) -> Result<ConfigInitialised, GuiError> {
    let wire = serde_json::to_value(account).map_err(GuiError::internal)?;
    let answer = call(
        door,
        "config.init",
        json!({"account": wire}),
        WRITE_BUDGET,
        Addressing::Params,
    )
    .map_err(daemon_sentence)?;
    let written: ConfigInitialised = decode("config.init", answer)?;
    tracing::info!(
        "[config] wrote {} with the account {}",
        written.path,
        account.name
    );
    Ok(written)
}

/// Test a candidate account before it is written: one `config.probe`. A
/// server that refuses is `ok: false` with its sentence; the daemon's
/// refusals of the call (a candidate named like a configured account with no
/// staged sign-in, a password account with no password) are protocol errors
/// carrying its sentence. Neither the password nor the answer's error is
/// logged here: the daemon logs the failure, and the line here names only
/// the account, the check and the verdict.
pub fn config_probe_on(door: &Door, probe: &ProbeRequest) -> Result<ProbeAnswer, GuiError> {
    let wire = serde_json::to_value(&probe.account).map_err(GuiError::internal)?;
    let mut params = json!({"account": wire, "check": probe.check.as_str()});
    if let Some(password) = &probe.password {
        params["password"] = json!(password);
    }
    let name = probe.account.name.as_str();
    let check = probe.check.as_str();
    let answer = call(
        door,
        "config.probe",
        params,
        PROBE_BUDGET,
        Addressing::Params,
    )
    .map_err(daemon_sentence);
    let answer = match answer {
        Ok(answer) => answer,
        Err(e) => {
            tracing::warn!("[config] the {check} probe of the candidate {name} was refused: {e}");
            return Err(e);
        }
    };
    let answer: ProbeAnswer = decode("config.probe", answer)?;
    let verdict = if answer.ok { "passed" } else { "failed" };
    tracing::info!("[config] the {check} probe of the candidate {name} {verdict}");
    Ok(answer)
}

/// Start the device-code sign-in of `account`, awaited as `oauth2_login`.
/// The daemon refuses an unknown account, a password account and one with
/// no client or tenant, each with its own sentence. With a `candidate` the
/// account need not be configured: the wizard signs its draft in, and the
/// daemon stages the token until the write promotes it.
pub fn config_oauth2_login_on(
    session: &SessionHandle,
    door: &Door,
    account: &str,
    candidate: Option<&AccountDraft>,
) -> Result<OperationStarted, GuiError> {
    let mut params = json!({"account": account});
    if let Some(candidate) = candidate {
        params["candidate"] = serde_json::to_value(candidate).map_err(GuiError::internal)?;
    }
    let operation_id = session
        .start_operation(
            door,
            "config.oauth2_login",
            params,
            PendingKind::OAuth2Login,
            LOGIN_START_BUDGET,
        )
        .map_err(daemon_sentence)?;
    let what = if candidate.is_some() {
        "the candidate "
    } else {
        ""
    };
    tracing::info!("[config] sign-in of {what}{account} started as {operation_id}");
    Ok(OperationStarted { operation_id })
}

// ---------------------------------------------------------------------------
// The commands
// ---------------------------------------------------------------------------

/// Append one account (the wizard's Add account).
#[tauri::command(rename_all = "snake_case")]
pub async fn config_add_account(
    session: State<'_, SessionHandle>,
    account: AccountDraft,
) -> Result<ConfigSwap, GuiError> {
    with_door(&session, move |_, door| {
        config_add_account_on(door, &account)
    })
    .await
}

/// Write the first configuration (the first-run wizard).
#[tauri::command(rename_all = "snake_case")]
pub async fn config_init(
    session: State<'_, SessionHandle>,
    account: AccountDraft,
) -> Result<ConfigInitialised, GuiError> {
    with_door(&session, move |_, door| config_init_on(door, &account)).await
}

/// Start a device-code sign-in, awaited as `oauth2_login`; with a
/// `candidate`, the wizard's sign-in of an account not written yet.
#[tauri::command(rename_all = "snake_case")]
pub async fn config_oauth2_login(
    session: State<'_, SessionHandle>,
    account: String,
    candidate: Option<AccountDraft>,
) -> Result<OperationStarted, GuiError> {
    with_door(&session, move |session, door| {
        config_oauth2_login_on(session, door, &account, candidate.as_ref())
    })
    .await
}

/// Test a candidate account (the wizard's Connection step).
#[tauri::command(rename_all = "snake_case")]
pub async fn config_probe(
    session: State<'_, SessionHandle>,
    account: AccountDraft,
    check: ProbeCheck,
    password: Option<String>,
) -> Result<ProbeAnswer, GuiError> {
    let probe = ProbeRequest::new(account, check, password);
    with_door(&session, move |_, door| config_probe_on(door, &probe)).await
}

/// Whether each account's passwords and token are stored, for the Settings
/// view.
#[tauri::command(rename_all = "snake_case")]
pub async fn account_credentials(
    session: State<'_, SessionHandle>,
) -> Result<AccountCredentials, GuiError> {
    with_door(&session, |_, door| account_credentials_on(door)).await
}

/// The daemon's configuration, for the Settings view.
#[tauri::command(rename_all = "snake_case")]
pub async fn config_get(session: State<'_, SessionHandle>) -> Result<ConfigSnapshot, GuiError> {
    with_door(&session, |_, door| config_get_on(door)).await
}

/// Reload `config.toml`; `-32007` when it does not load.
#[tauri::command(rename_all = "snake_case")]
pub async fn config_reload(session: State<'_, SessionHandle>) -> Result<ConfigSwap, GuiError> {
    with_door(&session, |_, door| config_reload_on(door)).await
}

/// Store the SMTP or IMAP password of `account`, or with no kind one
/// password as both (PERSO-297).
#[tauri::command(rename_all = "snake_case")]
pub async fn config_set_password(
    session: State<'_, SessionHandle>,
    account: String,
    kind: Option<SecretKind>,
    value: String,
) -> Result<SecretStored, GuiError> {
    let password = SetPassword::of(account, kind, value);
    with_door(&session, move |_, door| {
        config_set_password_on(door, &password)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{Fixture, CONFIG_INVALID_LINE, CONFIG_INVALID_MESSAGE};
    use mp_client::events::Incoming;
    use std::io::Write;
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::{Arc, Mutex};

    const SECRET: &str = "hunter2-correct-horse";

    fn fixture_door() -> (Door, Arc<Fixture>, Receiver<Incoming>) {
        let (tx, rx) = channel();
        let fixture = Arc::new(Fixture::load(tx).expect("fixture"));
        (Door::Fixture(Arc::clone(&fixture)), fixture, rx)
    }

    fn events(rx: &Receiver<Incoming>) -> Vec<(String, serde_json::Value)> {
        rx.try_iter()
            .filter_map(|i| match i {
                Incoming::Event(e) => Some((e.kind, e.payload)),
                _ => None,
            })
            .collect()
    }

    /// A `tracing` writer that keeps every line.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if let Ok(mut b) = self.0.lock() {
                b.extend_from_slice(buf);
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Captured {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().map(|b| b.clone()).unwrap_or_default())
                .into_owned()
        }
    }

    /// A subscriber registered for the whole test run and interested in
    /// nothing.
    ///
    /// While a single subscriber is registered, tracing-core caches a new
    /// callsite's interest from the default of the thread that reaches it
    /// first. A test reaching a line on its own thread, with no subscriber,
    /// while another test's capture was the one registered, cached that line
    /// as never wanted, and the capture then saw nothing of it. With this one
    /// registered beside every capture, a callsite's interest is asked of
    /// every live subscriber, the capture included.
    static SECOND_SUBSCRIBER: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();

    /// Run `f` under a subscriber that records every level, and answer what it wrote.
    fn traced<T>(f: impl FnOnce() -> T) -> (T, String) {
        SECOND_SUBSCRIBER
            .get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
        let captured = Captured::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let out = tracing::subscriber::with_default(subscriber, f);
        (out, captured.text())
    }

    /// A line whose callsite another thread, with no subscriber of its own,
    /// reached first while the capture was the only live subscriber: the
    /// capture still has it.
    #[test]
    fn the_capture_keeps_a_line_another_thread_reached_first() {
        fn line() {
            tracing::info!("[test] reached first on another thread");
        }
        let ((), lines) = traced(|| {
            std::thread::spawn(line).join().expect("the other thread");
            line();
        });
        assert!(
            lines.contains("reached first on another thread"),
            "{lines:?}"
        );
    }

    /// The keys the daemon's `account_block` reads (src/daemon/methods/config.rs),
    /// as paths: a draft key outside these would be dropped without a word.
    const ACCOUNT_BLOCK_KEYS: &[&str] = &[
        "name",
        "default_from",
        "auth_method",
        "save_to_sent",
        "oauth2",
        "oauth2.client_id",
        "oauth2.tenant_id",
        "smtp",
        "imap",
        "smtp.host",
        "smtp.username",
        "smtp.port",
        "smtp.fetch_concurrency",
        "smtp.body_fetch_deadline_secs",
        "smtp.sync_interval_secs",
        "smtp.accept_invalid_certs",
        "imap.host",
        "imap.username",
        "imap.port",
        "imap.fetch_concurrency",
        "imap.body_fetch_deadline_secs",
        "imap.sync_interval_secs",
        "imap.accept_invalid_certs",
        "mailboxes",
        "mailboxes.inbox",
        "mailboxes.archive",
        "mailboxes.sent",
        "mailboxes.drafts",
        "mailboxes.trash",
        "mailboxes.junk",
        "mailboxes.overrides",
    ];

    /// Every key path of an object, nested objects included.
    fn key_paths(value: &serde_json::Value, prefix: &str, out: &mut Vec<String>) {
        if let Some(object) = value.as_object() {
            for (key, inner) in object {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                out.push(path.clone());
                key_paths(inner, &path, out);
            }
        }
    }

    fn server(host: &str, port: u16, username: &str, invalid_certs: bool) -> AccountDraftServer {
        AccountDraftServer {
            host: Some(host.to_string()).filter(|h| !h.is_empty()),
            port: Some(port),
            username: Some(username.to_string()).filter(|u| !u.is_empty()),
            accept_invalid_certs: invalid_certs.then_some(true),
        }
    }

    fn standard_mailboxes(sent: &str) -> AccountDraftMailboxes {
        AccountDraftMailboxes {
            inbox: "INBOX".into(),
            archive: "Archive".into(),
            sent: sent.into(),
            ..Default::default()
        }
    }

    /// The wizard's three presets (`PROVIDERS` in src/config_cmd/init.rs),
    /// filled in.
    fn presets() -> Vec<(&'static str, AccountDraft)> {
        let app = || ConfigOAuth2 {
            client_id: "00000000-0000-0000-0000-000000000001".into(),
            tenant_id: "contoso.onmicrosoft.com".into(),
        };
        vec![
            (
                "imap",
                AccountDraft {
                    name: "main".into(),
                    default_from: Some("Me <me@example.com>".into()),
                    smtp: Some(server("smtp.example.com", 465, "me@example.com", false)),
                    imap: Some(server("imap.example.com", 993, "", false)),
                    mailboxes: Some(standard_mailboxes("Sent")),
                    ..Default::default()
                },
            ),
            (
                "proton",
                AccountDraft {
                    name: "proton".into(),
                    default_from: Some("me@proton.me".into()),
                    smtp: Some(server("127.0.0.1", 1025, "me@proton.me", true)),
                    imap: Some(server("127.0.0.1", 1143, "", true)),
                    mailboxes: Some(AccountDraftMailboxes {
                        junk: Some("Spam".into()),
                        overrides: vec![AccountDraftOverride {
                            pattern: "Labels/*".into(),
                            policy: "ignore".into(),
                        }],
                        ..standard_mailboxes("Sent")
                    }),
                    ..Default::default()
                },
            ),
            (
                "graph",
                AccountDraft {
                    name: "work".into(),
                    default_from: Some("me@contoso.com".into()),
                    auth_method: Some(AuthMethod::Graph),
                    oauth2: Some(app()),
                    mailboxes: Some(AccountDraftMailboxes {
                        inbox: "Inbox".into(),
                        archive: "Archive".into(),
                        sent: "Sent Items".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ),
        ]
    }

    #[test]
    fn every_presets_draft_serialises_to_account_block_keys_and_nothing_else() {
        for (preset, draft) in presets() {
            let wire = serde_json::to_value(&draft).expect("serialises");
            let mut paths = Vec::new();
            key_paths(&wire, "", &mut paths);
            for path in &paths {
                assert!(
                    ACCOUNT_BLOCK_KEYS.contains(&path.as_str()),
                    "{preset}: {path} is not a key account_block reads"
                );
                assert!(!path.contains("password"), "{preset}: {path}");
            }
            // What the webview sends comes back the same.
            let back: AccountDraft = serde_json::from_value(wire.clone()).expect("decodes");
            assert_eq!(back, draft, "{preset}");
            let text = wire.to_string();
            assert!(
                !text.contains("null"),
                "{preset}: an absent key is left out: {text}"
            );
        }
        let graph = serde_json::to_value(&presets()[2].1).expect("graph");
        assert_eq!(graph["auth_method"], "graph");
        assert!(graph.get("smtp").is_none() && graph.get("imap").is_none());
        assert_eq!(graph["oauth2"]["tenant_id"], "contoso.onmicrosoft.com");
        let proton = serde_json::to_value(&presets()[1].1).expect("proton");
        assert_eq!(proton["smtp"]["accept_invalid_certs"], true);
        assert_eq!(proton["mailboxes"]["junk"], "Spam");
        assert_eq!(
            proton["mailboxes"]["overrides"],
            json!([{"match": "Labels/*", "policy": "ignore"}])
        );
        let imap = serde_json::to_value(&presets()[0].1).expect("imap");
        assert!(
            imap.get("auth_method").is_none(),
            "a password account leaves it to the default"
        );
        assert!(
            imap["imap"].get("username").is_none(),
            "empty uses the SMTP username"
        );
    }

    #[test]
    fn a_draft_with_a_password_or_any_unknown_key_is_refused() {
        for bad in [
            json!({"name": "x", "password": "hunter2"}),
            json!({"name": "x", "smtp": {"host": "h", "password": "hunter2"}}),
            json!({"name": "x", "mailboxes": {"inbox": "INBOX", "archive": "A", "sent": "S", "extra": ["D"]}}),
            json!({"name": "x", "mailboxes": {"inbox": "INBOX", "archive": "A", "sent": "S", "overrides": [{"match": "x", "policy": "sync", "why": "y"}]}}),
        ] {
            assert!(
                serde_json::from_value::<AccountDraft>(bad.clone()).is_err(),
                "{bad}"
            );
        }
    }

    /// The retired Microsoft OAuth2 over IMAP and SMTP is not an
    /// `auth_method` a draft can carry, so the wizard cannot write one; a
    /// configured account naming it still shows, its word kept as a string.
    #[test]
    fn a_draft_naming_the_retired_oauth2_mode_is_refused() {
        let draft = json!({"name": "x", "auth_method": "oauth2",
            "oauth2": {"client_id": "c", "tenant_id": "common"}});
        assert!(serde_json::from_value::<AccountDraft>(draft).is_err());
        let shown: ConfigAccount =
            serde_json::from_value(json!({"name": "x", "auth_method": "oauth2"}))
                .expect("a configured retired account still decodes");
        assert_eq!(shown.auth_method, "oauth2");
    }

    #[test]
    fn config_add_account_appends_the_block_and_serves_a_ready_account() {
        let (door, f, rx) = fixture_door();
        let (_, draft) = presets().remove(1);
        let swap = config_add_account_on(&door, &draft).expect("added");
        assert_eq!(
            swap,
            ConfigSwap {
                added: vec!["proton".into()],
                ..Default::default()
            }
        );
        let got = events(&rx);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "config.changed");
        assert_eq!(
            got[0].1,
            json!({"added": ["proton"], "updated": [], "removed": [], "config_revision": 1})
        );
        let text = std::fs::read_to_string(f.root().join("config.toml")).expect("config.toml");
        assert!(
            text.contains("\n[[accounts]]\nname = \"proton\"\ndefault_from = \"me@proton.me\"\n"),
            "{text}"
        );
        assert!(text.contains("[accounts.smtp]\nhost = \"127.0.0.1\"\nusername = \"me@proton.me\"\nport = 1025\naccept_invalid_certs = true\n"), "{text}");
        assert!(
            text.contains("[accounts.mailboxes.junk]\nserver = \"Spam\"\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "[[accounts.mailboxes.override]]\nmatch = \"Labels/*\"\npolicy = \"ignore\"\n"
            ),
            "{text}"
        );
        assert!(!text.contains("password"), "{text}");

        let names: Vec<String> = f.call("account.list", json!({})).expect("account.list")
            ["accounts"]
            .as_array()
            .expect("accounts")
            .iter()
            .map(|a| {
                format!(
                    "{}:{}",
                    a["name"].as_str().unwrap_or(""),
                    a["state"].as_str().unwrap_or("")
                )
            })
            .collect();
        assert_eq!(names, ["work:ready", "home:ready", "proton:ready"]);
        let boxes = f
            .call("mailbox.list", json!({"account": "proton"}))
            .expect("mailbox.list");
        let slugs: Vec<&str> = boxes["mailboxes"]
            .as_array()
            .expect("mailboxes")
            .iter()
            .map(|m| m["slug"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(slugs, ["inbox", "archive", "sent"]);
        let snapshot = config_get_on(&door).expect("get");
        assert_eq!(snapshot.revision, 1);
        let added = snapshot.config.accounts.last().expect("the new account");
        assert_eq!(added.name, "proton");
        assert_eq!(added.smtp.port, 1025);
        assert_eq!(added.auth_method, "password");

        let err = config_add_account_on(&door, &draft).expect_err("taken");
        assert_eq!(
            err.message(),
            "an account named proton is already configured"
        );
    }

    #[test]
    fn config_init_is_refused_while_a_configuration_exists() {
        let (door, f, _rx) = fixture_door();
        let (_, draft) = presets().remove(0);
        let err = config_init_on(&door, &draft).expect_err("a file exists");
        let path = f.root().join("config.toml");
        assert_eq!(
            err.message(),
            format!(
                "a configuration already exists at {}; edit it and call config.reload",
                path.display()
            )
        );
        assert_eq!(config_get_on(&door).expect("get").config.accounts.len(), 2);
    }

    #[test]
    fn config_init_after_config_absent_writes_the_first_configuration() {
        let (door, f, rx) = fixture_door();
        f.simulate("config_absent").expect("absent");
        let path = f.root().join("config.toml");
        assert!(!path.exists());
        let snapshot = config_get_on(&door).expect("get");
        assert_eq!(snapshot.state, "absent");
        assert!(snapshot.config.accounts.is_empty());
        let bootstrap = f.call("state.bootstrap", json!({})).expect("bootstrap");
        assert_eq!(bootstrap["snapshot"]["accounts"], json!([]));
        let (_, draft) = presets().remove(2);
        let err = config_add_account_on(&door, &draft).expect_err("no file yet");
        assert_eq!(
            err.message(),
            format!(
                "there is no configuration at {}; write one with config.init first",
                path.display()
            )
        );
        while rx.try_recv().is_ok() {}

        let written = config_init_on(&door, &draft).expect("written");
        assert_eq!(written.path, path.display().to_string());
        assert_eq!(written.swap.added, ["work"]);
        let got = events(&rx);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "config.changed");
        let text = std::fs::read_to_string(&path).expect("config.toml");
        assert!(
            text.contains("auth_method = \"graph\"\n\n[accounts.oauth2]\n"),
            "{text}"
        );
        assert!(!text.contains("[accounts.smtp]"), "{text}");
        let snapshot = config_get_on(&door).expect("get");
        assert_eq!(snapshot.state, "ok");
        assert_eq!(snapshot.config.accounts[0].auth_method, "graph");
        let accounts = f.call("account.list", json!({})).expect("account.list");
        assert_eq!(
            accounts["accounts"],
            json!([{"name": "work", "default": true, "backend": "graph", "state": "ready", "calendar_only": false}])
        );
        assert!(config_init_on(&door, &draft).is_err(), "only once");
    }

    #[test]
    fn a_sign_in_is_refused_with_the_daemons_sentences() {
        let session = SessionHandle::new(true);
        let (door, _f, _rx) = fixture_door();
        let err = config_oauth2_login_on(&session, &door, "nobody", None).expect_err("unknown");
        assert_eq!(err.message(), "Account 'nobody' not found in config");
        let err = config_oauth2_login_on(&session, &door, "work", None).expect_err("password");
        assert!(
            err.message()
                .starts_with("Account 'work' uses auth_method = \"password\""),
            "{}",
            err.message()
        );
        assert!(session.pending().is_empty());
        let started =
            config_oauth2_login_on(&session, &door, "home", None).expect("graph signs in");
        assert_eq!(
            session.pending_kind(&started.operation_id),
            Some(PendingKind::OAuth2Login)
        );
    }

    /// The wizard's connection test: a login the server accepts, one it
    /// refuses (an answer, not an error), and the mailbox list, with nothing
    /// written and the password in no journal, `Debug` or `tracing` line.
    #[test]
    fn a_probe_tests_the_candidate_and_lists_its_mailboxes_writing_nothing() {
        use crate::fixture::{probe_refused, PROBE_IMAP_MAILBOXES, PROBE_WRONG_PASSWORD};
        let (door, f, rx) = fixture_door();
        let path = f.root().join("config.toml");
        let before = std::fs::read_to_string(&path).expect("config.toml");
        let (_, mut draft) = presets().remove(0);
        draft.name = "fastmail".into();
        draft.mailboxes = None;
        let probe = |check, password: &str| {
            ProbeRequest::new(draft.clone(), check, Some(password.to_string()))
        };

        let request = probe(ProbeCheck::Smtp, SECRET);
        let debug = format!("{request:?} {request:#?}");
        assert!(!debug.contains(SECRET), "{debug}");
        assert!(debug.contains(REDACTED), "{debug}");
        let (answer, lines) = traced(|| config_probe_on(&door, &request));
        assert_eq!(
            answer.expect("answered"),
            ProbeAnswer {
                ok: true,
                ..Default::default()
            }
        );
        assert!(
            lines.contains("the smtp probe of the candidate fastmail passed"),
            "{lines}"
        );
        assert!(!lines.contains(SECRET), "{lines}");

        let refused = config_probe_on(&door, &probe(ProbeCheck::Imap, PROBE_WRONG_PASSWORD))
            .expect("a refused login is an answer");
        assert!(!refused.ok);
        assert_eq!(
            refused.error.as_deref(),
            Some(probe_refused("imap").as_str())
        );

        let listed = config_probe_on(&door, &probe(ProbeCheck::Mailboxes, SECRET)).expect("listed");
        assert!(listed.ok);
        assert_eq!(listed.mailboxes, PROBE_IMAP_MAILBOXES);

        // A password account is probed with its password, as the daemon asks.
        let err = config_probe_on(
            &door,
            &ProbeRequest::new(draft.clone(), ProbeCheck::Smtp, None),
        )
        .expect_err("no password");
        assert_eq!(
            err.message(),
            "a password account is probed with its password"
        );

        assert_eq!(std::fs::read_to_string(&path).expect("config.toml"), before);
        assert!(f.password_writes().is_empty());
        assert!(events(&rx).is_empty(), "a probe publishes nothing");
        let calls = format!("{:?}", f.calls());
        assert!(calls.contains("config.probe"), "{calls}");
        assert!(!calls.contains(SECRET), "{calls}");
    }

    /// A token account is probed only with the sign-in its candidate staged:
    /// none yet is a failed probe, a candidate named like a configured
    /// account is refused (the security fix of `config.probe`), and the
    /// write promotes the staged sign-in.
    #[test]
    fn a_candidate_sign_in_is_staged_for_its_probes_and_promoted_by_the_write() {
        use crate::fixture::PROBE_GRAPH_FOLDERS;
        let session = SessionHandle::new(true);
        let (door, f, _rx) = fixture_door();
        let (_, mut draft) = presets().remove(2);
        draft.name = "contoso".into();
        draft.mailboxes = None;
        let probe = |draft: &AccountDraft, check| {
            config_probe_on(&door, &ProbeRequest::new(draft.clone(), check, None))
        };

        let unsigned = probe(&draft, ProbeCheck::Graph).expect("answered");
        assert!(!unsigned.ok);
        assert_eq!(
            unsigned.error.as_deref(),
            Some("no OAuth2 sign-in is staged for the candidate contoso; sign in first")
        );
        let impostor = AccountDraft {
            name: "home".into(),
            ..draft.clone()
        };
        let err = probe(&impostor, ProbeCheck::Mailboxes).expect_err("a configured name");
        assert!(
            err.message().starts_with("home is a configured account:"),
            "{}",
            err.message()
        );

        let err = config_oauth2_login_on(&session, &door, "other", Some(&draft))
            .expect_err("the candidate names itself");
        assert_eq!(err.message(), "the candidate is named contoso, not other");
        let started =
            config_oauth2_login_on(&session, &door, "contoso", Some(&draft)).expect("started");
        let call = f
            .calls()
            .into_iter()
            .rev()
            .find(|(m, _)| m == "config.oauth2_login")
            .expect("called");
        assert_eq!(call.1["candidate"]["auth_method"], "graph");
        assert_eq!(
            session.pending_kind(&started.operation_id),
            Some(PendingKind::OAuth2Login)
        );
        f.simulate("oauth_approve").expect("approved");
        assert!(probe(&draft, ProbeCheck::Graph).expect("answered").ok);
        let listed = probe(&draft, ProbeCheck::Mailboxes).expect("listed");
        assert_eq!(listed.mailboxes, PROBE_GRAPH_FOLDERS);

        config_add_account_on(&door, &draft).expect("written");
        let err = probe(&draft, ProbeCheck::Graph).expect_err("promoted, so configured");
        assert!(
            err.message()
                .starts_with("contoso is a configured account:"),
            "{}",
            err.message()
        );
    }

    #[test]
    fn config_get_decodes_the_fixture_configuration() {
        let (door, f, _rx) = fixture_door();
        let snapshot = config_get_on(&door).expect("config.get");
        assert_eq!(snapshot.state, "ok");
        assert_eq!(
            snapshot.path,
            f.root().join("config.toml").display().to_string()
        );
        assert_eq!(snapshot.config.secrets_backend, "encrypted-file");
        assert_eq!(snapshot.config.email.send_hold_secs, 10);
        let names: Vec<&str> = snapshot
            .config
            .accounts
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert_eq!(names, ["work", "home"]);
        let work = &snapshot.config.accounts[0];
        assert_eq!(work.auth_method, "password");
        assert_eq!(work.smtp.host, "smtp.work.example");
        assert_eq!(work.smtp.port, 465);
        assert_eq!(work.imap.host, "imap.work.example");
        assert_eq!(work.oauth2, None);
        let home = &snapshot.config.accounts[1];
        assert_eq!(home.auth_method, "graph");
        assert_eq!(
            home.oauth2.as_ref().map(|o| o.tenant_id.as_str()),
            Some("common")
        );
    }

    /// `account.credentials` decodes into the protocol type, and a password
    /// stored through the layer shows as present on the next read, never as
    /// its value.
    #[test]
    fn account_credentials_say_whether_a_password_is_stored() {
        use mp_protocol::account::TokenState;
        let (door, _f, _rx) = fixture_door();
        let before = account_credentials_on(&door).expect("account.credentials");
        let work = &before.accounts[0];
        assert_eq!(work.account, "work");
        assert_eq!(
            (work.smtp_password, work.imap_password, work.token),
            (Some(false), Some(false), None)
        );
        let home = &before.accounts[1];
        assert_eq!(home.auth_method, "graph");
        assert_eq!(
            (home.smtp_password, home.token),
            (None, Some(TokenState::Valid))
        );

        config_set_password_on(
            &door,
            &SetPassword::new("work", SecretKind::Smtp, "hunter2"),
        )
        .expect("stored");
        let after = account_credentials_on(&door).expect("account.credentials");
        assert_eq!(after.accounts[0].smtp_password, Some(true));
        assert_eq!(after.accounts[0].imap_password, Some(false));
        assert_eq!(after.accounts[0].shared_password, Some(true));
        assert!(!serde_json::to_string(&after).unwrap().contains("hunter2"));
    }

    /// PERSO-297: a password with no kind is one `config.set_password`
    /// naming none, stored as both the IMAP and the SMTP password.
    #[test]
    fn a_password_without_a_kind_is_stored_as_both() {
        let (door, f, _rx) = fixture_door();
        let stored =
            config_set_password_on(&door, &SetPassword::of("work", None, SECRET)).expect("stored");
        assert_eq!(stored.kinds, ["imap", "smtp"]);
        assert_eq!(stored.keys, ["imap-password-work", "smtp-password-work"]);
        assert_eq!(
            f.password_writes(),
            vec![json!({"account": "work", "kind": null, "value": REDACTED})]
        );
        let after = account_credentials_on(&door).expect("account.credentials");
        let work = &after.accounts[0];
        assert_eq!(
            (work.imap_password, work.smtp_password, work.shared_password),
            (Some(true), Some(true), Some(true))
        );
        config_set_password_on(&door, &SetPassword::new("work", SecretKind::Imap, "other"))
            .expect("stored");
        let apart = account_credentials_on(&door).expect("account.credentials");
        assert_eq!(apart.accounts[0].shared_password, Some(false));
    }

    #[test]
    fn the_effective_configuration_tolerates_missing_and_extra_keys() {
        let snapshot: ConfigSnapshot = serde_json::from_value(json!({
            "path": "/c/config.toml",
            "config": {
                "theme": "dark",
                "accounts": [{"name": "bare"}, {"name": "half", "smtp": {"host": "h"}, "oauth2": null}],
            },
        }))
        .expect("lenient");
        assert_eq!(snapshot.revision, 0);
        assert_eq!(snapshot.state, "");
        assert_eq!(snapshot.config.secrets_backend, "");
        assert_eq!(snapshot.config.email.send_hold_secs, 0);
        assert_eq!(
            snapshot.config.accounts[0],
            ConfigAccount {
                name: "bare".into(),
                ..Default::default()
            }
        );
        assert_eq!(snapshot.config.accounts[1].smtp.host, "h");
        assert_eq!(snapshot.config.accounts[1].smtp.port, 0);
        assert_eq!(snapshot.config.accounts[1].oauth2, None);
        let empty: ConfigSnapshot = serde_json::from_value(json!({})).expect("empty");
        assert_eq!(empty, ConfigSnapshot::default());
    }

    /// An EWS account decodes its calendar backend and `[accounts.ews]` as
    /// the daemon's `config.get` serves them, and an older daemon's account
    /// without them as none (PERSO-256).
    #[test]
    fn an_ews_account_decodes_its_calendar_backend_and_login() {
        let accounts: Vec<ConfigAccount> = serde_json::from_value(json!([
            {"name": "tum", "calendar_backend": "ews", "ews": {
                "endpoint": "https://mail.example.com/ews/exchange.asmx",
                "username": "ab12cde", "password_from": "imap",
                "delegate_calendars": ["room-1@example.com"]}},
            {"name": "old"},
        ]))
        .expect("lenient");
        assert_eq!(accounts[0].calendar_backend.as_deref(), Some("ews"));
        assert_eq!(
            accounts[0].ews,
            Some(ConfigEws {
                endpoint: "https://mail.example.com/ews/exchange.asmx".into(),
                username: "ab12cde".into(),
                password_from: Some("imap".into()),
                delegate_calendars: vec!["room-1@example.com".into()],
            })
        );
        assert_eq!(
            (
                accounts[1].calendar_backend.clone(),
                accounts[1].ews.clone()
            ),
            (None, None)
        );
    }

    /// A CalDAV account decodes its `[accounts.caldav]` as the daemon's
    /// `config.get` serves it, and an older daemon's account without it as
    /// none (PERSO-257).
    #[test]
    fn a_caldav_account_decodes_its_login() {
        let accounts: Vec<ConfigAccount> = serde_json::from_value(json!([
            {"name": "assistant", "calendar_backend": "caldav", "caldav": {
                "url": "https://dav.example.com/",
                "username": "assistant@example.com", "password_from": "imap"}},
            {"name": "old"},
        ]))
        .expect("lenient");
        assert_eq!(accounts[0].calendar_backend.as_deref(), Some("caldav"));
        assert_eq!(
            accounts[0].caldav,
            Some(ConfigCaldav {
                url: "https://dav.example.com/".into(),
                username: "assistant@example.com".into(),
                password_from: Some("imap".into()),
            })
        );
        assert_eq!(accounts[1].caldav, None);
    }

    #[test]
    fn a_reload_of_a_good_file_answers_the_swap_and_publishes_config_changed() {
        let (door, _f, rx) = fixture_door();
        let swap = config_reload_on(&door).expect("reloaded");
        assert_eq!(swap, ConfigSwap::default());
        let got = events(&rx);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "config.changed");
        assert_eq!(got[0].1["config_revision"], 1);
        assert_eq!(config_get_on(&door).expect("get").revision, 1);
    }

    #[test]
    fn a_reload_of_an_invalid_file_is_a_protocol_error_with_the_daemons_sentence() {
        let (door, f, rx) = fixture_door();
        f.simulate("config_invalid").expect("broken");
        let path = f.root().join("config.toml");
        let text = std::fs::read_to_string(&path).expect("config.toml");
        let line = text
            .lines()
            .position(|l| l == CONFIG_INVALID_LINE)
            .expect("the broken line")
            + 1;
        let err = config_reload_on(&door).expect_err("refused");
        assert_eq!(
            err,
            GuiError::Protocol {
                message: CONFIG_INVALID_MESSAGE.to_string(),
                code: Some(-32007),
            }
        );
        let got = events(&rx);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].0, "config.invalid");
        assert_eq!(
            got[0].1,
            json!({"path": path.display().to_string(), "line": line, "message": CONFIG_INVALID_MESSAGE})
        );
        // The daemon keeps serving what it had: the state and revision stay.
        let snapshot = config_get_on(&door).expect("get");
        assert_eq!((snapshot.state.as_str(), snapshot.revision), ("ok", 0));
    }

    #[test]
    fn a_stored_password_is_in_no_journal_no_debug_and_no_tracing_line() {
        let (door, f, _rx) = fixture_door();
        let password = SetPassword::new("work", SecretKind::Imap, SECRET);
        let debug = format!("{password:?} {password:#?}");
        assert!(!debug.contains(SECRET), "{debug}");
        assert!(debug.contains(REDACTED), "{debug}");

        let (stored, lines) = traced(|| config_set_password_on(&door, &password));
        let stored = stored.expect("stored");
        assert_eq!(
            stored,
            SecretStored {
                stored: true,
                account: "work".into(),
                kind: "imap".into(),
                key: "imap-password-work".into(),
                kinds: vec!["imap".into()],
                keys: vec!["imap-password-work".into()],
            }
        );
        assert!(
            lines.contains("stored the imap password of work"),
            "{lines}"
        );
        assert!(!lines.contains(SECRET), "{lines}");

        assert_eq!(
            f.password_writes(),
            vec![json!({"account": "work", "kind": "imap", "value": REDACTED})]
        );
        let calls = format!("{:?}", f.calls());
        assert!(calls.contains("config.set_password"), "{calls}");
        assert!(!calls.contains(SECRET), "{calls}");
    }

    #[test]
    fn a_refused_password_names_the_account_and_never_the_value() {
        let (door, f, _rx) = fixture_door();
        let password = SetPassword::new("nobody", SecretKind::Smtp, SECRET);
        let (err, lines) = traced(|| config_set_password_on(&door, &password));
        let err = err.expect_err("unknown account");
        assert!(
            matches!(
                err,
                GuiError::NotFound {
                    code: Some(-32005),
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(err.message(), "no account named nobody is configured");
        let serialised = serde_json::to_string(&err).expect("serialises");
        assert!(!serialised.contains(SECRET), "{serialised}");
        assert!(!format!("{err:?}").contains(SECRET));
        assert!(
            lines.contains("storing the smtp password of nobody failed"),
            "{lines}"
        );
        assert!(!lines.contains(SECRET), "{lines}");
        assert!(f.password_writes().is_empty());
    }
}
