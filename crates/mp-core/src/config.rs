use anyhow::{Context, Result};
use colored::*;
use log::debug;
use serde::Deserialize;
use simplelog::{format_description, ConfigBuilder, LevelFilter, WriteLogger};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::types::MailboxRole;

mod file_lock;
pub use file_lock::{ConfigFileLock, CONFIG_LOCK_FILE};

// ---------------------------------------------------------------------------
// Global config (loaded from ~/.config/mailypoppins/config.toml)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default, Clone)]
pub struct GlobalConfig {
    /// TUI color theme name. Built-ins: "mailypoppins" (the default) and
    /// "mailypoppins-light" (the Mac app's palettes), "catppuccin-mocha"
    /// (the TUI's original look), "catppuccin-latte", "tokyo-night",
    /// "terminal" (adapts to the terminal's own ANSI palette).
    /// Unknown names warn and fall back to the default. Read at TUI startup;
    /// a theme picked from the TUI's command palette is written back here by
    /// the TUI, under [`ConfigFileLock`] (PERSO-440). The daemon never reads
    /// it.
    #[serde(default)]
    pub theme: String,
    /// The TUI's icon set: "nerd" (the default) draws Nerd Font icons,
    /// "plain" draws their Unicode fallbacks for a terminal without a Nerd
    /// Font and leaves out an icon that has none (PERSO-429). Read once at
    /// startup; an unknown name warns and falls back to the default.
    #[serde(default)]
    pub glyphs: String,
    /// The TUI's system notifications for the new mail (PERSO-186) and the
    /// calendar reminders (PERSO-255) the daemon names it the presenter of,
    /// which it does when no desktop app is connected (macOS: `osascript`,
    /// Linux: `notify-send`; missing tools degrade silently). Opt-in: defaults
    /// to off. The desktop app does not read it. See `notify.rs` (#0009).
    #[serde(default)]
    pub notifications: bool,
    #[serde(default)]
    pub email: EmailSettings,
    /// Global retention defaults for the local cache. Every field is optional
    /// and falls back to the constants documented on [`RetentionPolicy`].
    #[serde(default)]
    pub retention: RetentionConfig,
    #[serde(default)]
    pub accounts: Vec<AccountConfig>,
    /// Where to store SMTP/IMAP passwords and Graph token caches.
    /// Default: "encrypted-file" (machine-bound). Opt-in: "keyring".
    #[serde(default)]
    pub secrets_backend: crate::secrets::SecretsBackendKind,
    /// Which accounts' drafts are snapshotted for the voice lane. See
    /// [`VoiceSnapshotsConfig`].
    #[serde(default)]
    pub voice_snapshots: VoiceSnapshotsConfig,
    /// The notes on mail (PERSO-315). See [`NotesConfig`].
    #[serde(default)]
    pub notes: NotesConfig,
    /// The coding agent the clients hand the notes to (PERSO-315). See
    /// [`AgentConfig`].
    #[serde(default)]
    pub agent: AgentConfig,
    /// How a mail's HTML is shown (PERSO-352). See [`ReaderConfig`].
    #[serde(default)]
    pub reader: ReaderConfig,
}

/// `[reader]`: how the HTML rendition of a mail is shown (PERSO-352).
///
/// `remote_images` lets the rendition load images over `https:`, which a
/// newsletter needs to show anything but empty boxes. Any `https:` host the
/// mail names may be asked, each request tells that host the time, the
/// reader's IP address and the User-Agent, and the mail's own CSS decides
/// when an image is fetched, so it can report the window size, the colour
/// scheme and a hover too; hence off unless the file turns it on. It chooses
/// the policy
/// [`crate::parse::inject_csp_meta`] writes into every rendition: a
/// message's, a draft's and a server-only search hit's. Scripts, remote
/// stylesheets, fonts, frames, forms and `http:` images stay blocked.
#[derive(Debug, Deserialize, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReaderConfig {
    #[serde(default)]
    pub remote_images: bool,
}

/// `[notes]`: the presets a note prompt offers (PERSO-315).
///
/// `presets` replaces the built-in list whole when it is set, since its order
/// is the order the prompt and the batch prompt list them in; the daemon
/// serves it as `note.presets`, and no client keeps a copy of its own.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
pub struct NotesConfig {
    #[serde(default = "default_note_presets")]
    pub presets: Vec<mp_protocol::note::NotePreset>,
}

impl Default for NotesConfig {
    fn default() -> Self {
        NotesConfig {
            presets: default_note_presets(),
        }
    }
}

/// The presets that ship built in, in prompt order.
pub fn default_note_presets() -> Vec<mp_protocol::note::NotePreset> {
    let preset = |key: &str, label: &str, needs_text: bool, instruction: &str| {
        mp_protocol::note::NotePreset {
            key: key.to_string(),
            label: label.to_string(),
            needs_text,
            instruction: instruction.to_string(),
        }
    };
    vec![
        preset(
            "r",
            "Reply",
            true,
            "Draft a reply in my voice from this gist.",
        ),
        preset(
            "d",
            "Decline",
            true,
            "Draft a polite refusal; use my reason if I gave one.",
        ),
        preset(
            "s",
            "Summarize",
            false,
            "Summarize in three lines: who, what is asked, by when. Post it as the result.",
        ),
        preset(
            "e",
            "Explain",
            false,
            "Explain the context from the vault and past mail: who this is, what came before. \
             Post it as the result.",
        ),
        preset(
            "p",
            "Review",
            false,
            "Review this draft before I approve it: spelling and grammar (fix them in the \
             draft), an attachment the text mentions but the draft lacks, a question from the \
             mail it answers that it leaves unanswered, wrong names or dates. Post what you \
             found as the result; change nothing beyond spelling and grammar.",
        ),
        preset(
            "t",
            "Task",
            false,
            "Turn this mail into a Plane task or a vault note, whichever fits; post the link \
             as the result.",
        ),
        preset(
            "f",
            "Forward",
            true,
            "Draft a forward to the person named, with a short cover line.",
        ),
    ]
}

/// Where a client opens the coding agent it hands the notes to (PERSO-315).
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AgentOpenIn {
    /// The first that applies: the Herdr app, a Herdr TUI pane, a tmux pane,
    /// a WezTerm pane, the terminal the TUI runs in.
    #[default]
    Auto,
    /// The Herdr desktop app (herdr-core, `$HC_TERMINAL_ID`): a pane split
    /// right of the TUI's, or a new tab of its space on a machine the app
    /// shows over ssh.
    HerdrApp,
    /// The Herdr TUI (`HERDR_ENV=1`): a pane split right of the TUI's.
    Herdr,
    Tmux,
    Wezterm,
    /// The terminal the TUI runs in, the TUI suspended until the agent exits.
    Terminal,
    /// The desktop app's terminal panel beside the reading pane.
    DesktopPanel,
    /// A detached `paseo run`.
    Paseo,
    /// No agent: the batch prompt is copied to the clipboard and no note is
    /// marked handed off.
    Clipboard,
}

/// `[agent]`: the coding agent a client hands the notes to (PERSO-315).
///
/// The clients read it, since starting the agent is the client's work: the
/// daemon only renders the batch prompt. A command is a program and its
/// arguments, in which `{batch}` is the file the client writes the batch
/// prompt to and `{date}` today's date; `[agent.commands]` adds commands to
/// the built-in `pi` and `claude`, or replaces them by name.
///
/// `[agent.tui]` and `[agent.desktop]` override the harness, `open_in` and
/// `cwd` for that client alone (PERSO-428); a client reads its settings
/// through [`AgentConfig::for_client`], and the CLI reads `[agent]` itself.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    /// The command `[agent.commands]` names to run: `harness` in the file,
    /// or `default`, its name before PERSO-428.
    #[serde(default = "default_agent", alias = "default")]
    pub harness: String,
    #[serde(default)]
    pub open_in: AgentOpenIn,
    /// The directory the agent starts in, `~` for the home directory.
    #[serde(default = "default_agent_cwd")]
    pub cwd: String,
    /// The configured commands, on top of [`default_agent_commands`].
    #[serde(default)]
    commands: std::collections::BTreeMap<String, Vec<String>>,
    /// `[agent.tui]`: what the TUI sets apart from `[agent]`.
    #[serde(default)]
    pub tui: Option<AgentOverride>,
    /// `[agent.desktop]`: what the desktop app sets apart from `[agent]`.
    #[serde(default)]
    pub desktop: Option<AgentOverride>,
}

/// `[agent.tui]` or `[agent.desktop]`: the `[agent]` fields one client sets
/// otherwise (PERSO-428); a field left out is `[agent]`'s.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq, Default)]
pub struct AgentOverride {
    #[serde(default, alias = "default")]
    pub harness: Option<String>,
    #[serde(default)]
    pub open_in: Option<AgentOpenIn>,
    #[serde(default)]
    pub cwd: Option<String>,
}

/// The client that reads `[agent]`, for [`AgentConfig::for_client`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentClient {
    Cli,
    Tui,
    Desktop,
}

impl Default for AgentConfig {
    fn default() -> Self {
        AgentConfig {
            harness: default_agent(),
            open_in: AgentOpenIn::default(),
            cwd: default_agent_cwd(),
            commands: std::collections::BTreeMap::new(),
            tui: None,
            desktop: None,
        }
    }
}

impl AgentConfig {
    /// The settings `client` runs with: `[agent]` with the client's override
    /// laid over it field by field, and no override left in it. The CLI has
    /// none, so it gets `[agent]` as written.
    pub fn for_client(&self, client: AgentClient) -> AgentConfig {
        let over = match client {
            AgentClient::Cli => None,
            AgentClient::Tui => self.tui.as_ref(),
            AgentClient::Desktop => self.desktop.as_ref(),
        }
        .cloned()
        .unwrap_or_default();
        AgentConfig {
            harness: over.harness.unwrap_or_else(|| self.harness.clone()),
            open_in: over.open_in.unwrap_or(self.open_in),
            cwd: over.cwd.unwrap_or_else(|| self.cwd.clone()),
            commands: self.commands.clone(),
            tui: None,
            desktop: None,
        }
    }

    /// Every command by name: the built-in ones, then the configured ones,
    /// which replace a built-in one of the same name.
    pub fn commands(&self) -> std::collections::BTreeMap<String, Vec<String>> {
        let mut commands = default_agent_commands();
        commands.extend(self.commands.clone());
        commands
    }

    /// The command [`AgentConfig::harness`] names, `None` when nothing does.
    pub fn default_command(&self) -> Option<Vec<String>> {
        self.commands().remove(&self.harness)
    }
}

fn default_agent() -> String {
    "pi".to_string()
}

fn default_agent_cwd() -> String {
    "~/pi-remote".to_string()
}

/// The agent commands that ship built in.
pub fn default_agent_commands() -> std::collections::BTreeMap<String, Vec<String>> {
    let words = |words: &[&str]| words.iter().map(|word| word.to_string()).collect();
    std::collections::BTreeMap::from([
        (
            "pi".to_string(),
            words(&[
                "pi",
                "--name",
                "mail notes {date}",
                "@{batch}",
                "Work through these notes.",
            ]),
        ),
        (
            "claude".to_string(),
            words(&["claude", "Work through the notes in {batch}."]),
        ),
    ])
}

/// `[voice_snapshots]`: the accounts whose drafts are snapshotted when mp
/// creates them and completed when mp sends them, so the draft as written can
/// be compared with what went out (the voice lane of the nightly reflection
/// loop; the files are `mailypoppins::voice_snapshot`'s).
///
/// `accounts` defaults to `["tum"]`, the absent table and the bare table
/// alike; `accounts = []` turns the snapshots off.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
pub struct VoiceSnapshotsConfig {
    #[serde(default = "default_voice_snapshot_accounts")]
    pub accounts: Vec<String>,
}

impl Default for VoiceSnapshotsConfig {
    fn default() -> Self {
        VoiceSnapshotsConfig {
            accounts: default_voice_snapshot_accounts(),
        }
    }
}

impl VoiceSnapshotsConfig {
    /// Whether the drafts of `account` are snapshotted.
    pub fn covers(&self, account: &str) -> bool {
        self.accounts.iter().any(|name| name == account)
    }
}

fn default_voice_snapshot_accounts() -> Vec<String> {
    vec!["tum".to_string()]
}

/// Authentication method for an account.
#[derive(Debug, Deserialize, Clone, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
pub enum AuthMethod {
    /// A password over IMAP and SMTP, for every server that takes one,
    /// on-premises Exchange included.
    #[default]
    Password,
    /// Microsoft 365 through Microsoft Graph, signed in with the device code
    /// flow and the app registration in `[accounts.oauth2]`.
    #[serde(rename = "graph")]
    Graph,
    /// `auth_method = "oauth2"`, the retired mode that signed in to Microsoft
    /// and then spoke IMAP and SMTP with XOAUTH2. Still read, so a config that
    /// names it loads and only that account fails, with
    /// [`retired_oauth2_message`] saying how to switch; nothing signs in this
    /// way any more.
    #[serde(rename = "oauth2")]
    RetiredOAuth2,
}

/// Why an account whose `auth_method` is the retired `"oauth2"` does not
/// load, and how to switch it.
pub fn retired_oauth2_message(account: &str) -> String {
    format!(
        "account {account:?} uses auth_method = \"oauth2\" (Microsoft sign-in over IMAP and SMTP), \
         which mailypoppins no longer supports. For Microsoft 365, set auth_method = \"graph\" \
         and run `{}`; for on-premises Exchange, \
         remove the auth_method line and store the password with \
         `{}`.",
        crate::mp_command::here(&["config", "oauth2-login", "--account", account]),
        crate::mp_command::here(&["config", "set-password", "--account", account])
    )
}

/// The app registration in `[accounts.oauth2]` (client_id + tenant_id for
/// Azure Entra ID), which a Graph account signs in with.
#[derive(Debug, Deserialize, Default, Clone)]
pub struct OAuth2Settings {
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub tenant_id: String,
}

/// Per-account configuration (one entry in `[[accounts]]`).
#[derive(Debug, Deserialize, Default, Clone)]
pub struct AccountConfig {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub default_from: String,
    #[serde(default)]
    pub auth_method: AuthMethod,
    #[serde(default)]
    pub oauth2: Option<OAuth2Settings>,
    #[serde(default)]
    pub smtp: SmtpSettings,
    #[serde(default)]
    pub imap: ImapSettings,
    #[serde(default)]
    pub mailboxes: MailboxesConfig,
    /// Legacy `[accounts.signatures.*]` tables (pre-#0107).
    ///
    /// Dead as a source of signatures: content lives in
    /// `config_dir()/signatures/<name>.md` and the per-account default in the
    /// app state file (see [`crate::signatures`]). It still deserializes so an
    /// untouched `config.toml` loads, and so
    /// [`crate::signatures::migrate_config_signatures`], the one legitimate
    /// reader, can copy the old values out. Nothing else may read it.
    #[serde(default)]
    pub signatures: SignaturesConfig,
    /// Per-account retention overrides. Unset fields inherit the global
    /// `[retention]` table, which itself falls back to the defaults.
    #[serde(default)]
    pub retention: RetentionConfig,
    /// Whether a sent message is copied into the server's Sent mailbox by this
    /// client. See [`SaveToSent`]; `auto` is almost always right.
    #[serde(default)]
    pub save_to_sent: SaveToSent,
    /// Commands the daemon runs when a matching message arrives in one of
    /// this account's mailboxes (`[[accounts.hooks]]`, #0135). See
    /// [`HookConfig`].
    #[serde(default)]
    pub hooks: Vec<HookConfig>,
    /// The drafts mirror (`[accounts.drafts]`, #0143). See [`DraftsConfig`].
    #[serde(default)]
    pub drafts: DraftsConfig,
    /// The notes sync (`[accounts.notes]`, PERSO-373). See
    /// [`AccountNotesConfig`].
    #[serde(default)]
    pub notes: AccountNotesConfig,
    /// `calendar_backend = "graph" | "ews" | "caldav" | "none"` (PERSO-200),
    /// set independently of the mail transport. Absent means the default
    /// [`AccountConfig::calendar_backend`] resolves; read it through that
    /// accessor, never this field.
    #[serde(default)]
    pub calendar_backend: Option<CalendarBackendKind>,
    /// `[accounts.ews]` (PERSO-256): where and as whom a
    /// `calendar_backend = "ews"` account reaches Exchange Web Services.
    /// Read through [`EwsLogin::of`], which checks it.
    #[serde(default)]
    pub ews: Option<EwsSettings>,
    /// `[accounts.caldav]` (PERSO-257): where and as whom a
    /// `calendar_backend = "caldav"` account reaches its CalDAV server.
    /// Read through [`CaldavLogin::of`], which checks it.
    #[serde(default)]
    pub caldav: Option<CaldavSettings>,
}

/// `[accounts.ews]` as written (PERSO-256): the endpoint, the login name and
/// which of the account's stored passwords the login uses, each needed
/// ([`EwsLogin::of`] refuses a table that lacks one), and the mailboxes whose
/// calendar the account reads as a delegate, which may be left out.
#[derive(Debug, Deserialize, Default, Clone, PartialEq, Eq)]
pub struct EwsSettings {
    /// The EWS URL, `https://mail.tum.de/ews/exchange.asmx` for TUM.
    #[serde(default)]
    pub endpoint: String,
    /// The login name, the bare TUM ID for TUM.
    #[serde(default)]
    pub username: String,
    /// The stored password the login uses, the one
    /// `mp config set-password imap|smtp` stored.
    #[serde(default)]
    pub password_from: Option<PasswordSource>,
    /// The addresses of other mailboxes whose calendar the account reads as
    /// a delegate (TUM's rooms), listed beside its own calendars.
    #[serde(default)]
    pub delegate_calendars: Vec<String>,
}

/// Which of the account's stored passwords a calendar login uses (EWS,
/// CalDAV).
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum PasswordSource {
    /// The IMAP password (`imap-password-<account>`).
    Imap,
    /// The SMTP password (`smtp-password-<account>`).
    Smtp,
}

impl PasswordSource {
    /// The value as the config file and `mp config set-password` spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            PasswordSource::Imap => "imap",
            PasswordSource::Smtp => "smtp",
        }
    }

    /// The secrets-store key of `account`'s password of this kind.
    pub fn secret_key(self, account: &str) -> String {
        format!("{}-password-{account}", self.as_str())
    }
}

/// An account's checked `[accounts.ews]`: the login an EWS calendar makes,
/// without its password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EwsLogin {
    /// The endpoint URL, an `https` URL with a host.
    pub endpoint: String,
    /// The endpoint's host, lowercase: the NTLM target name is
    /// `http/<host>`.
    pub host: String,
    pub username: String,
    pub password_from: PasswordSource,
    /// The delegate calendars' mailbox addresses, trimmed, each once
    /// whatever its case, in the order written.
    pub delegate_calendars: Vec<String>,
}

impl EwsLogin {
    /// The EWS login `account`'s `[accounts.ews]` names, or a sentence
    /// saying which field is missing or wrong. Reads no secret and makes no
    /// network call.
    pub fn of(account: &AccountConfig) -> Result<Self> {
        let at = format!(
            "account {:?}: calendar_backend = \"ews\" needs",
            account.name
        );
        let Some(settings) = account.ews.as_ref() else {
            anyhow::bail!("{at} an [accounts.ews] table with endpoint, username and password_from");
        };
        let endpoint = settings.endpoint.trim();
        if endpoint.is_empty() {
            anyhow::bail!(
                "{at} endpoint in [accounts.ews], the EWS URL \
                 (https://mail.tum.de/ews/exchange.asmx for TUM)"
            );
        }
        let host = reqwest::Url::parse(endpoint)
            .ok()
            .filter(|url| url.scheme() == "https")
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "account {:?}: endpoint {endpoint:?} in [accounts.ews] is not an https URL",
                    account.name
                )
            })?;
        let username = settings.username.trim();
        if username.is_empty() {
            anyhow::bail!("{at} username in [accounts.ews], the login name (the TUM ID for TUM)");
        }
        let Some(password_from) = settings.password_from else {
            anyhow::bail!(
                "{at} password_from in [accounts.ews], the stored password it logs in with: \
                 \"imap\" or \"smtp\""
            );
        };
        let mut delegate_calendars: Vec<String> = Vec::new();
        for entry in &settings.delegate_calendars {
            let address = entry.trim();
            if !address.contains('@') {
                anyhow::bail!(
                    "account {:?}: {entry:?} in delegate_calendars of [accounts.ews] is not a \
                     mail address",
                    account.name
                );
            }
            if !delegate_calendars
                .iter()
                .any(|known| known.eq_ignore_ascii_case(address))
            {
                delegate_calendars.push(address.to_string());
            }
        }
        Ok(EwsLogin {
            endpoint: endpoint.to_string(),
            host,
            username: username.to_string(),
            password_from,
            delegate_calendars,
        })
    }
}

/// `[accounts.caldav]` as written (PERSO-257): the URL discovery starts
/// from, the login name and which of the account's stored passwords the
/// login uses, each needed ([`CaldavLogin::of`] refuses a table that lacks
/// one).
#[derive(Debug, Deserialize, Default, Clone, PartialEq, Eq)]
pub struct CaldavSettings {
    /// The server, the principal or the calendar home, an `https` URL
    /// (`https://zimbra1.mail.ovh.net/` for OVH Zimbra), or an `http` one on
    /// this machine (`http://127.0.0.1:5232/` for Radicale).
    #[serde(default)]
    pub url: String,
    /// The login name, the mail address on most servers.
    #[serde(default)]
    pub username: String,
    /// The stored password the login uses, the one
    /// `mp config set-password imap|smtp` stored.
    #[serde(default)]
    pub password_from: Option<PasswordSource>,
}

/// An account's checked `[accounts.caldav]`: the login a CalDAV calendar
/// makes, without its password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaldavLogin {
    /// The URL discovery starts from, an `https` URL with a host, or an
    /// `http` one on a loopback host ([`is_loopback_host`]).
    pub url: String,
    /// The URL's host, lowercase.
    pub host: String,
    pub username: String,
    pub password_from: PasswordSource,
}

impl CaldavLogin {
    /// The CalDAV login `account`'s `[accounts.caldav]` names, or a sentence
    /// saying which field is missing or wrong. Reads no secret and makes no
    /// network call.
    pub fn of(account: &AccountConfig) -> Result<Self> {
        let at = format!(
            "account {:?}: calendar_backend = \"caldav\" needs",
            account.name
        );
        let Some(settings) = account.caldav.as_ref() else {
            anyhow::bail!("{at} an [accounts.caldav] table with url, username and password_from");
        };
        let url = settings.url.trim();
        if url.is_empty() {
            anyhow::bail!(
                "{at} url in [accounts.caldav], the CalDAV server, principal or calendar home \
                 (https://zimbra1.mail.ovh.net/ for OVH Zimbra)"
            );
        }
        // Plain http only to this machine (Radicale, DavMail), where the
        // password never leaves it.
        let host = reqwest::Url::parse(url)
            .ok()
            .and_then(|parsed| {
                let host = parsed.host_str()?.to_ascii_lowercase();
                let secure = parsed.scheme() == "https"
                    || (parsed.scheme() == "http" && is_loopback_host(&host));
                secure.then_some(host)
            })
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "account {:?}: url {url:?} in [accounts.caldav] is not an https URL, nor an \
                     http one on this machine (localhost, 127.0.0.1 or ::1)",
                    account.name
                )
            })?;
        let username = settings.username.trim();
        if username.is_empty() {
            anyhow::bail!(
                "{at} username in [accounts.caldav], the login name (the mail address on most \
                 servers)"
            );
        }
        let Some(password_from) = settings.password_from else {
            anyhow::bail!(
                "{at} password_from in [accounts.caldav], the stored password it logs in with: \
                 \"imap\" or \"smtp\""
            );
        };
        Ok(CaldavLogin {
            url: url.to_string(),
            host,
            username: username.to_string(),
            password_from,
        })
    }
}

/// Which server calendar an account reaches (PERSO-200,
/// `.agents/plans/calendar.md`, "Account setting").
///
/// The calendar backend is chosen per account and independently of the mail
/// transport: TUM keeps IMAP and SMTP for mail and reaches its calendar through
/// EWS. An account with no calendar backend keeps the iMIP path of
/// `.agents/plans/calendar-invites.md`.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CalendarBackendKind {
    /// Microsoft Graph, the default of an `auth_method = "graph"` account.
    Graph,
    /// Exchange Web Services on an on-premises Exchange (phase 3).
    Ews,
    /// Generic CalDAV with RFC 6638 scheduling (phase 4).
    Caldav,
    /// No server calendar: invitations go through iMIP mails.
    None,
}

impl CalendarBackendKind {
    /// The value as the config file spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            CalendarBackendKind::Graph => "graph",
            CalendarBackendKind::Ews => "ews",
            CalendarBackendKind::Caldav => "caldav",
            CalendarBackendKind::None => "none",
        }
    }
}

/// `[accounts.drafts]` (#0143): whether this account's drafts are mirrored to
/// its server Drafts folder, where Outlook, Apple Mail, the Proton app and mp
/// on another machine see them and edit them.
///
/// On by default, for IMAP and Graph accounts alike. `mirror = false` keeps
/// the account's drafts local-only, which is what an account whose server
/// mangles drafts wants.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
pub struct DraftsConfig {
    #[serde(default = "default_true")]
    pub mirror: bool,
}

impl Default for DraftsConfig {
    fn default() -> Self {
        DraftsConfig { mirror: true }
    }
}

/// `[accounts.notes]` (PERSO-373): whether this account's notes on mail sync
/// with mp on the other machine through a folder of the account's server.
///
/// On by default, for IMAP and Graph accounts alike. `sync = false` keeps
/// the account's notes on this machine.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
pub struct AccountNotesConfig {
    #[serde(default = "default_true")]
    pub sync: bool,
}

impl Default for AccountNotesConfig {
    fn default() -> Self {
        AccountNotesConfig { sync: true }
    }
}

/// One `[[accounts.hooks]]` entry (#0135): run `exec` once for every message
/// that arrives in `mailbox` after the hook was first seen and passes every
/// criterion of `match`.
///
/// The account is the table the entry sits in, so a hook cannot name an
/// account the file does not configure.
#[derive(Debug, Deserialize, Default, Clone, PartialEq)]
pub struct HookConfig {
    /// Unique within the account; the key of the hook's cursor, the name the
    /// log and `mp hooks` use.
    #[serde(default)]
    pub name: String,
    /// The mailbox watched, as a role (`inbox`) or a configured server name
    /// (`INBOX`). Defaults to the inbox.
    #[serde(default = "default_hook_mailbox")]
    pub mailbox: String,
    /// Every criterion given must pass; an absent one is not checked.
    #[serde(default, rename = "match")]
    pub criteria: HookMatch,
    /// The command and its arguments, run without a shell. The message travels
    /// as JSON on stdin.
    #[serde(default)]
    pub exec: Vec<String>,
    /// How long the command may run before it is killed.
    #[serde(default = "default_hook_timeout_secs")]
    pub timeout_secs: u64,
}

/// The `match` table of a hook.
#[derive(Debug, Deserialize, Default, Clone, PartialEq)]
pub struct HookMatch {
    /// The `From:` address must be one of these, case-insensitively, *and*
    /// the receiving server's own `Authentication-Results` must show a DKIM
    /// pass (or, with `accept_spf`, an SPF pass) for exactly that address's
    /// domain. Needs `authserv_id`.
    #[serde(default)]
    pub authenticated_from: Vec<String>,
    /// The authserv-id the receiving server stamps its
    /// `Authentication-Results` with (`mx.google.com` for Gmail). Only the
    /// topmost such header is read, and only when it carries this id.
    #[serde(default)]
    pub authserv_id: Option<String>,
    /// Also accept an SPF pass for the `From:` domain. Off by default: an SPF
    /// record that includes a shared platform (`spf.protection.outlook.com`,
    /// a newsletter service) lets every other customer of that platform pass
    /// SPF for the domain, where a DKIM signature needs the domain's own key.
    #[serde(default)]
    pub accept_spf: bool,
    /// At least one `To:`, `Cc:` or `Delivered-To:` address must be one of
    /// these, case-insensitively and with any `+tag` compared literally.
    #[serde(default)]
    pub to: Vec<String>,
    /// A regular expression the decoded subject must match.
    #[serde(default)]
    pub subject: Option<String>,
    /// Header name to a regular expression some value of that header must
    /// match.
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
}

impl HookMatch {
    /// True when no criterion is set, which [`validate_hooks`] refuses.
    pub fn is_empty(&self) -> bool {
        self.authenticated_from.is_empty()
            && self.to.is_empty()
            && self.subject.is_none()
            && self.headers.is_empty()
    }
}

fn default_hook_mailbox() -> String {
    "inbox".to_string()
}

/// A minute: long enough to save a message and hand it to another process,
/// short enough that a hung command does not hold the hooks behind it.
fn default_hook_timeout_secs() -> u64 {
    60
}

/// Refuse a hook the daemon could not run as written: a missing or duplicate
/// name, an empty `exec`, a regular expression that does not compile, a
/// sender check with no server to trust, or no criterion at all (a hook that
/// would fire on every message is far more likely a typo than a wish).
pub fn validate_hooks(config: &GlobalConfig) -> Result<()> {
    for account in &config.accounts {
        let mut seen: Vec<&str> = Vec::new();
        for hook in &account.hooks {
            let at = format!("account {:?}, hook {:?}", account.name, hook.name);
            let name = hook.name.as_str();
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            {
                anyhow::bail!("{at}: a hook name is non-empty and only letters, digits, - and _");
            }
            if seen.contains(&name) {
                anyhow::bail!("{at}: two hooks of one account share this name");
            }
            seen.push(name);
            if hook.exec.is_empty() || hook.exec[0].trim().is_empty() {
                anyhow::bail!("{at}: exec names no command");
            }
            if hook.timeout_secs == 0 {
                anyhow::bail!("{at}: timeout_secs is at least 1");
            }
            let criteria = &hook.criteria;
            if criteria.is_empty() {
                anyhow::bail!(
                    "{at}: match sets no criterion; set authenticated_from, to, subject or headers"
                );
            }
            if !criteria.authenticated_from.is_empty()
                && criteria
                    .authserv_id
                    .as_deref()
                    .is_none_or(|id| id.trim().is_empty())
            {
                anyhow::bail!(
                    "{at}: authenticated_from needs match.authserv_id, the id the receiving \
                     server stamps its Authentication-Results with (mx.google.com for Gmail)"
                );
            }
            if let Some(subject) = &criteria.subject {
                regex::Regex::new(subject)
                    .with_context(|| format!("{at}: match.subject is not a regular expression"))?;
            }
            for (header, pattern) in &criteria.headers {
                regex::Regex::new(pattern).with_context(|| {
                    format!("{at}: match.headers.{header} is not a regular expression")
                })?;
            }
        }
    }
    Ok(())
}

impl AccountConfig {
    /// Whether this account has no remote source at all: no IMAP host (nor the
    /// SMTP host [`ImapConfig::load`] falls back to) and no Graph.
    ///
    /// Such an account is legitimate: drafts are local files, so a config can
    /// hold an account that only ever writes them. The TUI already supports it
    /// (startup auto-fetch skips accounts with neither transport); `mp sync
    /// --all-accounts` used to count it as a failure and exit 1 forever.
    ///
    /// Configured-but-unusable is deliberately *not* local-only: an account
    /// with a host and a missing password must still be reported as a failure,
    /// which is why this reads the config rather than asking whether
    /// [`ImapConfig::load`] succeeds.
    pub fn is_local_only(&self) -> bool {
        self.auth_method != AuthMethod::Graph
            && self.imap.host.trim().is_empty()
            && self.smtp.host.trim().is_empty()
    }

    /// Whether this account's one server is its calendar's (PERSO-318): no
    /// mail source ([`Self::is_local_only`]) and a calendar backend, such as
    /// a calendar-only EWS account. The daemon gives it a store and a
    /// scheduled tick that syncs the calendar and runs no mail pass.
    pub fn syncs_only_a_calendar(&self) -> bool {
        self.is_local_only() && self.calendar_backend() != CalendarBackendKind::None
    }

    /// The account's own address, lowercased, the one notion of "own
    /// address" the config has.
    ///
    /// `default_from` is a config string a user is free to write as
    /// `Name <addr@host>`, and comparing that verbatim against a parsed header
    /// address never matched, so the user's own address stayed in their own
    /// contact corpus (#0067). Parse it the same way the headers are parsed and
    /// fall back to the raw string when it does not parse as an address.
    pub fn own_address(&self) -> String {
        let raw = self.default_from.trim();
        match mailparse::addrparse(raw).ok().and_then(|addrs| {
            addrs.iter().find_map(|info| match info {
                mailparse::MailAddr::Single(s) => Some(s.addr.clone()),
                mailparse::MailAddr::Group(g) => g.addrs.first().map(|s| s.addr.clone()),
            })
        }) {
            Some(addr) => addr.to_ascii_lowercase(),
            None => raw.to_ascii_lowercase(),
        }
    }

    /// Whether a `From:` header names this account's [own
    /// address](Self::own_address), compared case-insensitively on the address
    /// alone so the display name a client wrote does not matter (PERSO-179).
    ///
    /// An account with no `default_from` owns nothing, rather than every
    /// message with an empty `From:`.
    pub fn sends_as(&self, from: &str) -> bool {
        let own = self.own_address();
        !own.is_empty() && crate::parse::extract_email_address(from).to_ascii_lowercase() == own
    }

    /// The account's calendar backend: the configured `calendar_backend`, else
    /// Graph for an `auth_method = "graph"` account and none for every other
    /// (PERSO-200).
    pub fn calendar_backend(&self) -> CalendarBackendKind {
        self.calendar_backend.unwrap_or(match self.auth_method {
            AuthMethod::Graph => CalendarBackendKind::Graph,
            AuthMethod::Password | AuthMethod::RetiredOAuth2 => CalendarBackendKind::None,
        })
    }
}

/// Whether the client APPENDs its own copy of a sent message to the Sent
/// mailbox (#0037 item 5).
///
/// Getting this wrong costs duplicate Sent items, the Thunderbird bug 1427619
/// failure mode, so the default detects the account type instead of guessing a
/// fixed answer: Gmail, Microsoft Graph and Proton save the message themselves
/// on submission, generic IMAP does not.
#[derive(Debug, Deserialize, Default, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SaveToSent {
    /// Skip the APPEND for accounts whose server already saves the copy, keep
    /// it for everything else. See [`server_saves_to_sent`].
    #[default]
    Auto,
    /// Always APPEND, even when the server may also save a copy.
    Always,
    /// Never APPEND. The Sent mailbox is then entirely the server's business.
    Never,
}

#[derive(Debug, Deserialize, Clone)]
pub struct EmailSettings {
    #[serde(default = "default_font_family")]
    pub font_family: String,
    #[serde(default = "default_font_size")]
    pub font_size: String,
    #[serde(default = "default_true")]
    pub include_signature: bool,
    /// Seconds a send is held before it is handed to SMTP, so it can be
    /// undone in the TUI (#0090). Default 20; `0` sends immediately (opt-out).
    #[serde(default = "default_send_hold_secs")]
    pub send_hold_secs: u64,
}

impl Default for EmailSettings {
    fn default() -> Self {
        Self {
            font_family: default_font_family(),
            font_size: default_font_size(),
            include_signature: true,
            send_hold_secs: default_send_hold_secs(),
        }
    }
}

fn default_font_family() -> String {
    "Helvetica, Arial, sans-serif".to_string()
}

fn default_font_size() -> String {
    "16px".to_string()
}

fn default_true() -> bool {
    true
}

/// Default undo-send hold window (#0090): 20 seconds, the ticket's owner
/// decision. `0` in config opts out and sends immediately.
fn default_send_hold_secs() -> u64 {
    20
}

#[derive(Debug, Deserialize, Clone)]
pub struct SmtpSettings {
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_smtp_port")]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub accept_invalid_certs: bool,
}

/// Hand-written rather than derived, so an account with no `[accounts.smtp]`
/// table at all holds the same port as one whose table omits `port`. A derived
/// `Default` gives `0`, and the two readings of one omission may not differ.
impl Default for SmtpSettings {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: default_smtp_port(),
            username: String::new(),
            accept_invalid_certs: false,
        }
    }
}

fn default_smtp_port() -> u16 {
    465
}

#[derive(Debug, Deserialize, Clone)]
pub struct ImapSettings {
    #[serde(default)]
    pub host: String,
    #[serde(default = "default_imap_port")]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub accept_invalid_certs: bool,
    /// How many mailboxes a single sync fetches in parallel, each on its own
    /// IMAP connection (#0005). A sync SELECTs one mailbox per connection, so
    /// N mailboxes on one session cost N round-trips serially; N connections
    /// overlap the latency. Kept conservative because servers throttle
    /// concurrent connections, Gmail especially. Clamped to [1, 8] at load;
    /// 1 restores the old serial ordering (one session per mailbox, opened in turn).
    #[serde(default = "default_fetch_concurrency")]
    pub fetch_concurrency: usize,
    /// How long one sync pass of the account may spend on the network
    /// downloading message bodies, all its mailboxes together, before the
    /// mailbox it is in and every one after it stop and leave the rest for the
    /// next pass (#0113, PERSO-300). The budget is checked between body
    /// chunks, never inside one, so a chunk already asked for is always
    /// collected in full and a pass can overrun the budget by one chunk. The
    /// listings, which run before any body, and the ingest are not charged to
    /// it.
    ///
    /// A tick is serial across accounts and one slow download blocks every
    /// other account behind it: a 34 MB Sent mailbox took 160 seconds, which
    /// is 160 seconds in which nothing else syncs. The budget is the pass's
    /// rather than each mailbox's because the mailboxes download one after
    /// another, and a budget per mailbox let a pass catching up six of them
    /// spend six. Stopping early costs nothing but latency on the backlog,
    /// because a short pass already suspends the prune and resumes from its
    /// cursor.
    ///
    /// It bounds every tick of the account's runtime, which is also how the
    /// daemon runs a `mp sync` of the whole account while it is the account's
    /// engine; a full tick (`sync.full`) and a `mp sync -n` above the usual
    /// bound spend it slice after slice until they are complete, and a
    /// `mp sync --mailbox` or `--dry-run`, and an account's first sync, pass
    /// no budget. `0` means unbounded. Clamped to [0, 600] at load.
    #[serde(default = "default_body_fetch_deadline_secs")]
    pub body_fetch_deadline_secs: u64,
    /// How long the daemon lets this account go without a sync before it runs
    /// one on its own (#0134): a quick tick, measured from the end of the last
    /// tick of any origin, so a manual sync or one the watcher started pushes
    /// the next scheduled one back.
    ///
    /// The watcher only hears INBOX (IMAP IDLE), so this is what picks up
    /// changes in every other mailbox, retries queued work that backed off,
    /// and keeps a store fresh with no client open. `0` disables it; a value
    /// under [`MIN_SYNC_INTERVAL_SECS`] is raised to it
    /// ([`ImapSettings::sync_interval`]). Per account because the tick is per
    /// account, and changing it restarts only that account's runtime.
    #[serde(default = "default_sync_interval_secs")]
    pub sync_interval_secs: u64,
}

/// The shortest scheduled sync interval, in seconds: a quick tick opens IMAP
/// sessions to every configured mailbox, and a server that throttles
/// connections should not be asked more often than once a minute.
pub const MIN_SYNC_INTERVAL_SECS: u64 = 60;

impl ImapSettings {
    /// The scheduled sync interval, `None` when `sync_interval_secs` is `0`,
    /// and never under [`MIN_SYNC_INTERVAL_SECS`].
    pub fn sync_interval(&self) -> Option<std::time::Duration> {
        (self.sync_interval_secs > 0).then(|| {
            std::time::Duration::from_secs(self.sync_interval_secs.max(MIN_SYNC_INTERVAL_SECS))
        })
    }
}

/// As for [`SmtpSettings`]: an absent `[accounts.imap]` table and an empty one
/// must load to the same three defaults.
impl Default for ImapSettings {
    fn default() -> Self {
        Self {
            host: String::new(),
            port: default_imap_port(),
            username: String::new(),
            accept_invalid_certs: false,
            fetch_concurrency: default_fetch_concurrency(),
            body_fetch_deadline_secs: default_body_fetch_deadline_secs(),
            sync_interval_secs: default_sync_interval_secs(),
        }
    }
}

fn default_imap_port() -> u16 {
    993
}

/// The default per-account fetch fan-out. Four covers the usual inbox +
/// archive + sent (+ one extra) without opening more connections than a
/// throttling server tolerates.
fn default_fetch_concurrency() -> usize {
    4
}

/// The default per-mailbox body-fetch budget on a TUI tick. Thirty seconds is
/// long enough for an ordinary mailbox to finish in one pass and short enough
/// that a mailbox that cannot does not hold the tick.
fn default_body_fetch_deadline_secs() -> u64 {
    30
}

/// The default scheduled sync interval: fifteen minutes, often enough that a
/// change the watcher cannot see is not a day old, rare enough to cost a
/// server nothing it would notice.
fn default_sync_interval_secs() -> u64 {
    900
}

#[derive(Debug, Deserialize, Clone)]
pub struct MailboxMapping {
    pub server: String,
}

/// `[accounts.mailboxes]`: the folders an account pins, and the overrides of
/// what discovery decides about the rest (#0141).
///
/// The daemon lists every server folder and keeps it by a policy it derives
/// from the folder's role and a built-in exclude list; nothing here is needed
/// for a folder to sync. What config adds:
///
/// - `inbox`, `archive`, `sent` and every `extra` entry are pins: always
///   synced, whatever the server lists or marks, under the key they always
///   had, so an existing config keeps working unchanged;
/// - `drafts`, `trash` and `junk` name the folder holding that role when the
///   server marks none, and pin nothing;
/// - `override` entries change the policy of the folders a glob matches.
#[derive(Debug, Deserialize, Default, Clone)]
pub struct MailboxesConfig {
    #[serde(default)]
    pub inbox: Option<MailboxMapping>,
    #[serde(default)]
    pub archive: Option<MailboxMapping>,
    #[serde(default)]
    pub sent: Option<MailboxMapping>,
    #[serde(default)]
    pub drafts: Option<MailboxMapping>,
    #[serde(default)]
    pub trash: Option<MailboxMapping>,
    #[serde(default)]
    pub junk: Option<MailboxMapping>,
    #[serde(default)]
    pub extra: Option<Vec<MailboxMapping>>,
    /// `[[accounts.mailboxes.override]]`, in file order; the first entry whose
    /// glob matches a folder decides its policy.
    #[serde(default, rename = "override")]
    pub overrides: Vec<MailboxOverride>,
}

/// One `[[accounts.mailboxes.override]]` entry (#0141).
///
/// `match` is a glob over the server name, `*` standing for any run of
/// characters (the hierarchy delimiter included) and `?` for one, compared
/// case-insensitively; `policy` is `sync`, `status-only` or `ignore`.
#[derive(Debug, Deserialize, Clone, PartialEq, Eq)]
pub struct MailboxOverride {
    #[serde(rename = "match")]
    pub pattern: String,
    pub policy: FolderPolicy,
}

pub use mp_protocol::state::FolderPolicy;

/// Whether `name` matches the `*`/`?` glob `pattern`, case-insensitively
/// (#0141). Iterative with one backtrack point, so a pattern of many stars
/// costs a product of the two lengths at worst rather than an exponent.
pub fn glob_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == name[n]) {
            p += 1;
            n += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, n));
            p += 1;
        } else if let Some((sp, sn)) = star {
            p = sp + 1;
            n = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// Legacy signature tables (pre-#0107), read only by
/// [`crate::signatures::migrate_config_signatures`]. See the field docs on
/// [`AccountConfig::signatures`].
#[derive(Debug, Deserialize, Default, Clone)]
pub struct SignaturesConfig {
    #[serde(default)]
    pub default: Option<String>,
    #[serde(flatten)]
    pub entries: HashMap<String, SignatureEntry>,
}

/// One legacy named signature (pre-#0107): a Markdown snippet given either
/// inline via `text` or by a `path` to a Markdown/text file; `text` wins when
/// both are present. Both optional so a bare `[accounts.signatures.<name>]`
/// table degrades to "no signature" rather than failing the whole config parse
/// (#0099). Migration-only, like [`SignaturesConfig`].
#[derive(Debug, Deserialize, Default, Clone)]
pub struct SignatureEntry {
    #[serde(default)]
    pub name: Option<String>,
    /// Inline Markdown signature text.
    #[serde(default)]
    pub text: Option<String>,
    /// Path to a Markdown/text file holding the signature.
    #[serde(default)]
    pub path: Option<String>,
}

// ---------------------------------------------------------------------------
// Retention and disk budget (see .agents/plans/data-access-layer.md)
// ---------------------------------------------------------------------------
//
// The local store is a cache in front of the server, so evicting a body or an
// attachment is not deletion: the envelope row stays and the bytes can be
// re-materialised. That is what makes retention a safe, user-facing knob.
//
// This is the parsing and defaults surface. The eviction sweep that acts on
// these values lives in `crate::store::sweep` (#0060): it runs after every sync
// and via `mp util gc`. An evicted body comes back when its message is opened
// (PERSO-205, the daemon's `message.get`), and the sweep still guards against
// reclaiming more than half a store at once without `--force`.

/// Default metadata horizon: keep every envelope row, forever, so the message
/// list and search always render the full history. Envelopes are cheap.
pub const DEFAULT_METADATA_HORIZON_DAYS: u32 = 0;

/// Default body horizon: one year of full message bodies.
pub const DEFAULT_BODY_HORIZON_DAYS: u32 = 365;

/// Default attachment horizon: 90 days. Shorter than the body horizon because
/// attachments dominate disk use.
pub const DEFAULT_ATTACHMENT_HORIZON_DAYS: u32 = 90;

/// Default disk budget per account: 10 GB, a conservative cap that overrides
/// the horizons when the two disagree. Signed off with the #0060 retention
/// enforcement work (the pre-enforcement default was 5 GB, a number nothing
/// acted on); a per-account `max_disk_bytes` override still wins over it.
pub const DEFAULT_MAX_DISK_BYTES: u64 = 10_000_000_000;

/// Upper bound on any horizon: 36500 days (100 years). Larger values are a
/// typo, and `0` already means keep-all.
pub const MAX_HORIZON_DAYS: u32 = 36_500;

/// Lower bound on the disk budget: 10 MB. Below this the cache cannot hold a
/// useful working set and the evictor would thrash.
pub const MIN_MAX_DISK_BYTES: u64 = 10_000_000;

/// Upper bound on the disk budget: 1 TB.
pub const MAX_MAX_DISK_BYTES: u64 = 1_000_000_000_000;

/// Retention settings as written in the config file, global or per account.
///
/// Every field is optional so that an account can override one horizon without
/// restating the others; [`RetentionPolicy::resolve`] fills the gaps.
#[derive(Debug, Deserialize, Default, Clone, PartialEq, Eq)]
pub struct RetentionConfig {
    /// How far back to keep envelope rows, in days. `0` means keep all.
    #[serde(default)]
    pub metadata_horizon_days: Option<u32>,
    /// How far back to keep message bodies, in days. `0` means keep all.
    #[serde(default)]
    pub body_horizon_days: Option<u32>,
    /// How far back to keep attachment blobs, in days. `0` means keep all.
    #[serde(default)]
    pub attachment_horizon_days: Option<u32>,
    /// Disk budget for this account's store and blobs, in bytes.
    #[serde(default)]
    pub max_disk_bytes: Option<u64>,
}

/// A fully resolved retention policy: no optionals, every value validated.
///
/// The horizons express intent ("keep bodies for a year") and
/// `max_disk_bytes` is the hard cap that overrides them when the two disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionPolicy {
    pub metadata_horizon_days: u32,
    pub body_horizon_days: u32,
    pub attachment_horizon_days: u32,
    pub max_disk_bytes: u64,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            metadata_horizon_days: DEFAULT_METADATA_HORIZON_DAYS,
            body_horizon_days: DEFAULT_BODY_HORIZON_DAYS,
            attachment_horizon_days: DEFAULT_ATTACHMENT_HORIZON_DAYS,
            max_disk_bytes: DEFAULT_MAX_DISK_BYTES,
        }
    }
}

impl RetentionPolicy {
    /// Layer `account` over `global` over the defaults, field by field, then
    /// validate. An account that sets only `attachment_horizon_days` keeps the
    /// global (or default) value for everything else.
    pub fn resolve(global: &RetentionConfig, account: &RetentionConfig) -> Result<Self> {
        let defaults = Self::default();
        let policy = Self {
            metadata_horizon_days: account
                .metadata_horizon_days
                .or(global.metadata_horizon_days)
                .unwrap_or(defaults.metadata_horizon_days),
            body_horizon_days: account
                .body_horizon_days
                .or(global.body_horizon_days)
                .unwrap_or(defaults.body_horizon_days),
            attachment_horizon_days: account
                .attachment_horizon_days
                .or(global.attachment_horizon_days)
                .unwrap_or(defaults.attachment_horizon_days),
            max_disk_bytes: account
                .max_disk_bytes
                .or(global.max_disk_bytes)
                .unwrap_or(defaults.max_disk_bytes),
        };
        policy.validate()?;
        Ok(policy)
    }

    /// Reject values that cannot mean what the user typed, naming the field,
    /// the offending value and the allowed range.
    pub fn validate(&self) -> Result<()> {
        for (field, days) in [
            ("metadata_horizon_days", self.metadata_horizon_days),
            ("body_horizon_days", self.body_horizon_days),
            ("attachment_horizon_days", self.attachment_horizon_days),
        ] {
            if days > MAX_HORIZON_DAYS {
                return Err(anyhow::anyhow!(
                    "[retention] {field} = {days} is out of range: expected 0 to {MAX_HORIZON_DAYS} days \
                     (0 means keep everything)."
                ));
            }
        }
        if self.max_disk_bytes < MIN_MAX_DISK_BYTES || self.max_disk_bytes > MAX_MAX_DISK_BYTES {
            return Err(anyhow::anyhow!(
                "[retention] max_disk_bytes = {} is out of range: expected {} to {} bytes \
                 (10 MB to 1 TB).",
                self.max_disk_bytes,
                MIN_MAX_DISK_BYTES,
                MAX_MAX_DISK_BYTES
            ));
        }
        Ok(())
    }
}

/// The retention policy in force for one account: its own overrides layered
/// over the global `[retention]` table.
pub fn retention_for(config: &GlobalConfig, account: &AccountConfig) -> Result<RetentionPolicy> {
    RetentionPolicy::resolve(&config.retention, &account.retention)
        .with_context(|| format!("invalid retention config for account '{}'", account.name))
}

// ---------------------------------------------------------------------------
// Resolved runtime configs (include secrets from the secrets backend)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct SmtpConfig {
    /// The account this login is made for, which the daemon's list of
    /// refused logins keys a refused password by (PERSO-296).
    pub account: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub default_from: String,
    pub accept_invalid_certs: bool,
}

#[derive(Clone)]
pub struct ImapConfig {
    /// The account this login is made for, which the daemon's list of
    /// refused logins keys a refused password by (PERSO-296).
    pub account: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub accept_invalid_certs: bool,
    /// Parallel mailbox fetches per sync, clamped to [1, 8]. See
    /// [`ImapSettings::fetch_concurrency`].
    pub fetch_concurrency: usize,
    /// Body-fetch budget of one sync pass in seconds, all its mailboxes
    /// together, clamped to [0, 600]; 0 is unbounded. See
    /// [`ImapSettings::body_fetch_deadline_secs`] and
    /// [`ImapConfig::body_fetch_deadline`].
    pub body_fetch_deadline_secs: u64,
}

impl ImapConfig {
    /// The configured budget as a duration, or `None` for unbounded.
    ///
    /// `None` is also what the caller passes when the pass must not be cut
    /// short whatever the config says: the guarded pass of `mp sync --mailbox`,
    /// `mp sync --dry-run` and an account's first sync. A `mp sync` of the
    /// whole account runs as a tick of the account's runtime and carries the
    /// configured budget, a full one and a large `-n` once per slice.
    pub fn body_fetch_deadline(&self) -> Option<std::time::Duration> {
        (self.body_fetch_deadline_secs > 0)
            .then(|| std::time::Duration::from_secs(self.body_fetch_deadline_secs))
    }
}

/// Runtime config for Graph API accounts (no SMTP/IMAP needed).
#[derive(Clone)]
pub struct GraphConfig {
    pub client_id: String,
    pub tenant_id: String,
    pub username: String,
    pub account_name: String,
    /// The scopes the account's token is refreshed with
    /// ([`crate::oauth2::scopes_for`]).
    pub scopes: String,
}

impl GraphConfig {
    pub fn load(account: &AccountConfig) -> Result<Self> {
        let oauth2_settings = account.oauth2.as_ref().context(
            "Graph auth_method requires [accounts.oauth2] config with client_id and tenant_id",
        )?;
        if oauth2_settings.client_id.is_empty() || oauth2_settings.tenant_id.is_empty() {
            return Err(anyhow::anyhow!(
                "Graph auth_method requires non-empty client_id and tenant_id in [accounts.oauth2]"
            ));
        }
        let username = if !account.smtp.username.is_empty() {
            account.smtp.username.clone()
        } else {
            account.default_from.clone()
        };
        Ok(Self {
            client_id: oauth2_settings.client_id.clone(),
            tenant_id: oauth2_settings.tenant_id.clone(),
            username,
            account_name: account.name.clone(),
            scopes: crate::oauth2::scopes_for(account),
        })
    }
}

// ---------------------------------------------------------------------------
// Secrets backend (file-encrypted or keyring) -- see src/secrets.rs.
// ---------------------------------------------------------------------------
//
// `get_secret` / `set_secret` go through the process-wide backend selected
// by `GlobalConfig::secrets_backend`. Callers must call
// `init_secrets_backend()` once at startup.

// ---------------------------------------------------------------------------
// TLS certificate-validation opt-out guard
// ---------------------------------------------------------------------------

/// True if `host` is a loopback destination: `localhost`, 127.0.0.0/8 or ::1.
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Refuse to disable TLS certificate validation for non-loopback hosts.
///
/// `accept_invalid_certs` exists for Proton Mail Bridge, which always listens
/// on loopback with a self-signed cert. For any remote host, skipping cert
/// validation hands credentials to an active man-in-the-middle, so we refuse
/// instead of connecting insecurely.
pub fn ensure_invalid_certs_allowed(host: &str) -> Result<()> {
    if is_loopback_host(host) {
        return Ok(());
    }
    Err(anyhow::anyhow!(
        "accept_invalid_certs is enabled for non-loopback host '{}'. \
         Disabling TLS certificate validation for a remote server exposes your \
         credentials to man-in-the-middle attacks, so this is only allowed for \
         loopback hosts (localhost / 127.x.x.x / ::1), e.g. Proton Mail Bridge. \
         Remove `accept_invalid_certs = true` from this account in config.toml, \
         or reach the server through a loopback tunnel.",
        host
    ))
}

pub fn get_secret(key: &str) -> Result<String> {
    crate::secrets::get(key)
}

pub fn set_secret(key: &str, value: &str) -> Result<()> {
    crate::secrets::set(key, value)
}

/// Initialize the process-wide secrets backend from the loaded config.
/// Idempotent. Logs (does not fail) if config is unreadable -- callers can
/// still operate on a default `EncryptedFile` backend.
pub fn init_secrets_backend(
    config: &GlobalConfig,
) -> std::result::Result<(), crate::secrets::SecretsError> {
    crate::secrets::init(config.secrets_backend)
}

// ---------------------------------------------------------------------------
// Config loading
// ---------------------------------------------------------------------------

/// Environment variable overriding the config directory.
///
/// Mirrors `MAILYPOPPINS_DATA_DIR`, and is what test harnesses point at a
/// tempdir instead of writing into the real `$HOME`. Setting it also disables
/// [`migrate_legacy_config_dir`]: an explicit override names a location the
/// caller chose, and must never trigger a migration side effect.
pub const CONFIG_DIR_ENV: &str = "MAILYPOPPINS_CONFIG_DIR";

/// Environment variable overriding the data directory.
pub const DATA_DIR_ENV: &str = "MAILYPOPPINS_DATA_DIR";

/// The home a test process resolves under instead of the real one: this
/// thread's override, else the process's sandbox. Always `None` in a shipped
/// build and in a program that called [`use_real_directories`] (PERSO-410).
pub fn test_home() -> Option<PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    {
        test_env::effective_home()
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        None
    }
}

/// The home directory every `~` and home-relative default resolves against:
/// [`test_home`] in a test process, else the user's home as `dirs` finds it
/// (PERSO-410). Code outside this module calls this rather than
/// `dirs::home_dir`, so a test thread never reads or writes the real home.
pub fn home_dir() -> Option<PathBuf> {
    test_home().or_else(dirs::home_dir)
}

/// `path` with a leading `~` or `~/` replaced by [`home_dir`], as
/// `shellexpand::tilde` does against the real home: unchanged without a home,
/// with a home that is not UTF-8, and for `~user` (PERSO-410).
pub fn expand_tilde(path: &str) -> String {
    shellexpand::tilde_with_context(path, || {
        home_dir().and_then(|home| home.into_os_string().into_string().ok())
    })
    .into_owned()
}

/// The home the config and data resolvers build on: [`test_home`], else
/// `$HOME`, else the working directory.
fn env_home() -> PathBuf {
    test_home()
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".to_string())))
}

/// Declares this process a program a person runs, whose path resolvers answer
/// with the real home, config and data directories (PERSO-369).
///
/// A no-op in a shipped build. A build with `mp-core`'s `test-support`
/// feature is every test harness, but also every binary and example that
/// `cargo test` or `cargo run --example` builds, since both turn the
/// dev-dependencies on. In such a build a resolver with no thread-local
/// override answers with a per-process sandbox rather than the real home,
/// which is right for a harness and wrong for the `mp` an integration test
/// starts with a `HOME` of its own, or for a probe under `examples/` that
/// reads the real account. Every `fn main` in the workspace calls this first.
pub fn use_real_directories() {
    #[cfg(any(test, feature = "test-support"))]
    test_env::REAL_DIRECTORIES.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The pre-#0022 config directory, `~/.config/email`.
///
/// Only [`migrate_legacy_config_dir`] reads this. Nothing else may fall back to
/// it: a config that failed to move must fail loudly, not be quietly read from
/// the old place forever.
fn legacy_config_dir() -> PathBuf {
    env_home().join(".config").join("email")
}

/// Return the config directory: `$MAILYPOPPINS_CONFIG_DIR`, else
/// `~/.config/mailypoppins`, or `~/.config/mailypoppins/profiles/<name>` on a
/// profile (PERSO-176, [`crate::profile`]).
pub fn config_dir() -> PathBuf {
    if let Some(p) = config_dir_env() {
        if !p.is_empty() {
            return PathBuf::from(expand_tilde(&p));
        }
    }
    crate::profile::root_under(env_home().join(".config").join("mailypoppins"))
}

/// The value of `$MAILYPOPPINS_CONFIG_DIR`, through the test seam.
fn config_dir_env() -> Option<String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(v) = test_env::config_dir() {
        return v;
    }
    std::env::var(CONFIG_DIR_ENV).ok()
}

/// Return the path to the global config file: ~/.config/mailypoppins/config.toml
pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

/// Move a pre-#0022 `~/.config/email` directory to `~/.config/mailypoppins`,
/// once, at startup.
///
/// The "no migration paths until v1.0" invariant is scoped to data formats,
/// secret storage and wire protocols. This is a location change: not one byte
/// inside the directory is read or rewritten. A hard cut would instead cost the
/// user every stored SMTP/IMAP password and OAuth2 client id, which is a real
/// price for a cosmetic rename.
///
/// `fs::rename` is the whole operation, which is what makes it idempotent and
/// safe under two concurrent `mp` invocations: the second process either finds
/// the new directory already there and does nothing, or loses the rename race
/// and gets `ENOENT` because the old directory is already gone. Old-absent plus
/// new-present is success in both cases.
///
/// No copy fallback. Both paths sit under `~/.config`, so they are on one
/// filesystem in practice; a rename that fails anyway names both paths and the
/// exact `mv` to run.
pub fn migrate_legacy_config_dir() -> Result<()> {
    // The legacy directory is the default profile's, so a profile never
    // receives it (PERSO-176).
    if config_dir_env().is_some() || crate::profile::active().is_some() {
        return Ok(());
    }
    let old = legacy_config_dir();
    let new = config_dir();
    if new.exists() || !old.exists() {
        return Ok(());
    }
    if let Some(parent) = new.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "Failed to create config parent directory: {}",
                parent.display()
            )
        })?;
    }
    match fs::rename(&old, &new) {
        Ok(()) => {
            eprintln!(
                "{} Moved config directory {} -> {} (#0022)",
                "ℹ".blue(),
                old.display(),
                new.display(),
            );
            log::info!(
                "Moved legacy config directory {} to {}",
                old.display(),
                new.display()
            );
            warn_about_self_references(&new.join("config.toml"), &old, &new);
            Ok(())
        }
        // Lost the race with a concurrent `mp`: the other process did the move.
        Err(_) if new.is_dir() && !old.exists() => Ok(()),
        Err(e) => Err(anyhow::anyhow!(
            "Could not move the config directory {} to {}: {e}.\n\
             mailypoppins reads config and secrets from {} only. Move it by hand and re-run:\n\
             \x20 mv {} {}",
            old.display(),
            new.display(),
            new.display(),
            old.display(),
            new.display(),
        )),
    }
}

/// Point out config values that name the directory the move just emptied.
///
/// `fs::rename` moves the file but not the strings inside it, and a config may
/// well reference its own directory: a signature at
/// `~/.config/email/signatures/robin.md` resolves to nothing afterwards, and
/// [`resolve_signature_markdown`] answers a missing signature file with one
/// stderr line and an unsigned message. From the TUI that line goes nowhere, so
/// the break is silent, which is the only reason this warning is worth its lines.
///
/// It warns and rewrites nothing. `config.toml` is user-edited, and editing it
/// would turn a location change into a content migration of a file the user is
/// entitled to own. Warned once, here, at move time: the steady-state signal
/// stays [`resolve_signature_markdown`]'s own missing-file message.
fn warn_about_self_references(config_file: &Path, old_dir: &Path, new_dir: &Path) {
    let Ok(content) = fs::read_to_string(config_file) else {
        return;
    };
    // Both spellings a user could plausibly have written: the tilde form and
    // the expanded home path. Matched as a directory prefix, so an unrelated
    // string containing the words cannot trip it.
    let home = env_home();
    let tilde = |dir: &Path| match dir.strip_prefix(&home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => dir.display().to_string(),
    };
    let prefixes = vec![
        (tilde(old_dir), tilde(new_dir)),
        (old_dir.display().to_string(), new_dir.display().to_string()),
    ];

    let hits = self_referencing_values(&content, &prefixes);
    if hits.is_empty() {
        return;
    }
    eprintln!(
        "{} {} still names the old config directory. Nothing inside it was rewritten, so these need one manual edit:",
        "⚠".yellow(),
        config_file.display(),
    );
    for (key, old_value, new_value) in &hits {
        eprintln!("    {key} = \"{old_value}\"");
        eprintln!("      -> \"{new_value}\"");
    }
    log::warn!(
        "{} references the pre-#0022 config directory in {} value(s)",
        config_file.display(),
        hits.len()
    );
}

/// Find `key = "value"` lines whose value starts with one of `prefixes`,
/// returning the dotted key path, the old value and its replacement.
///
/// Split out from [`warn_about_self_references`] so the TOML walk is testable
/// without a filesystem.
fn self_referencing_values(
    content: &str,
    prefixes: &[(String, String)],
) -> Vec<(String, String, String)> {
    let mut table = String::new();
    let mut hits = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if let Some(header) = line.strip_prefix("[[").and_then(|l| l.strip_suffix("]]")) {
            table = header.trim().to_string();
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            table = header.trim().to_string();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        for (old, new) in prefixes {
            // Directory prefix, not substring: `<old>/...` or `<old>` exactly.
            let is_prefix = value == old
                || value
                    .strip_prefix(old.as_str())
                    .is_some_and(|rest| rest.starts_with('/'));
            if is_prefix {
                let key = key.trim();
                let dotted = if table.is_empty() {
                    key.to_string()
                } else {
                    format!("{table}.{key}")
                };
                hits.push((dotted, value.to_string(), value.replacen(old, new, 1)));
                break;
            }
        }
    }
    hits
}

/// Load the global config from ~/.config/mailypoppins/config.toml
///
/// Every [`config_warnings`] line goes to the log; a caller that owns a
/// terminal and wants them on stderr too uses
/// [`load_global_config_with_warnings`].
pub fn load_global_config() -> Result<GlobalConfig> {
    load_global_config_with_warnings().map(|(config, _)| config)
}

/// [`load_global_config`], also returning the [`config_warnings`] of the file:
/// keys the load ignored that are worth a line to the user, and that do not
/// stop the load.
pub fn load_global_config_with_warnings() -> Result<(GlobalConfig, Vec<String>)> {
    let path = config_path();
    if !path.exists() {
        return Err(anyhow::anyhow!(
            "Config file not found at {}. Run `mp config init` to create it.",
            path.display()
        ));
    }
    let content = fs::read_to_string(&path)
        .with_context(|| format!("Failed to read config file: {}", path.display()))?;
    let (config, warnings) = parse_global_config(&content, &path)?;
    for warning in &warnings {
        log::warn!("{}: {warning}", path.display());
    }
    debug!("Loaded global config from {}", path.display());
    Ok((config, warnings))
}

/// The configuration the document `content` holds and its
/// [`config_warnings`], checked as [`load_global_config`] checks the file;
/// `path` only names the file in a refusal. Nothing is read from disk and
/// nothing is logged, so a caller that holds the file's text and loads it
/// often decides from that very text, and says each warning once.
pub fn parse_global_config(content: &str, path: &Path) -> Result<(GlobalConfig, Vec<String>)> {
    reject_legacy_keys(content, path)?;
    let config: GlobalConfig = toml::from_str(content)
        .with_context(|| format!("Failed to parse config file: {}", path.display()))?;
    validate_retention(&config)
        .with_context(|| format!("Invalid config file: {}", path.display()))?;
    validate_account_names(&config)
        .with_context(|| format!("Invalid config file: {}", path.display()))?;
    validate_hooks(&config).with_context(|| format!("Invalid config file: {}", path.display()))?;
    validate_notes(&config).with_context(|| format!("Invalid config file: {}", path.display()))?;
    Ok((config, config_warnings(content)))
}

/// Non-fatal findings about a config document, one line each: every key the
/// typed load ignores, anywhere in the file, and every account that names the
/// retired `auth_method = "oauth2"`, which loads and never runs.
///
/// serde drops an unknown key without a word, so a typo (`[emial]`,
/// `sync_intervall_secs`) or a `[accounts.mailboxes.spesen]` table written
/// where a `[[accounts.mailboxes.extra]]` entry was meant loads cleanly and
/// does nothing; for the mailbox, `mp sync --mailbox Spesen` then reports the
/// account has no such mailbox and nothing points at the config (PERSO-118).
/// A warning rather than a refusal, because a config that loaded yesterday
/// must load today.
///
/// The keys are the ones `serde_ignored` sees the [`GlobalConfig`]
/// deserializer skip, so the list cannot drift from the types. A flattened map
/// (the legacy signature tables) consumes every key it is handed, so nothing
/// it accepts is reported.
///
/// A document that does not parse yields nothing: the parse error is the
/// caller's to report.
pub fn config_warnings(content: &str) -> Vec<String> {
    let mut ignored: Vec<Vec<KeyStep>> = Vec::new();
    let parsed: std::result::Result<GlobalConfig, _> =
        serde_ignored::deserialize(toml::Deserializer::new(content), |path| {
            ignored.push(key_steps(&path))
        });
    let Ok(config) = parsed else {
        return Vec::new();
    };
    let mut warnings: Vec<String> = ignored
        .iter()
        .map(|steps| ignored_key_warning(&config, steps))
        .collect();
    warnings.extend(
        config
            .accounts
            .iter()
            .filter(|account| account.auth_method == AuthMethod::RetiredOAuth2)
            .map(|account| retired_oauth2_message(&account.name)),
    );
    warnings
}

/// One step of the path to an ignored key: a table key or an array position.
enum KeyStep {
    Key(String),
    Index(usize),
}

/// The path `serde_ignored` reports, root first, without the steps an
/// `Option` or a newtype adds, which are not in the file.
fn key_steps(path: &serde_ignored::Path) -> Vec<KeyStep> {
    use serde_ignored::Path;
    let mut steps = Vec::new();
    let mut at = path;
    loop {
        at = match at {
            Path::Root => break,
            Path::Seq { parent, index } => {
                steps.push(KeyStep::Index(*index));
                parent
            }
            Path::Map { parent, key } => {
                steps.push(KeyStep::Key(key.clone()));
                parent
            }
            Path::Some { parent }
            | Path::NewtypeStruct { parent }
            | Path::NewtypeVariant { parent } => parent,
        };
    }
    steps.reverse();
    steps
}

/// The warning for one ignored key. Under `[[accounts]]` the array position
/// becomes the account's name, and a key straight under `mailboxes` gets the
/// hint the ticket was about, since that is where a folder meant for `extra`
/// lands.
fn ignored_key_warning(config: &GlobalConfig, steps: &[KeyStep]) -> String {
    let (account, rest) = match steps {
        [KeyStep::Key(accounts), KeyStep::Index(index), rest @ ..] if accounts == "accounts" => {
            let name = config
                .accounts
                .get(*index)
                .map(|account| account.name.as_str())
                .filter(|name| !name.is_empty())
                .map(|name| format!("account {name:?}: "))
                .unwrap_or_else(|| format!("account #{}: ", index + 1));
            (Some(name), rest)
        }
        _ => (None, steps),
    };
    let prefix = account.as_deref().unwrap_or_default();
    if let (Some(_), [KeyStep::Key(mailboxes), KeyStep::Key(key)]) = (&account, rest) {
        if mailboxes == "mailboxes" {
            return format!(
                "{prefix}unknown mailbox key `accounts.mailboxes.{key}` is ignored; \
                 the mailbox roles are inbox, archive, sent, drafts, trash and junk, \
                 every other server folder is found without a config entry, and one \
                 is pinned with a `[[accounts.mailboxes.extra]]` entry with `server = \"...\"`"
            );
        }
    }
    // The key as a TOML table path, with the entry of an inner array of
    // tables (`[[accounts.hooks]]`) named in words after it.
    let mut key = String::from(if account.is_some() { "accounts" } else { "" });
    let mut entries = Vec::new();
    for step in rest {
        match step {
            KeyStep::Key(name) => {
                if !key.is_empty() {
                    key.push('.');
                }
                key.push_str(name);
            }
            KeyStep::Index(index) => entries.push(format!("entry {} of `{key}`", index + 1)),
        }
    }
    let entries = if entries.is_empty() {
        String::new()
    } else {
        format!(" ({})", entries.join(", "))
    };
    format!("{prefix}unknown key `{key}`{entries} is ignored")
}

/// Refuse a `[notes]` preset a prompt could not offer, and an `[agent]`
/// harness, its own or an override's (PERSO-428), that names no command
/// (PERSO-315): a key is one character other
/// than a space, no two presets share one, and a label and an instruction
/// are never empty; a command names a program.
pub fn validate_notes(config: &GlobalConfig) -> Result<()> {
    let mut seen: Vec<&str> = Vec::new();
    for (index, preset) in config.notes.presets.iter().enumerate() {
        let at = format!("notes.presets entry {}", index + 1);
        let key = preset.key.as_str();
        if key.chars().count() != 1 || key.trim().is_empty() {
            anyhow::bail!("{at}: key {key:?} is one character other than a space");
        }
        if seen.contains(&key) {
            anyhow::bail!("{at}: two presets share the key {key:?}");
        }
        seen.push(key);
        if preset.label.trim().is_empty() {
            anyhow::bail!("{at}: label is empty");
        }
        if preset.instruction.trim().is_empty() {
            anyhow::bail!("{at}: instruction is empty");
        }
    }
    let commands = config.agent.commands();
    for (name, command) in &commands {
        if command
            .first()
            .is_none_or(|program| program.trim().is_empty())
        {
            anyhow::bail!("agent.commands.{name} names no program");
        }
    }
    let overrides = [
        ("agent.tui.harness", &config.agent.tui),
        ("agent.desktop.harness", &config.agent.desktop),
    ];
    let harnesses = overrides
        .into_iter()
        .filter_map(|(key, over)| Some((key, over.as_ref()?.harness.as_ref()?)));
    for (key, harness) in std::iter::once(("agent.harness", &config.agent.harness)).chain(harnesses)
    {
        if !commands.contains_key(harness) {
            anyhow::bail!(
                "{key} is {harness:?}, which no command names; the commands are {}",
                commands.keys().cloned().collect::<Vec<_>>().join(", ")
            );
        }
    }
    Ok(())
}

/// Reject out-of-range retention values at load time rather than at the first
/// eviction pass. The global table is checked on its own so a config with no
/// accounts still fails loudly.
pub fn validate_retention(config: &GlobalConfig) -> Result<()> {
    RetentionPolicy::resolve(&config.retention, &RetentionConfig::default())?;
    for account in &config.accounts {
        retention_for(config, account)?;
    }
    Ok(())
}

/// Refuse an account name that cannot be a directory of its own: every
/// account's data lives under a directory named after it, so an empty name,
/// a path separator, NUL, `.` or `..` would land it on another account's or
/// outside the data root, and two names that differ only in case share one
/// directory on a case-insensitive filesystem.
pub fn validate_account_names(config: &GlobalConfig) -> Result<()> {
    let mut seen: Vec<(String, &str)> = Vec::new();
    for account in &config.accounts {
        let name = account.name.as_str();
        if name.is_empty() {
            anyhow::bail!("an account has an empty name");
        }
        if name.contains(['/', '\\', '\0']) {
            anyhow::bail!("account name {name:?} contains a path separator or NUL");
        }
        if name == "." || name == ".." {
            anyhow::bail!("account name {name:?} is not a directory name");
        }
        let folded = name.to_lowercase();
        if let Some((_, first)) = seen.iter().find(|(key, _)| *key == folded) {
            anyhow::bail!(
                "account name {name:?} duplicates account {first:?} (names are compared case-insensitively)"
            );
        }
        seen.push((folded, name));
    }
    Ok(())
}

/// Refuse to parse legacy configs containing `[accounts.directories]` or
/// per-mailbox `local = "..."` keys. Per the v1.0 "no migrations" invariant,
/// fail loud and instruct the user to re-run `mp config init`.
pub fn reject_legacy_keys(content: &str, path: &Path) -> Result<()> {
    let mut hits: Vec<&'static str> = Vec::new();
    if content.contains("[accounts.directories]") || content.contains("[directories]") {
        hits.push("[accounts.directories] / [directories]");
    }
    // Per-mailbox `local = "..."`. Be conservative: only flag when both
    // `server = ` and `local = ` appear in the file, to avoid false positives
    // on unrelated keys.
    let local_count = content.matches("local = ").count();
    let server_count = content.matches("server = ").count();
    if local_count > 0 && server_count > 0 {
        hits.push("per-mailbox `local = \"...\"`");
    }
    if !hits.is_empty() {
        return Err(anyhow::anyhow!(
            "Config at {} uses removed keys: {}.\n\
             Mail data now lives under `mailypoppins_data_dir()` (e.g. ~/Library/Application Support/mailypoppins on macOS).\n\
             Per the v1.0 \"no migrations\" policy, please re-run `mp config init` to regenerate the config.",
            path.display(),
            hits.join(", "),
        ));
    }
    Ok(())
}

/// Build SmtpConfig from AccountConfig + secrets-backend password
impl SmtpConfig {
    pub fn load(account: &AccountConfig) -> Result<Self> {
        match account.auth_method {
            AuthMethod::Password => {}
            AuthMethod::Graph => {
                return Err(anyhow::anyhow!(
                    "Graph accounts use Microsoft Graph API, not SMTP"
                ))
            }
            AuthMethod::RetiredOAuth2 => {
                return Err(anyhow::anyhow!(retired_oauth2_message(&account.name)))
            }
        }
        let password = get_secret(&format!("smtp-password-{}", account.name))?;
        let ServerLogin {
            account: _,
            host,
            port,
            username,
        } = ServerLogin::smtp(account);
        Ok(Self {
            account: account.name.clone(),
            host,
            port,
            username,
            password,
            default_from: account.default_from.clone(),
            accept_invalid_certs: account.smtp.accept_invalid_certs,
        })
    }

    /// The server and user this configuration logs in as.
    pub fn login(&self) -> ServerLogin {
        ServerLogin {
            account: self.account.clone(),
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
        }
    }
}

/// The IMAP password the IMAP login of the account named `account` dials
/// with: [`ImapConfig::load`]'s, falling back to the SMTP one.
pub fn imap_password_of(account: &str) -> Result<String> {
    imap_password(account, get_secret)
}

/// The IMAP password of `account`, falling back to the SMTP one, read through
/// `get`.
///
/// When neither is stored the error says so of both and names the IMAP
/// command, rather than reporting the SMTP key the fallback looked up last
/// (PERSO-199). A backend that failed rather than missed a password is
/// reported as itself, whichever of the two reads it failed.
fn imap_password(account: &str, get: impl Fn(&str) -> Result<String>) -> Result<String> {
    use crate::secrets::{is_missing, MissingSecret};
    let imap_key = format!("imap-password-{account}");
    let imap_error = match get(&imap_key) {
        Ok(password) => return Ok(password),
        Err(e) => e,
    };
    match get(&format!("smtp-password-{account}")) {
        Ok(password) => Ok(password),
        Err(_) if !is_missing(&imap_error) => Err(imap_error),
        Err(smtp_error) if !is_missing(&smtp_error) => Err(smtp_error),
        Err(_) => {
            let missing = imap_error
                .downcast::<MissingSecret>()
                .expect("a missing password, by the guard above");
            Err(anyhow::Error::new(missing.with_no_smtp_fallback()))
        }
    }
}

/// Build ImapConfig from AccountConfig + secrets-backend password (with SMTP fallback)
impl ImapConfig {
    pub fn load(account: &AccountConfig) -> Result<Self> {
        match account.auth_method {
            AuthMethod::Password => {}
            AuthMethod::Graph => {
                return Err(anyhow::anyhow!(
                    "Graph accounts use Microsoft Graph API, not IMAP"
                ))
            }
            AuthMethod::RetiredOAuth2 => {
                return Err(anyhow::anyhow!(retired_oauth2_message(&account.name)))
            }
        }

        let password = imap_password(&account.name, get_secret)?;

        let ServerLogin {
            account: _,
            host,
            port,
            username,
        } = ServerLogin::imap(account);
        Ok(Self {
            account: account.name.clone(),
            host,
            port,
            username,
            password,
            accept_invalid_certs: account.imap.accept_invalid_certs,
            fetch_concurrency: account.imap.fetch_concurrency.clamp(1, 8),
            body_fetch_deadline_secs: account.imap.body_fetch_deadline_secs.min(600),
        })
    }

    /// The server and user this configuration logs in as.
    pub fn login(&self) -> ServerLogin {
        ServerLogin {
            account: self.account.clone(),
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
        }
    }
}

/// The account, server and user an account's IMAP or SMTP login goes to,
/// without the password: what the daemon's list of refused logins is looked
/// up by from a place that reads no secret, the health check and
/// `account.credentials` (PERSO-296).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ServerLogin {
    /// The configured account the login is made for.
    pub account: String,
    pub host: String,
    pub port: u16,
    pub username: String,
}

impl ServerLogin {
    /// The login [`ImapConfig::load`] makes for `account`: the username and
    /// the host each fall back to the SMTP one when the IMAP one is empty.
    pub fn imap(account: &AccountConfig) -> Self {
        let pick = |imap: &str, smtp: &str| if imap.is_empty() { smtp } else { imap }.to_string();
        Self {
            account: account.name.clone(),
            host: pick(&account.imap.host, &account.smtp.host),
            port: account.imap.port,
            username: pick(&account.imap.username, &account.smtp.username),
        }
    }

    /// The login [`SmtpConfig::load`] makes for `account`.
    pub fn smtp(account: &AccountConfig) -> Self {
        Self {
            account: account.name.clone(),
            host: account.smtp.host.clone(),
            port: account.smtp.port,
            username: account.smtp.username.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// App-managed data directory (replaces user-configurable [accounts.directories])
// ---------------------------------------------------------------------------
//
// Layout under <data_dir>:
//
//   accounts/<account>/{inbox,archive,sent,drafts,<extra_slug>}/
//   accounts/<account>/contacts-cache.json
//   voice-snapshots/<account>/<draft-id>.json
//   tokens/<account>.enc
//   logs/mailypoppins-YYYY-MM-DD.log
//
// `<data_dir>` defaults to the OS-conventional app data directory:
//   - macOS:  ~/Library/Application Support/mailypoppins
//   - Linux:  $XDG_DATA_HOME/mailypoppins  (default ~/.local/share/mailypoppins)
//
// Override with the `MAILYPOPPINS_DATA_DIR` env var (for tests, or for power
// users running mailypoppins from a portable location). A profile
// (`MAILYPOPPINS_PROFILE`, PERSO-176) moves the default to
// `<data_dir>/profiles/<name>`.

/// Thread-local overrides for the process-global inputs the path resolvers
/// read (#0077).
///
/// `std::env::set_var` mutates the process environment, which every other test
/// thread is concurrently reading through `getenv` (`tempfile::tempdir()` reads
/// `$TMPDIR`, `dirs::data_dir()` reads `$HOME`, every `config::` path helper
/// read `$MAILYPOPPINS_DATA_DIR`). That is a data race on `environ` in a
/// multi-threaded process -- unsound, not merely unsynchronised -- and it is
/// what produced the one-off failures in #0077. A crate-wide mutex only
/// serialises the *writers*; the readers never took it.
///
/// A thread-local override removes the shared state instead of guarding it:
/// libtest runs each test on its own thread, so a fixture's value is invisible
/// to every other test, no lock is needed, and tests stay parallel.
///
/// A thread with no override of its own, such as a `spawn_blocking` worker or
/// a thread the code under test starts, resolves under `sandbox_home`
/// rather than the real `$HOME` (PERSO-369), unless the process is a program
/// that called [`crate::config::use_real_directories`]. The process environment's
/// `MAILYPOPPINS_DATA_DIR` and `MAILYPOPPINS_CONFIG_DIR` still win over the
/// sandbox, as the tests that set them for a whole binary rely on.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_env {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    /// Set by [`super::use_real_directories`], once, at a program's start.
    pub(super) static REAL_DIRECTORIES: AtomicBool = AtomicBool::new(false);

    /// How old another run's root must be before [`run_root`] removes it.
    pub const STALE_RUN_AGE: Duration = Duration::from_secs(24 * 60 * 60);

    /// This test process's own directory, `<tmp>/mailypoppins-tests/<pid>-<start>`
    /// with `<start>` the nanoseconds since the epoch at first use, so a run
    /// that gets the pid of an earlier one never sees its files (PERSO-410).
    /// Holds [`sandbox_home`] and every [`crate::parse::test_temp_root`].
    ///
    /// Created at first use, which also removes the runs under the same parent
    /// older than [`STALE_RUN_AGE`]: a run cannot remove its own directory, as
    /// libtest exits without unwinding a static, and another thread may still
    /// be reading under it.
    pub fn run_root() -> PathBuf {
        static ROOT: OnceLock<PathBuf> = OnceLock::new();
        ROOT.get_or_init(|| {
            let parent = std::env::temp_dir().join("mailypoppins-tests");
            let now = SystemTime::now();
            let root = parent.join(run_dir_name(std::process::id(), now));
            prune_stale_runs(&parent, &root, now);
            std::fs::create_dir_all(&root).expect("test run root");
            root
        })
        .clone()
    }

    /// The name of a run's directory under `mailypoppins-tests/`.
    pub fn run_dir_name(pid: u32, started: SystemTime) -> String {
        let nanos = started
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        format!("{pid}-{nanos}")
    }

    /// Removes every directory under `parent` but `keep` in which nothing
    /// changed for more than [`STALE_RUN_AGE`] before `now`, judged by the
    /// newest modification time of the directory and the entries in it: a
    /// live run's root changes only when a new thread directory appears,
    /// while its threads keep writing into theirs. Best effort: a directory
    /// another process is removing, or one this user cannot remove, is left
    /// alone.
    pub fn prune_stale_runs(parent: &Path, keep: &Path, now: SystemTime) {
        let Ok(entries) = std::fs::read_dir(parent) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path == keep {
                continue;
            }
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            let newest = std::fs::read_dir(&path)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|child| child.metadata().ok()?.modified().ok())
                .chain(meta.modified().ok())
                .max();
            let stale = newest
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age > STALE_RUN_AGE);
            if stale {
                let _ = std::fs::remove_dir_all(&path);
            }
        }
    }

    /// The home every thread without an override resolves under in a test
    /// process: `sandbox-home` under [`run_root`]. `None` in a program.
    ///
    /// One per process rather than per thread, so a test's worker threads
    /// agree with each other on where a file is. Created with the run root,
    /// as a hook started from a test runs in it.
    pub fn sandbox_home() -> Option<PathBuf> {
        if REAL_DIRECTORIES.load(Ordering::Relaxed) {
            return None;
        }
        static SANDBOX: OnceLock<PathBuf> = OnceLock::new();
        let home = SANDBOX.get_or_init(|| {
            let home = run_root().join("sandbox-home");
            std::fs::create_dir_all(&home).expect("test sandbox home");
            home
        });
        Some(home.clone())
    }

    /// The home the resolvers use: this thread's override, else the
    /// process's sandbox, else `None` for the real `$HOME`.
    pub fn effective_home() -> Option<PathBuf> {
        home().or_else(sandbox_home)
    }

    thread_local! {
        static DATA_DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
        static HOME: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
        /// `None` = no override (read the real env); `Some(v)` = override,
        /// where `v` is `None` for "explicitly unset".
        static CONFIG_DIR: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
        /// `$MAILYPOPPINS_PROFILE`, with the same three states.
        static PROFILE: RefCell<Option<Option<String>>> = const { RefCell::new(None) };
    }

    pub fn profile() -> Option<Option<String>> {
        PROFILE.with(|c| c.borrow().clone())
    }

    /// Sets `$MAILYPOPPINS_PROFILE` (`None` = unset) for this thread,
    /// restoring the previous override on drop.
    pub struct ProfileOverride {
        previous: Option<Option<String>>,
    }

    impl ProfileOverride {
        pub fn set(value: Option<&str>) -> Self {
            let value = value.map(str::to_string);
            let previous = PROFILE.with(|c| c.borrow_mut().replace(value));
            Self { previous }
        }
    }

    impl Drop for ProfileOverride {
        fn drop(&mut self) {
            let previous = self.previous.take();
            PROFILE.with(|c| *c.borrow_mut() = previous);
        }
    }

    pub fn data_dir() -> Option<PathBuf> {
        DATA_DIR.with(|c| c.borrow().clone())
    }

    pub fn home() -> Option<PathBuf> {
        HOME.with(|c| c.borrow().clone())
    }

    pub fn config_dir() -> Option<Option<String>> {
        CONFIG_DIR.with(|c| c.borrow().clone())
    }

    /// Points the data dir at `path` for this thread, restoring the previous
    /// override on drop.
    pub struct DataDirOverride {
        previous: Option<PathBuf>,
    }

    impl DataDirOverride {
        pub fn set(path: impl Into<PathBuf>) -> Self {
            let previous = DATA_DIR.with(|c| c.borrow_mut().replace(path.into()));
            Self { previous }
        }
    }

    impl Drop for DataDirOverride {
        fn drop(&mut self) {
            let previous = self.previous.take();
            DATA_DIR.with(|c| *c.borrow_mut() = previous);
        }
    }

    /// A tempdir the data dir points at for the lifetime of the value.
    ///
    /// The override is dropped before the directory is removed, so nothing
    /// resolves into a tree that is going away.
    pub struct TestDataDir {
        _override: DataDirOverride,
        _dir: tempfile::TempDir,
    }

    impl TestDataDir {
        // A `Default` would be a second way to arm a thread-local override, and
        // the lint only fires at all because the boundary made this `pub`.
        #[allow(clippy::new_without_default)]
        pub fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            Self {
                _override: DataDirOverride::set(dir.path()),
                _dir: dir,
            }
        }
    }

    /// Points `$HOME` at `home` and clears `$MAILYPOPPINS_CONFIG_DIR`, for
    /// this thread only.
    pub struct ConfigDirOverride {
        prev_home: Option<PathBuf>,
        prev_config: Option<Option<String>>,
    }

    impl ConfigDirOverride {
        pub fn new(home: &Path) -> Self {
            let prev_home = HOME.with(|c| c.borrow_mut().replace(home.to_path_buf()));
            let prev_config = CONFIG_DIR.with(|c| c.borrow_mut().replace(None));
            Self {
                prev_home,
                prev_config,
            }
        }

        /// Set `$MAILYPOPPINS_CONFIG_DIR` to `value` for this thread.
        pub fn set_config_dir(&self, value: &Path) {
            let value = value.to_string_lossy().into_owned();
            CONFIG_DIR.with(|c| *c.borrow_mut() = Some(Some(value)));
        }
    }

    impl Drop for ConfigDirOverride {
        fn drop(&mut self) {
            let prev_home = self.prev_home.take();
            let prev_config = self.prev_config.clone();
            HOME.with(|c| *c.borrow_mut() = prev_home);
            CONFIG_DIR.with(|c| *c.borrow_mut() = prev_config);
        }
    }
}

/// Root data directory for all app-owned files.
pub fn mailypoppins_data_dir() -> PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(p) = test_env::data_dir() {
        return p;
    }
    data_dir_from(std::env::var(DATA_DIR_ENV).ok(), default_data_dir())
}

/// The platform's data directory for mailypoppins, before
/// `$MAILYPOPPINS_DATA_DIR` and the profile. In a test process it lies under
/// the thread's home override or the sandbox instead, since `dirs` reads the
/// real `$HOME` (PERSO-369).
fn default_data_dir() -> PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(home) = test_env::effective_home() {
        return home.join(".local/share/mailypoppins");
    }
    dirs::data_dir()
        .map(|d| d.join("mailypoppins"))
        .unwrap_or_else(|| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
            PathBuf::from(home).join(".local/share/mailypoppins")
        })
}

/// The data directory from `$MAILYPOPPINS_DATA_DIR`'s value and the platform
/// default `base`, which a profile moves to `base/profiles/<name>`
/// (PERSO-176).
fn data_dir_from(explicit: Option<String>, base: PathBuf) -> PathBuf {
    if let Some(p) = explicit {
        if !p.is_empty() {
            return PathBuf::from(expand_tilde(&p));
        }
    }
    crate::profile::root_under(base)
}

/// `fs::create_dir_all` for a directory under the data dir, owner-only.
///
/// The data dir holds every message, token and log line, so the umask's usual
/// 0755 would let any other local user read the mail through a 0755 home.
/// Missing components are created 0700 and an existing `path` found wider than
/// 0700 is tightened to it, like the daemon's runtime dir. When `path` lies
/// inside [`mailypoppins_data_dir`], every existing directory between it and
/// the data dir root (inclusive) is tightened too, best-effort, so an install
/// created under the old umask-only rule is repaired by its next write rather
/// than only its newest leaf. Files are left as they are. Off unix this is
/// plain `create_dir_all`.
pub fn create_private_dir_all(path: impl AsRef<Path>) -> std::io::Result<()> {
    let path = path.as_ref();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

        fn tighten(dir: &Path) -> std::io::Result<()> {
            let mode = fs::metadata(dir)?.permissions().mode() & 0o7777;
            if mode & 0o077 != 0 {
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
                debug!("tightened {} from {mode:04o} to 0700", dir.display());
            }
            Ok(())
        }

        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)?;
        tighten(path)?;
        let root = mailypoppins_data_dir();
        if path != root && path.starts_with(&root) {
            for dir in path.ancestors().skip(1) {
                if let Err(e) = tighten(dir) {
                    debug!("could not tighten {}: {e}", dir.display());
                }
                if dir == root {
                    break;
                }
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

/// `<data_dir>/accounts/<account_name>/`
pub fn account_dir(account_name: &str) -> PathBuf {
    mailypoppins_data_dir().join("accounts").join(account_name)
}

/// `<account_dir>/drafts/`
pub fn drafts_dir(account_name: &str) -> PathBuf {
    account_dir(account_name).join("drafts")
}

/// `<account_dir>/contacts-cache.json`
pub fn contacts_cache_path(account_name: &str) -> PathBuf {
    account_dir(account_name).join("contacts-cache.json")
}

/// `<account_dir>/store.sqlite3`, the per-account SQLite store (see
/// `src/store/`).
pub fn store_path(account_name: &str) -> PathBuf {
    store_path_in(&account_dir(account_name))
}

/// The message store inside an account directory already resolved, for a
/// caller that resolved it on another thread than the one it runs on.
pub fn store_path_in(account_dir: &Path) -> PathBuf {
    account_dir.join("store.sqlite3")
}

/// `<account_dir>/blobs/`, the content-addressed blob store root.
pub fn blobs_dir(account_name: &str) -> PathBuf {
    account_dir(account_name).join("blobs")
}

/// `<data_dir>/voice-snapshots/<account_name>/`, one `<draft-id>.json` per
/// snapshotted draft. Beside `accounts/` rather than inside it: the snapshots
/// are not mail the account holds, and a store rebuild never reads them.
pub fn voice_snapshots_dir(account_name: &str) -> PathBuf {
    mailypoppins_data_dir()
        .join("voice-snapshots")
        .join(account_name)
}

/// `<data_dir>/tokens/`
pub fn tokens_dir() -> PathBuf {
    mailypoppins_data_dir().join("tokens")
}

/// `<data_dir>/logs/`
pub fn logs_dir() -> PathBuf {
    mailypoppins_data_dir().join("logs")
}

/// Newest log file in `logs_dir()`, by filename. Daily files are named
/// `mailypoppins-YYYY-MM-DD.log`, and one rolled for size
/// `mailypoppins-YYYY-MM-DDTHHMMSSmmm.log` (see [`crate::logfile`]), so
/// lexicographic order equals date order. `None` when the directory is missing or
/// contains no matching file.
pub fn latest_log_file() -> Option<PathBuf> {
    let entries = fs::read_dir(logs_dir()).ok()?;
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(crate::logfile::is_log_name)
                .unwrap_or(false)
        })
        .max()
}

/// True when the account's *server* files a copy of every submitted message in
/// Sent, so a client-side APPEND would duplicate it.
///
/// Three families do this, and they are recognised by what the config already
/// carries rather than by a new setting:
///
/// - Microsoft Graph, where `sendMail` writes to Sent Items as part of the API
///   call (recognised by `auth_method = "graph"`);
/// - Gmail, which files SMTP submissions in `[Gmail]/Sent Mail` (recognised by
///   the `gmail.com` / `googlemail.com` SMTP or IMAP host);
/// - Proton, whose Bridge does the same for the SMTP it exposes (recognised by
///   a `proton` hostname; a Bridge configured against bare `127.0.0.1` cannot
///   be told apart from any other local relay and needs
///   `save_to_sent = "never"`).
pub fn server_saves_to_sent(account: &AccountConfig) -> bool {
    if account.auth_method == AuthMethod::Graph {
        return true;
    }
    let hosts = [account.smtp.host.as_str(), account.imap.host.as_str()];
    hosts.iter().any(|host| {
        let host = host.to_ascii_lowercase();
        host.ends_with("gmail.com")
            || host.ends_with("googlemail.com")
            || host.contains("protonmail")
            || host.contains("proton.me")
    })
}

/// Whether this client should APPEND its own copy of a sent message to the
/// Sent mailbox: the `save_to_sent` setting, with `auto` resolved through
/// [`server_saves_to_sent`].
pub fn appends_to_sent(account: &AccountConfig) -> bool {
    match account.save_to_sent {
        SaveToSent::Always => true,
        SaveToSent::Never => false,
        SaveToSent::Auto => !server_saves_to_sent(account),
    }
}

/// Resolve the sent mailbox server name from config
pub fn resolve_sent_mailbox(account: &AccountConfig) -> String {
    account
        .mailboxes
        .sent
        .as_ref()
        .map(|m| m.server.clone())
        .unwrap_or_else(|| "Sent".to_string())
}

/// Find a mailbox mapping by role name or server name.
///
/// The name is read as a [`MailboxRole`] first, so `inbox`, `INBOX` and
/// `Inbox` all resolve to the configured inbox mapping; anything else is
/// matched against the server names, case-insensitively.
fn find_mailbox_mapping<'a>(
    account: &'a AccountConfig,
    mailbox: &str,
) -> Option<&'a MailboxMapping> {
    let role = MailboxRole::from(mailbox);
    let named = match role {
        MailboxRole::Inbox => account.mailboxes.inbox.as_ref(),
        MailboxRole::Archive => account.mailboxes.archive.as_ref(),
        MailboxRole::Sent => account.mailboxes.sent.as_ref(),
        MailboxRole::Other(_) => None,
    };
    if let Some(m) = named {
        return Some(m);
    }
    // Not a role name (or the role is not configured): match server names.
    let by_server = [
        account.mailboxes.inbox.as_ref(),
        account.mailboxes.archive.as_ref(),
        account.mailboxes.sent.as_ref(),
    ];
    for m in by_server.into_iter().flatten() {
        if m.server.eq_ignore_ascii_case(mailbox) {
            return Some(m);
        }
    }
    if let Some(ref extras) = account.mailboxes.extra {
        for m in extras {
            if m.server.eq_ignore_ascii_case(mailbox) {
                return Some(m);
            }
        }
    }
    None
}

/// Return all configured mailboxes: (role, mapping).
///
/// The role is the key ingest writes into `messages.mailbox` and the segment
/// selectors carry, so an unmapped mailbox comes back as
/// [`MailboxRole::Other`] holding its server name verbatim.
pub fn all_configured_mailboxes(account: &AccountConfig) -> Vec<(MailboxRole, &MailboxMapping)> {
    let mut result = Vec::new();
    if let Some(ref m) = account.mailboxes.inbox {
        result.push((MailboxRole::Inbox, m));
    }
    if let Some(ref m) = account.mailboxes.archive {
        result.push((MailboxRole::Archive, m));
    }
    if let Some(ref m) = account.mailboxes.sent {
        result.push((MailboxRole::Sent, m));
    }
    if let Some(ref extras) = account.mailboxes.extra {
        for m in extras {
            result.push((MailboxRole::Other(m.server.clone()), m));
        }
    }
    result
}

/// Given a user-specified mailbox name (which might be a role like "inbox" or
/// a server name like "INBOX"), return the actual IMAP server name from config.
pub fn find_server_name_for_role(account: &AccountConfig, name: &str) -> String {
    if let Some(mapping) = find_mailbox_mapping(account, name) {
        mapping.server.clone()
    } else {
        name.to_string()
    }
}

/// Resolve a user-typed mailbox name to the pair a sync target is made of: the
/// store key its rows are filed under, and the name to SELECT on the server.
///
/// Both halves come from the same configured mapping, which is the point
/// (#0064 review note 2). Building the role straight from the typed string
/// gives `Other("projects")` for a mailbox configured as `Projects`, so the
/// pass ingests under a key the sidebar never lists and the selectors never
/// resolve, while the server name resolves case-insensitively and the fetch
/// succeeds: rows land in a mailbox that does not exist locally.
///
/// `None` means the name matches no configured mailbox, which the caller
/// reports rather than syncing a mailbox the rest of the product cannot see.
/// The mailboxes an account is configured for, as the human-readable list the
/// refusal a `--mailbox` typo earns carries.
///
/// A role whose name is its server name is printed once; anything else is
/// `role (server)`, so a user reading the refusal can type either.
pub fn configured_mailbox_names(account: &AccountConfig) -> String {
    let names: Vec<String> = all_configured_mailboxes(account)
        .iter()
        .map(|(role, mapping)| {
            if role.as_str().eq_ignore_ascii_case(&mapping.server) {
                mapping.server.clone()
            } else {
                format!("{} ({})", role.as_str(), mapping.server)
            }
        })
        .collect();
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(", ")
    }
}

pub fn find_sync_target(account: &AccountConfig, name: &str) -> Option<(MailboxRole, String)> {
    let requested = MailboxRole::from(name);
    all_configured_mailboxes(account)
        .into_iter()
        .find(|(role, mapping)| *role == requested || mapping.server.eq_ignore_ascii_case(name))
        .map(|(role, mapping)| (role, mapping.server.clone()))
}

/// Find the AccountConfig whose default_from matches the given from address.
pub fn find_account_by_from<'a>(config: &'a GlobalConfig, from: &str) -> Option<&'a AccountConfig> {
    let lower = from.to_lowercase();
    config
        .accounts
        .iter()
        .find(|a| lower.contains(&a.default_from.to_lowercase()))
}

/// Return the first (default) account, or None if no accounts are configured.
pub fn default_account(config: &GlobalConfig) -> Option<&AccountConfig> {
    config.accounts.first()
}

// ---------------------------------------------------------------------------
// Logging (unchanged)
// ---------------------------------------------------------------------------

/// Initialize file-based logging to `<data_dir>/logs/mailypoppins-YYYY-MM-DD.log`,
/// rolled and pruned by [`crate::logfile`] so the directory stays under
/// [`crate::logfile::TOTAL_CAP_BYTES`].
/// Non-fatal: prints a warning and continues if setup fails.
pub fn init_logging() {
    let log_dir = logs_dir();
    if let Err(e) = create_private_dir_all(&log_dir) {
        eprintln!(
            "{} Could not create log directory {}: {}",
            "⚠".yellow(),
            log_dir.display(),
            e
        );
        return;
    }

    let log_file = match crate::logfile::RotatingLog::open(&log_dir) {
        Ok(f) => f,
        Err(e) => {
            eprintln!(
                "{} Could not open a log file in {}: {}",
                "⚠".yellow(),
                log_dir.display(),
                e
            );
            return;
        }
    };

    // Custom log timestamp format with millisecond precision. Using local
    // time when available (best for human debugging); falls back to UTC if
    // the local offset cannot be determined safely (e.g. multithreaded env).
    let mut builder = ConfigBuilder::new();
    builder.set_time_format_custom(format_description!(
        "[year]-[month]-[day] [hour]:[minute]:[second].[subsecond digits:3]"
    ));
    let _ = builder.set_time_offset_to_local();
    let log_config = builder.build();

    // `DEBUG` for this workspace's crates, `INFO` for a dependency: html5ever
    // alone wrote gigabytes of `DEBUG` tree-builder trace.
    let logger = crate::logfile::CrateLevels::new(*WriteLogger::new(
        LevelFilter::Debug,
        log_config,
        log_file,
    ));
    match log::set_boxed_logger(Box::new(logger)) {
        Ok(()) => log::set_max_level(LevelFilter::Debug),
        Err(e) => eprintln!("{} Could not initialize logger: {}", "⚠".yellow(), e),
    }
}

// ---------------------------------------------------------------------------
// Signature loading
// ---------------------------------------------------------------------------

// The signature loaders below were already after this module before the crate
// boundary moved the file (#0126); the lint started seeing them only because
// `test_env` above stopped being a plain `#[cfg(test)] mod`.
#[allow(clippy::items_after_test_module)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_minimal_config() {
        let toml_str = r#"
[[accounts]]
name = "test"
default_from = "user@example.com"

[accounts.smtp]
host = "smtp.example.com"
username = "user"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.accounts.len(), 1);
        assert_eq!(config.accounts[0].name, "test");
        assert_eq!(config.accounts[0].default_from, "user@example.com");
    }

    /// `[accounts.drafts] mirror` (#0143) is on for an account that does not
    /// say, off for one that says `false`, and a known key: no warning.
    #[test]
    fn the_drafts_mirror_is_on_unless_an_account_turns_it_off() {
        let toml_str = r#"
[[accounts]]
name = "tum"

[[accounts]]
name = "proton"

[accounts.drafts]
mirror = false
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert!(config.accounts[0].drafts.mirror);
        assert!(!config.accounts[1].drafts.mirror);
        assert!(AccountConfig::default().drafts.mirror);
        assert!(config_warnings(toml_str).is_empty());
    }

    /// `[accounts.notes] sync` (PERSO-373) is on for an account that does not
    /// say, off for one that says `false`, and a known key: no warning.
    #[test]
    fn the_notes_sync_is_on_unless_an_account_turns_it_off() {
        let toml_str = r#"
[[accounts]]
name = "tum"

[[accounts]]
name = "proton"

[accounts.notes]
sync = false
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert!(config.accounts[0].notes.sync);
        assert!(!config.accounts[1].notes.sync);
        assert!(AccountConfig::default().notes.sync);
        assert!(config_warnings(toml_str).is_empty());
    }

    /// `[voice_snapshots] accounts` names the accounts whose drafts are
    /// snapshotted: `["tum"]` when the table or the key is absent, the list
    /// as written otherwise, and `[]` turns the snapshots off. A known key: no
    /// warning.
    #[test]
    fn voice_snapshots_cover_tum_unless_the_config_names_other_accounts() {
        let absent: GlobalConfig = toml::from_str("[[accounts]]\nname = \"tum\"\n").unwrap();
        assert_eq!(absent.voice_snapshots.accounts, vec!["tum".to_string()]);
        assert!(absent.voice_snapshots.covers("tum"));
        assert!(!absent.voice_snapshots.covers("proton"));
        assert!(GlobalConfig::default().voice_snapshots.covers("tum"));

        let bare_table: GlobalConfig = toml::from_str("[voice_snapshots]\n").unwrap();
        assert_eq!(bare_table.voice_snapshots.accounts, vec!["tum".to_string()]);

        let listed = "[voice_snapshots]\naccounts = [\"proton\", \"hines\"]\n";
        let config: GlobalConfig = toml::from_str(listed).unwrap();
        assert!(config.voice_snapshots.covers("proton"));
        assert!(config.voice_snapshots.covers("hines"));
        assert!(!config.voice_snapshots.covers("tum"));
        assert!(config_warnings(listed).is_empty());

        let off: GlobalConfig = toml::from_str("[voice_snapshots]\naccounts = []\n").unwrap();
        assert!(!off.voice_snapshots.covers("tum"));
    }

    /// `[reader] remote_images` is off when the table or the key is absent
    /// and on only when the file says so. A known key: no warning (PERSO-352).
    #[test]
    fn remote_images_stay_blocked_unless_the_reader_table_allows_them() {
        let absent: GlobalConfig = toml::from_str("[[accounts]]\nname = \"tum\"\n").unwrap();
        assert!(!absent.reader.remote_images);
        let empty: GlobalConfig = toml::from_str("[reader]\n").unwrap();
        assert!(!empty.reader.remote_images);

        let on = "[reader]\nremote_images = true\n";
        let config: GlobalConfig = toml::from_str(on).unwrap();
        assert!(config.reader.remote_images);
        assert!(config_warnings(on).is_empty());
    }

    /// `[notes] presets` is the built-in seven, Reply first, when the table
    /// or the key is absent, and the list as written otherwise, in its order;
    /// `needs_text` defaults to false. Known keys: no warning (PERSO-315).
    #[test]
    fn note_presets_are_the_built_in_ones_unless_the_config_lists_its_own() {
        let absent: GlobalConfig = toml::from_str("[[accounts]]\nname = \"tum\"\n").unwrap();
        let keys: Vec<&str> = absent
            .notes
            .presets
            .iter()
            .map(|preset| preset.key.as_str())
            .collect();
        assert_eq!(keys, ["r", "d", "s", "e", "p", "t", "f"]);
        assert_eq!(absent.notes, NotesConfig::default());
        validate_notes(&absent).expect("the built-in presets are valid");

        let listed = "[notes]\npresets = [\n  { key = \"x\", label = \"Translate\", instruction = \"Translate it.\" },\n  { key = \"r\", label = \"Reply\", needs_text = true, instruction = \"Reply.\" },\n]\n";
        let config: GlobalConfig = toml::from_str(listed).unwrap();
        assert_eq!(config.notes.presets.len(), 2);
        assert_eq!(config.notes.presets[0].key, "x");
        assert!(!config.notes.presets[0].needs_text);
        assert!(config.notes.presets[1].needs_text);
        assert!(config_warnings(listed).is_empty());
        validate_notes(&config).expect("two distinct keys");
    }

    /// A preset a prompt could not offer is refused at load, naming the entry.
    #[test]
    fn a_preset_with_a_bad_or_shared_key_or_an_empty_field_is_refused() {
        let refusal = |presets: &str| {
            let config: GlobalConfig =
                toml::from_str(&format!("[notes]\npresets = [{presets}]\n")).unwrap();
            format!("{:#}", validate_notes(&config).unwrap_err())
        };
        assert!(refusal(r#"{ key = "rr", label = "R", instruction = "I" }"#)
            .contains("entry 1: key \"rr\" is one character"));
        assert!(refusal(r#"{ key = " ", label = "R", instruction = "I" }"#)
            .contains("other than a space"));
        assert!(refusal(
            r#"{ key = "r", label = "R", instruction = "I" }, { key = "r", label = "S", instruction = "J" }"#
        )
        .contains("entry 2: two presets share the key \"r\""));
        assert!(
            refusal(r#"{ key = "r", label = "", instruction = "I" }"#).contains("label is empty")
        );
        assert!(refusal(r#"{ key = "r", label = "R", instruction = " " }"#)
            .contains("instruction is empty"));
    }

    /// `[agent]` defaults to pi, opened wherever applies first, in
    /// `~/pi-remote`; `[agent.commands]` adds to the built-in pi and claude
    /// or replaces one by name, and a default naming no command is refused
    /// (PERSO-315).
    #[test]
    fn the_agent_defaults_to_pi_and_its_commands_add_to_the_built_in_ones() {
        let absent = GlobalConfig::default();
        assert_eq!(absent.agent.harness, "pi");
        assert_eq!(absent.agent.open_in, AgentOpenIn::Auto);
        assert_eq!(absent.agent.cwd, "~/pi-remote");
        assert_eq!(
            absent.agent.default_command().unwrap()[..2],
            ["pi".to_string(), "--name".to_string()]
        );
        validate_notes(&absent).expect("the built-in agent is valid");

        let text = "[agent]\ndefault = \"codex\"\nopen_in = \"desktop-panel\"\n\n[agent.commands]\ncodex = [\"codex\", \"{batch}\"]\nclaude = [\"claude\", \"--resume\"]\n";
        let config: GlobalConfig = toml::from_str(text).unwrap();
        assert!(config_warnings(text).is_empty());
        assert_eq!(config.agent.open_in, AgentOpenIn::DesktopPanel);
        let commands = config.agent.commands();
        assert_eq!(
            commands.keys().collect::<Vec<_>>(),
            ["claude", "codex", "pi"]
        );
        assert_eq!(commands["claude"], ["claude", "--resume"]);
        assert_eq!(
            config.agent.default_command().unwrap(),
            ["codex", "{batch}"]
        );
        validate_notes(&config).expect("codex is configured");

        let unnamed: GlobalConfig = toml::from_str("[agent]\ndefault = \"aider\"\n").unwrap();
        let refusal = format!("{:#}", validate_notes(&unnamed).unwrap_err());
        assert!(
            refusal.contains("agent.harness is \"aider\", which no command names"),
            "{refusal}"
        );
        let empty: GlobalConfig = toml::from_str("[agent.commands]\npi = []\n").unwrap();
        assert!(format!("{:#}", validate_notes(&empty).unwrap_err())
            .contains("agent.commands.pi names no program"));
        let app: GlobalConfig = toml::from_str("[agent]\nopen_in = \"herdr-app\"\n").unwrap();
        assert_eq!(app.agent.open_in, AgentOpenIn::HerdrApp);
        assert!(toml::from_str::<GlobalConfig>("[agent]\nopen_in = \"window\"\n").is_err());
    }

    /// The `[agent]` of the file at `text`, checked as a load checks it.
    fn agent_of(text: &str) -> AgentConfig {
        let config: GlobalConfig = toml::from_str(text).unwrap();
        validate_notes(&config).expect("a valid [agent]");
        assert!(config_warnings(text).is_empty(), "{text}");
        config.agent
    }

    /// `[agent.tui]` and `[agent.desktop]` override `[agent]` for their own
    /// client and no other (PERSO-428).
    #[test]
    fn an_agent_override_wins_for_its_client_only() {
        let agent = agent_of(
            "[agent]\nharness = \"pi\"\nopen_in = \"herdr\"\ncwd = \"~/base\"\n\n\
             [agent.tui]\nharness = \"claude\"\nopen_in = \"tmux\"\ncwd = \"~/tui\"\n\n\
             [agent.desktop]\nopen_in = \"desktop-panel\"\ncwd = \"~/desktop\"\n",
        );
        let tui = agent.for_client(AgentClient::Tui);
        assert_eq!(tui.harness, "claude");
        assert_eq!(tui.open_in, AgentOpenIn::Tmux);
        assert_eq!(tui.cwd, "~/tui");
        assert_eq!(tui.default_command().unwrap()[0], "claude");
        let desktop = agent.for_client(AgentClient::Desktop);
        assert_eq!(desktop.harness, "pi");
        assert_eq!(desktop.open_in, AgentOpenIn::DesktopPanel);
        assert_eq!(desktop.cwd, "~/desktop");
        assert_eq!(desktop.default_command().unwrap()[0], "pi");
    }

    /// The CLI reads `[agent]` alone, whatever the overrides say
    /// (PERSO-428).
    #[test]
    fn the_cli_reads_agent_and_ignores_the_overrides() {
        let agent = agent_of(
            "[agent]\nopen_in = \"paseo\"\ncwd = \"~/base\"\n\n\
             [agent.tui]\nharness = \"claude\"\nopen_in = \"tmux\"\ncwd = \"~/tui\"\n\n\
             [agent.desktop]\nharness = \"claude\"\nopen_in = \"desktop-panel\"\n",
        );
        let cli = agent.for_client(AgentClient::Cli);
        assert_eq!(cli.harness, "pi");
        assert_eq!(cli.open_in, AgentOpenIn::Paseo);
        assert_eq!(cli.cwd, "~/base");
        assert_eq!(cli.tui, None);
        assert_eq!(cli.desktop, None);
        let bare = agent_of("[agent]\ncwd = \"~/base\"\n");
        for client in [AgentClient::Cli, AgentClient::Tui, AgentClient::Desktop] {
            assert_eq!(bare.for_client(client), bare, "{client:?}");
        }
    }

    /// An override names only what differs: every field it leaves out is
    /// `[agent]`'s, and `[agent.commands]` is shared (PERSO-428).
    #[test]
    fn a_partial_agent_override_inherits_the_rest() {
        let agent = agent_of(
            "[agent]\nharness = \"codex\"\nopen_in = \"wezterm\"\ncwd = \"~/base\"\n\n\
             [agent.commands]\ncodex = [\"codex\", \"{batch}\"]\n\n\
             [agent.desktop]\nopen_in = \"desktop-panel\"\n",
        );
        let desktop = agent.for_client(AgentClient::Desktop);
        assert_eq!(desktop.harness, "codex");
        assert_eq!(desktop.cwd, "~/base");
        assert_eq!(desktop.open_in, AgentOpenIn::DesktopPanel);
        assert_eq!(desktop.default_command().unwrap(), ["codex", "{batch}"]);
        assert_eq!(desktop.tui, None);
        assert_eq!(desktop.desktop, None);
        let tui = agent.for_client(AgentClient::Tui);
        assert_eq!(tui.harness, "codex");
        assert_eq!(tui.open_in, AgentOpenIn::Wezterm);
        assert_eq!(tui.cwd, "~/base");
    }

    /// The harness is `harness`, the name the docs give, and still
    /// `default`, the name of the files written before it, in `[agent]` and
    /// in an override alike (PERSO-428).
    #[test]
    fn the_agent_harness_is_read_from_harness_or_default() {
        for key in ["harness", "default"] {
            let agent = agent_of(&format!(
                "[agent]\n{key} = \"claude\"\n\n[agent.tui]\n{key} = \"pi\"\n"
            ));
            assert_eq!(agent.harness, "claude", "{key}");
            assert_eq!(agent.for_client(AgentClient::Tui).harness, "pi", "{key}");
            assert_eq!(
                agent.for_client(AgentClient::Desktop).harness,
                "claude",
                "{key}"
            );
        }
    }

    /// An override is checked as `[agent]` is: a harness no command names
    /// is refused at load, an unknown `open_in` does not parse, and an
    /// unknown key is a warning (PERSO-428).
    #[test]
    fn a_bad_agent_override_is_refused_as_agent_is() {
        for client in ["tui", "desktop"] {
            let unnamed: GlobalConfig =
                toml::from_str(&format!("[agent.{client}]\nharness = \"aider\"\n")).unwrap();
            let refusal = format!("{:#}", validate_notes(&unnamed).unwrap_err());
            assert!(
                refusal.contains(&format!(
                    "agent.{client}.harness is \"aider\", which no command names"
                )),
                "{refusal}"
            );
            assert!(toml::from_str::<GlobalConfig>(&format!(
                "[agent.{client}]\nopen_in = \"window\"\n"
            ))
            .is_err());
            assert_eq!(
                config_warnings(&format!(
                    "[agent]\nopn_in = \"tmux\"\n\n[agent.{client}]\nopn_in = \"tmux\"\n"
                )),
                [
                    "unknown key `agent.opn_in` is ignored".to_string(),
                    format!("unknown key `agent.{client}.opn_in` is ignored"),
                ]
            );
        }
    }

    /// The snapshots of an account live under the data dir, beside
    /// `accounts/` rather than inside it.
    #[test]
    fn voice_snapshots_live_under_the_data_dir() {
        let _data = test_env::TestDataDir::new();
        assert_eq!(
            voice_snapshots_dir("tum"),
            mailypoppins_data_dir().join("voice-snapshots").join("tum")
        );
    }

    /// `[accounts.ews]` (PERSO-256) reads its endpoint, login name and stored
    /// password, draws no unknown-key warning, and is checked by
    /// [`EwsLogin::of`], which names the host the NTLM target is built on.
    #[test]
    fn an_ews_table_reads_its_endpoint_login_and_stored_password() {
        let toml_str = r#"
[[accounts]]
name = "tum"
calendar_backend = "ews"

[accounts.ews]
endpoint = "https://Mail.TUM.de/ews/exchange.asmx"
username = "ab12cde"
password_from = "imap"

[[accounts]]
name = "other"
calendar_backend = "ews"

[accounts.ews]
endpoint = "https://xmail.mwn.de/EWS/Exchange.asmx"
username = "ab12cde"
password_from = "smtp"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert!(config_warnings(toml_str).is_empty());
        let login = EwsLogin::of(&config.accounts[0]).unwrap();
        assert_eq!(
            login,
            EwsLogin {
                endpoint: "https://Mail.TUM.de/ews/exchange.asmx".into(),
                host: "mail.tum.de".into(),
                username: "ab12cde".into(),
                password_from: PasswordSource::Imap,
                delegate_calendars: Vec::new(),
            }
        );
        assert_eq!(login.password_from.secret_key("tum"), "imap-password-tum");
        let other = EwsLogin::of(&config.accounts[1]).unwrap();
        assert_eq!(other.host, "xmail.mwn.de");
        assert_eq!(other.password_from, PasswordSource::Smtp);
        assert_eq!(
            other.password_from.secret_key("other"),
            "smtp-password-other"
        );
        assert!(toml::from_str::<GlobalConfig>(
            "[[accounts]]\nname = \"x\"\n[accounts.ews]\npassword_from = \"keyring\"\n"
        )
        .is_err());
    }

    /// `[accounts.caldav]` (PERSO-257) reads its URL, login name and stored
    /// password, draws no unknown-key warning, and is checked by
    /// [`CaldavLogin::of`], which names the host the login gate keys the
    /// login by.
    #[test]
    fn a_caldav_table_reads_its_url_login_and_stored_password() {
        let toml_str = r#"
[[accounts]]
name = "assistant"
calendar_backend = "caldav"

[accounts.caldav]
url = " https://Zimbra1.mail.OVH.net/ "
username = "assistant@mailypoppins.com"
password_from = "imap"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert!(config_warnings(toml_str).is_empty());
        assert_eq!(
            CaldavLogin::of(&config.accounts[0]).unwrap(),
            CaldavLogin {
                url: "https://Zimbra1.mail.OVH.net/".into(),
                host: "zimbra1.mail.ovh.net".into(),
                username: "assistant@mailypoppins.com".into(),
                password_from: PasswordSource::Imap,
            }
        );
    }

    /// A `caldav` account whose table is missing, lacks a field, or names a
    /// URL that is not https is refused with the field it lacks.
    #[test]
    fn a_caldav_table_that_lacks_a_field_is_refused_by_name() {
        let refusal = |table: &str| {
            let config: GlobalConfig = toml::from_str(&format!(
                "[[accounts]]\nname = \"me\"\ncalendar_backend = \"caldav\"\n{table}"
            ))
            .unwrap();
            CaldavLogin::of(&config.accounts[0])
                .unwrap_err()
                .to_string()
        };
        assert_eq!(
            refusal(""),
            "account \"me\": calendar_backend = \"caldav\" needs an [accounts.caldav] table with \
             url, username and password_from"
        );
        assert_eq!(
            refusal("[accounts.caldav]\nusername = \"me@x.org\"\npassword_from = \"imap\"\n"),
            "account \"me\": calendar_backend = \"caldav\" needs url in [accounts.caldav], the \
             CalDAV server, principal or calendar home (https://zimbra1.mail.ovh.net/ for OVH \
             Zimbra)"
        );
        assert_eq!(
            refusal("[accounts.caldav]\nurl = \"https://dav.x.org/\"\npassword_from = \"imap\"\n"),
            "account \"me\": calendar_backend = \"caldav\" needs username in [accounts.caldav], \
             the login name (the mail address on most servers)"
        );
        assert_eq!(
            refusal("[accounts.caldav]\nurl = \"https://dav.x.org/\"\nusername = \"me@x.org\"\n"),
            "account \"me\": calendar_backend = \"caldav\" needs password_from in \
             [accounts.caldav], the stored password it logs in with: \"imap\" or \"smtp\""
        );
        for url in ["http://dav.x.org/", "dav.x.org"] {
            assert_eq!(
                refusal(&format!(
                    "[accounts.caldav]\nurl = \"{url}\"\nusername = \"me@x.org\"\n\
                     password_from = \"smtp\"\n"
                )),
                format!(
                    "account \"me\": url \"{url}\" in [accounts.caldav] is not an https URL, nor an \
                     http one on this machine (localhost, 127.0.0.1 or ::1)"
                )
            );
        }
    }

    /// A CalDAV server on this machine (Radicale, DavMail) may be reached
    /// over plain `http`, since the password then never leaves it; one
    /// anywhere else needs `https`.
    #[test]
    fn a_caldav_url_on_this_machine_may_be_plain_http() {
        let login = |url: &str| {
            let config: GlobalConfig = toml::from_str(&format!(
                "[[accounts]]\nname = \"me\"\ncalendar_backend = \"caldav\"\n\
                 [accounts.caldav]\nurl = \"{url}\"\nusername = \"me@x.org\"\n\
                 password_from = \"imap\"\n"
            ))
            .unwrap();
            CaldavLogin::of(&config.accounts[0]).map(|login| login.host)
        };
        for (url, host) in [
            ("http://127.0.0.1:5232/", "127.0.0.1"),
            ("http://localhost:5232/me@x.org/", "localhost"),
            ("http://[::1]:5232/", "[::1]"),
        ] {
            assert_eq!(login(url).unwrap(), host, "{url}");
        }
    }

    /// A host that only looks like this machine is no loopback host: its
    /// plain `http` URL is refused as any remote one is (PERSO-348, review).
    #[test]
    fn a_caldav_url_that_only_looks_local_needs_https() {
        for url in [
            "http://localhost.evil.com/",
            "http://127.0.0.1.evil.com:5232/",
            "http://localhost@evil.com/",
            "http://[::2]:5232/",
        ] {
            let config: GlobalConfig = toml::from_str(&format!(
                "[[accounts]]\nname = \"me\"\ncalendar_backend = \"caldav\"\n\
                 [accounts.caldav]\nurl = \"{url}\"\nusername = \"me@x.org\"\n\
                 password_from = \"imap\"\n"
            ))
            .unwrap();
            let refused = CaldavLogin::of(&config.accounts[0])
                .unwrap_err()
                .to_string();
            assert!(refused.contains("is not an https URL"), "{url}: {refused}");
        }
    }

    /// `delegate_calendars` lists the mailboxes whose calendar the account
    /// reads as a delegate, trimmed and each once whatever its case, draws no
    /// unknown-key warning, and an entry that is no mail address is refused
    /// by name.
    #[test]
    fn an_ews_table_lists_its_delegate_calendars() {
        let table = |calendars: &str| {
            format!(
                "[[accounts]]\nname = \"tum\"\ncalendar_backend = \"ews\"\n[accounts.ews]\n\
                 endpoint = \"https://mail.tum.de/ews/exchange.asmx\"\nusername = \"ab12cde\"\n\
                 password_from = \"imap\"\ndelegate_calendars = {calendars}\n"
            )
        };
        let listed = table("[\" room-1@tum.de \", \"Room-1@TUM.de\", \"room-2@tum.de\"]");
        assert!(config_warnings(&listed).is_empty());
        let config: GlobalConfig = toml::from_str(&listed).unwrap();
        assert_eq!(
            EwsLogin::of(&config.accounts[0])
                .unwrap()
                .delegate_calendars,
            ["room-1@tum.de", "room-2@tum.de"]
        );
        let config: GlobalConfig = toml::from_str(&table("[\"room-1\"]")).unwrap();
        assert_eq!(
            EwsLogin::of(&config.accounts[0]).unwrap_err().to_string(),
            "account \"tum\": \"room-1\" in delegate_calendars of [accounts.ews] is not a mail \
             address"
        );
    }

    /// An `ews` account whose table is missing, or lacks a field, or names
    /// an endpoint that is no https URL, is refused with the field and what
    /// goes in it.
    #[test]
    fn an_ews_table_that_lacks_a_field_is_refused_by_name() {
        let refusal = |table: &str| {
            let toml_str =
                format!("[[accounts]]\nname = \"tum\"\ncalendar_backend = \"ews\"\n{table}");
            let config: GlobalConfig = toml::from_str(&toml_str).unwrap();
            EwsLogin::of(&config.accounts[0]).unwrap_err().to_string()
        };
        let full = |skip: &str| {
            let mut table = String::from("[accounts.ews]\n");
            for line in [
                "endpoint = \"https://mail.tum.de/ews/exchange.asmx\"",
                "username = \"ab12cde\"",
                "password_from = \"imap\"",
            ] {
                if !line.starts_with(skip) {
                    table.push_str(line);
                    table.push('\n');
                }
            }
            table
        };
        assert_eq!(
            refusal(""),
            "account \"tum\": calendar_backend = \"ews\" needs an [accounts.ews] table with \
             endpoint, username and password_from"
        );
        assert_eq!(
            refusal(&full("endpoint")),
            "account \"tum\": calendar_backend = \"ews\" needs endpoint in [accounts.ews], \
             the EWS URL (https://mail.tum.de/ews/exchange.asmx for TUM)"
        );
        assert_eq!(
            refusal(&full("username")),
            "account \"tum\": calendar_backend = \"ews\" needs username in [accounts.ews], \
             the login name (the TUM ID for TUM)"
        );
        assert_eq!(
            refusal(&full("password_from")),
            "account \"tum\": calendar_backend = \"ews\" needs password_from in [accounts.ews], \
             the stored password it logs in with: \"imap\" or \"smtp\""
        );
        for endpoint in ["http://mail.tum.de/ews/exchange.asmx", "mail.tum.de"] {
            let table = full("endpoint").replace(
                "[accounts.ews]\n",
                &format!("[accounts.ews]\nendpoint = \"{endpoint}\"\n"),
            );
            assert_eq!(
                refusal(&table),
                format!(
                    "account \"tum\": endpoint \"{endpoint}\" in [accounts.ews] is not an https URL"
                )
            );
        }
    }

    /// `calendar_backend` (PERSO-200) defaults from `auth_method`, an explicit
    /// value wins in either direction, and the key draws no unknown-key
    /// warning.
    #[test]
    fn the_calendar_backend_defaults_from_the_auth_method_and_an_explicit_value_wins() {
        let toml_str = r#"
[[accounts]]
name = "evoqs"
auth_method = "graph"

[[accounts]]
name = "proton"

[[accounts]]
name = "tum"
calendar_backend = "ews"

[[accounts]]
name = "personal"
calendar_backend = "caldav"

[[accounts]]
name = "hines"
auth_method = "graph"
calendar_backend = "none"

[[accounts]]
name = "graph-explicit"
calendar_backend = "graph"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        let kinds: Vec<CalendarBackendKind> = config
            .accounts
            .iter()
            .map(AccountConfig::calendar_backend)
            .collect();
        assert_eq!(
            kinds,
            [
                CalendarBackendKind::Graph,
                CalendarBackendKind::None,
                CalendarBackendKind::Ews,
                CalendarBackendKind::Caldav,
                CalendarBackendKind::None,
                CalendarBackendKind::Graph,
            ]
        );
        assert_eq!(config.accounts[1].calendar_backend, None);
        let spelled: Vec<&str> = kinds.iter().map(|k| k.as_str()).collect();
        assert_eq!(spelled, ["graph", "none", "ews", "caldav", "none", "graph"]);
        assert_eq!(
            AccountConfig::default().calendar_backend(),
            CalendarBackendKind::None
        );
        assert!(config_warnings(toml_str).is_empty());
        assert!(toml::from_str::<GlobalConfig>(
            "[[accounts]]\nname = \"x\"\ncalendar_backend = \"google\"\n"
        )
        .is_err());
    }

    #[test]
    fn test_default_ports() {
        let toml_str = r#"
[[accounts]]
name = "test"

[accounts.smtp]
host = "smtp.example.com"

[accounts.imap]
host = "imap.example.com"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.accounts[0].smtp.port, 465);
        assert_eq!(config.accounts[0].imap.port, 993);
    }

    #[test]
    fn test_imap_username_fallback_to_smtp() {
        let account = AccountConfig {
            name: "test".to_string(),
            smtp: SmtpSettings {
                host: "smtp.example.com".to_string(),
                username: "smtp_user".to_string(),
                ..Default::default()
            },
            imap: ImapSettings {
                host: "imap.example.com".to_string(),
                username: "".to_string(), // empty -> should fallback
                ..Default::default()
            },
            ..Default::default()
        };
        // ImapConfig::load needs the secrets backend; test the logic inline
        let username = if account.imap.username.is_empty() {
            account.smtp.username.clone()
        } else {
            account.imap.username.clone()
        };
        assert_eq!(username, "smtp_user");
    }

    /// A fake backend over `stored`, missing every other key the way the
    /// encrypted file misses one.
    fn fake_secrets<'a>(stored: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Result<String> + 'a {
        move |key: &str| {
            stored
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
                .ok_or_else(|| {
                    anyhow::Error::new(crate::secrets::MissingSecret::new(
                        key,
                        crate::secrets::SecretsBackendKind::EncryptedFile,
                    ))
                })
        }
    }

    /// The IMAP password wins, the SMTP one serves when it is missing, and
    /// with neither the sentence names both and the command that stores one
    /// password as both (PERSO-199, PERSO-297).
    #[test]
    fn the_imap_password_falls_back_to_the_smtp_one_and_says_so_when_both_are_missing() {
        let both = [("imap-password-a", "imap"), ("smtp-password-a", "smtp")];
        assert_eq!(imap_password("a", fake_secrets(&both)).unwrap(), "imap");
        let smtp = [("smtp-password-a", "smtp")];
        assert_eq!(imap_password("a", fake_secrets(&smtp)).unwrap(), "smtp");

        let err = imap_password("a", fake_secrets(&[])).unwrap_err();
        assert!(crate::secrets::is_missing(&err), "{err:#}");
        assert_eq!(
            err.to_string(),
            "No IMAP password is stored for account 'a', nor an SMTP password to fall back to. \
             Run `mp config set-password --account a`."
        );
    }

    /// A backend that failed is reported as itself, not as a missing password.
    #[test]
    fn a_failing_backend_is_not_reported_as_a_missing_imap_password() {
        let broken = |_: &str| -> Result<String> { Err(anyhow::anyhow!("the keychain is locked")) };
        let err = imap_password("a", broken).unwrap_err();
        assert_eq!(err.to_string(), "the keychain is locked");

        let imap_missing_smtp_broken = |key: &str| -> Result<String> {
            if key.starts_with("imap") {
                fake_secrets(&[])(key)
            } else {
                Err(anyhow::anyhow!("the keychain is locked"))
            }
        };
        let err = imap_password("a", imap_missing_smtp_broken).unwrap_err();
        assert_eq!(err.to_string(), "the keychain is locked");
    }

    #[test]
    fn test_imap_host_fallback_to_smtp() {
        let account = AccountConfig {
            smtp: SmtpSettings {
                host: "smtp.example.com".to_string(),
                ..Default::default()
            },
            imap: ImapSettings {
                host: "".to_string(), // empty -> should fallback
                ..Default::default()
            },
            ..Default::default()
        };
        let host = if account.imap.host.is_empty() {
            account.smtp.host.clone()
        } else {
            account.imap.host.clone()
        };
        assert_eq!(host, "smtp.example.com");
    }

    // -----------------------------------------------------------------------
    // AccountConfig::is_local_only (#0071 review follow-up)
    // -----------------------------------------------------------------------

    #[test]
    fn an_account_without_any_host_is_local_only() {
        let account = AccountConfig {
            name: "drafts-only".to_string(),
            ..Default::default()
        };
        assert!(account.is_local_only());
        assert!(!account.syncs_only_a_calendar());
    }

    /// An account with a calendar backend and no mail source syncs only its
    /// calendar (PERSO-318); a mail account with one syncs both.
    #[test]
    fn a_calendar_backend_without_mail_syncs_only_a_calendar() {
        let calendar_only = AccountConfig {
            calendar_backend: Some(CalendarBackendKind::Ews),
            ..Default::default()
        };
        assert!(calendar_only.is_local_only());
        assert!(calendar_only.syncs_only_a_calendar());

        let with_mail = AccountConfig {
            calendar_backend: Some(CalendarBackendKind::Ews),
            imap: ImapSettings {
                host: "imap.example.com".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(!with_mail.syncs_only_a_calendar());
        let graph = AccountConfig {
            auth_method: AuthMethod::Graph,
            ..Default::default()
        };
        assert!(!graph.syncs_only_a_calendar());
    }

    /// The SMTP host is what `ImapConfig::load` falls back to, so an account
    /// that only names it still has a remote source.
    #[test]
    fn either_host_makes_an_account_remote() {
        let imap_only = AccountConfig {
            imap: ImapSettings {
                host: "imap.example.com".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(!imap_only.is_local_only());

        let smtp_only = AccountConfig {
            smtp: SmtpSettings {
                host: "smtp.example.com".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(!smtp_only.is_local_only());
    }

    /// A Graph account has no IMAP host by construction; skipping it as
    /// local-only would silence the one transport it does have.
    #[test]
    fn a_graph_account_is_never_local_only() {
        let account = AccountConfig {
            auth_method: AuthMethod::Graph,
            ..Default::default()
        };
        assert!(!account.is_local_only());
    }

    /// A config naming the retired `auth_method = "oauth2"` still loads, the
    /// other accounts with it; only that account fails, at the IMAP and SMTP
    /// loads, with the sentence that says how to switch, which is also one of
    /// the file's warnings.
    #[test]
    fn a_retired_oauth2_account_loads_and_fails_alone_with_how_to_switch() {
        let toml =
            "[[accounts]]\nname = \"home\"\n\n[accounts.smtp]\nhost = \"smtp.example.com\"\n\n\
                    [[accounts]]\nname = \"office\"\nauth_method = \"oauth2\"\n\n\
                    [accounts.oauth2]\nclient_id = \"c\"\ntenant_id = \"common\"\n\n\
                    [accounts.smtp]\nhost = \"smtp.office365.com\"\n";
        let config: GlobalConfig = toml::from_str(toml).expect("the file still loads");
        assert_eq!(config.accounts[0].auth_method, AuthMethod::Password);
        let office = &config.accounts[1];
        assert_eq!(office.auth_method, AuthMethod::RetiredOAuth2);
        for error in [
            ImapConfig::load(office).err().expect("no IMAP"),
            SmtpConfig::load(office).err().expect("no SMTP"),
        ] {
            let text = format!("{error:#}");
            assert!(text.contains("\"office\""), "{text}");
            assert!(text.contains("auth_method = \"graph\""), "{text}");
            assert!(text.contains("on-premises Exchange"), "{text}");
        }
        assert_eq!(
            config_warnings(toml),
            vec![retired_oauth2_message("office")]
        );
    }

    #[test]
    fn test_find_account_by_from_match() {
        let config = GlobalConfig {
            accounts: vec![AccountConfig {
                name: "personal".to_string(),
                default_from: "alice@example.com".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let found = find_account_by_from(&config, "Alice <alice@example.com>");
        assert!(found.is_some());
        assert_eq!(found.unwrap().name, "personal");
    }

    #[test]
    fn test_find_account_by_from_no_match() {
        let config = GlobalConfig {
            accounts: vec![AccountConfig {
                default_from: "alice@example.com".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(find_account_by_from(&config, "bob@other.com").is_none());
    }

    #[test]
    fn test_find_account_by_from_case_insensitive() {
        let config = GlobalConfig {
            accounts: vec![AccountConfig {
                default_from: "Alice@Example.COM".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(find_account_by_from(&config, "alice@example.com").is_some());
    }

    #[test]
    fn test_resolve_sent_mailbox_configured() {
        let account = AccountConfig {
            mailboxes: MailboxesConfig {
                sent: Some(MailboxMapping {
                    server: "Sent Items".to_string(),
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(resolve_sent_mailbox(&account), "Sent Items");
    }

    #[test]
    fn test_resolve_sent_mailbox_default() {
        let account = AccountConfig::default();
        assert_eq!(resolve_sent_mailbox(&account), "Sent");
    }

    #[test]
    fn test_all_configured_mailboxes_with_extras() {
        let account = AccountConfig {
            mailboxes: MailboxesConfig {
                inbox: Some(MailboxMapping {
                    server: "INBOX".to_string(),
                }),
                archive: Some(MailboxMapping {
                    server: "Archive".to_string(),
                }),
                sent: None,
                extra: Some(vec![MailboxMapping {
                    server: "Spam".to_string(),
                }]),
                ..Default::default()
            },
            ..Default::default()
        };
        let all = all_configured_mailboxes(&account);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].0, MailboxRole::Inbox);
        assert_eq!(all[1].0, MailboxRole::Archive);
        assert_eq!(all[2].0, MailboxRole::Other("Spam".to_string()));
    }

    #[test]
    fn test_all_configured_mailboxes_empty() {
        let account = AccountConfig::default();
        let all = all_configured_mailboxes(&account);
        assert!(all.is_empty());
    }

    #[test]
    fn test_parse_config_with_theme() {
        let toml_str = r#"
theme = "tokyo-night"

[[accounts]]
name = "test"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.theme, "tokyo-night");
    }

    /// The scheduled sync interval (#0134): fifteen minutes whether the
    /// `[accounts.imap]` table is absent or omits the key, `0` disables it,
    /// and a value under a minute is raised to one.
    #[test]
    fn test_sync_interval_defaults_disables_and_floors() {
        use std::time::Duration;
        let parse = |imap: &str| -> ImapSettings {
            let config: GlobalConfig =
                toml::from_str(&format!("[[accounts]]\nname = \"a\"\n{imap}")).unwrap();
            config.accounts[0].imap.clone()
        };
        assert_eq!(parse("").sync_interval_secs, 900);
        assert_eq!(
            parse("[accounts.imap]\nport = 993\n").sync_interval_secs,
            900
        );
        assert_eq!(ImapSettings::default().sync_interval_secs, 900);
        assert_eq!(parse("").sync_interval(), Some(Duration::from_secs(900)));
        assert_eq!(
            parse("[accounts.imap]\nsync_interval_secs = 0\n").sync_interval(),
            None
        );
        assert_eq!(
            parse("[accounts.imap]\nsync_interval_secs = 5\n").sync_interval(),
            Some(Duration::from_secs(MIN_SYNC_INTERVAL_SECS))
        );
        assert_eq!(
            parse("[accounts.imap]\nsync_interval_secs = 3600\n").sync_interval(),
            Some(Duration::from_secs(3600))
        );
    }

    #[test]
    fn test_theme_defaults_to_empty() {
        let toml_str = r#"
[[accounts]]
name = "test"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.theme, "");
    }

    #[test]
    fn test_parse_config_with_notifications() {
        let toml_str = r#"
notifications = true

[[accounts]]
name = "test"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert!(config.notifications);
    }

    #[test]
    fn test_notifications_default_off() {
        let toml_str = r#"
[[accounts]]
name = "test"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert!(!config.notifications);
    }

    #[test]
    fn test_email_settings_defaults() {
        let settings = EmailSettings::default();
        assert_eq!(settings.font_family, "Helvetica, Arial, sans-serif");
        assert_eq!(settings.font_size, "16px");
        assert!(settings.include_signature);
        // The undo-send window defaults to the ticket's 20 seconds (#0090).
        assert_eq!(settings.send_hold_secs, 20);
    }

    /// The undo-send window is read from `[email]`, and a `0` there is a
    /// legal opt-out that sends immediately (#0090).
    #[test]
    fn test_send_hold_secs_reads_from_config_and_accepts_zero() {
        let unset: GlobalConfig = toml::from_str("[email]\n").unwrap();
        assert_eq!(unset.email.send_hold_secs, 20, "unset falls back to 20s");

        let set: GlobalConfig = toml::from_str("[email]\nsend_hold_secs = 5\n").unwrap();
        assert_eq!(set.email.send_hold_secs, 5);

        let opt_out: GlobalConfig = toml::from_str("[email]\nsend_hold_secs = 0\n").unwrap();
        assert_eq!(opt_out.email.send_hold_secs, 0, "zero is send-immediately");
    }

    // -----------------------------------------------------------------------
    // find_server_name_for_role
    // -----------------------------------------------------------------------

    #[test]
    fn test_find_server_name_for_role_mapped() {
        let account = AccountConfig {
            mailboxes: MailboxesConfig {
                inbox: Some(MailboxMapping {
                    server: "INBOX".to_string(),
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(find_server_name_for_role(&account, "inbox"), "INBOX");
    }

    #[test]
    fn test_find_server_name_for_role_unmapped() {
        let account = AccountConfig::default();
        // Unknown role falls through to the name itself
        assert_eq!(find_server_name_for_role(&account, "Junk"), "Junk");
    }

    // -----------------------------------------------------------------------
    // find_sync_target (#0064 review note 2)
    // -----------------------------------------------------------------------

    fn account_with_extra() -> AccountConfig {
        AccountConfig {
            mailboxes: MailboxesConfig {
                inbox: Some(MailboxMapping {
                    server: "INBOX".to_string(),
                }),
                extra: Some(vec![MailboxMapping {
                    server: "Projects".to_string(),
                }]),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn hooks_config(hook: &str) -> Result<GlobalConfig> {
        let text = format!("[[accounts]]\nname = \"assistant\"\n\n[[accounts.hooks]]\n{hook}\n");
        let config: GlobalConfig = toml::from_str(&text)?;
        validate_hooks(&config)?;
        Ok(config)
    }

    /// A hook entry with its defaults: the inbox, a minute, and the `match`
    /// table read from the key TOML spells `match` (#0135).
    #[test]
    fn a_hook_parses_with_its_defaults() {
        let config = hooks_config(
            "name = \"pi\"\nexec = [\"pi-remote\"]\nmatch = { authenticated_from = [\"a@b.c\"], authserv_id = \"mx.google.com\", headers = { X-Task = \"^go$\" } }",
        )
        .unwrap();
        let hook = &config.accounts[0].hooks[0];
        assert_eq!(hook.mailbox, "inbox");
        assert_eq!(hook.timeout_secs, 60);
        assert_eq!(hook.criteria.authenticated_from, vec!["a@b.c".to_string()]);
        assert!(!hook.criteria.accept_spf, "SPF is opt-in");
        assert_eq!(hook.criteria.headers["X-Task"], "^go$");
    }

    #[test]
    fn a_hook_the_daemon_could_not_run_is_refused() {
        let refused = |hook: &str| format!("{:#}", hooks_config(hook).unwrap_err());
        assert!(refused("name = \"pi\"\nmatch = { subject = \"x\" }").contains("exec"));
        assert!(
            refused("name = \"p i\"\nexec = [\"x\"]\nmatch = { subject = \"x\" }")
                .contains("hook name")
        );
        assert!(refused("name = \"pi\"\nexec = [\"x\"]").contains("no criterion"));
        assert!(
            refused("name = \"pi\"\nexec = [\"x\"]\nmatch = { subject = \"(\" }")
                .contains("regular expression")
        );
        assert!(refused(
            "name = \"pi\"\nexec = [\"x\"]\nmatch = { authenticated_from = [\"a@b.c\"] }"
        )
        .contains("authserv_id"));
        assert!(refused(
            "name = \"pi\"\nexec = [\"x\"]\nmatch = { subject = \"x\" }\n\n[[accounts.hooks]]\nname = \"pi\"\nexec = [\"y\"]\nmatch = { subject = \"y\" }"
        )
        .contains("share this name"));
    }

    /// `mp sync --mailbox projects` must file its rows under the key the
    /// sidebar lists, `Projects`, not under the string the user typed.
    #[test]
    fn a_sync_target_takes_its_key_from_the_configured_mailbox() {
        let account = account_with_extra();
        assert_eq!(
            find_sync_target(&account, "projects"),
            Some((
                MailboxRole::Other("Projects".to_string()),
                "Projects".to_string()
            ))
        );
        assert_eq!(
            find_sync_target(&account, "PROJECTS"),
            Some((
                MailboxRole::Other("Projects".to_string()),
                "Projects".to_string()
            ))
        );
    }

    /// A role name and the server name behind it are the same target.
    #[test]
    fn a_role_name_and_its_server_name_resolve_to_one_target() {
        let account = account_with_extra();
        let expected = Some((MailboxRole::Inbox, "INBOX".to_string()));
        assert_eq!(find_sync_target(&account, "inbox"), expected);
        assert_eq!(find_sync_target(&account, "INBOX"), expected);
        assert_eq!(find_sync_target(&account, "Inbox"), expected);
    }

    /// A name nothing is configured for has no key to file rows under, so the
    /// caller reports it instead of inventing one.
    #[test]
    fn an_unconfigured_mailbox_has_no_sync_target() {
        assert_eq!(find_sync_target(&account_with_extra(), "Junk"), None);
        assert_eq!(find_sync_target(&AccountConfig::default(), "inbox"), None);
    }

    // -----------------------------------------------------------------------
    // find_account_by_from edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn test_find_account_by_from_multiple_accounts() {
        let config = GlobalConfig {
            accounts: vec![
                AccountConfig {
                    name: "work".to_string(),
                    default_from: "alice@work.com".to_string(),
                    ..Default::default()
                },
                AccountConfig {
                    name: "personal".to_string(),
                    default_from: "alice@home.com".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let found = find_account_by_from(&config, "alice@home.com");
        assert!(found.is_some());
        assert_eq!(found.unwrap().name, "personal");
    }

    #[test]
    fn test_find_account_by_from_with_display_name() {
        let config = GlobalConfig {
            accounts: vec![AccountConfig {
                name: "test".to_string(),
                default_from: "alice@example.com".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        // Should match even when wrapped in a display name
        assert!(find_account_by_from(&config, "Alice Smith <alice@example.com>").is_some());
    }

    /// PERSO-179: an account sends as its `default_from` address whatever
    /// display name either side writes and in any case, never as a different
    /// address that merely contains it, and an account with no `default_from`
    /// sends as nobody.
    #[test]
    fn an_account_sends_as_its_default_from_address_alone() {
        let account = AccountConfig {
            default_from: "Sylvain Hellin <Sylvain.Hellin@tum.de>".to_string(),
            ..Default::default()
        };
        assert_eq!(account.own_address(), "sylvain.hellin@tum.de");
        assert!(account.sends_as("sylvain.hellin@tum.de"));
        assert!(account.sends_as("<SYLVAIN.HELLIN@tum.de>"));
        assert!(account.sends_as("\"Hellin, Sylvain\" <sylvain.hellin@tum.de>"));
        assert!(!account.sends_as("Florian Gall <florian.gall@alasco.com>"));
        assert!(!account.sends_as("x.sylvain.hellin@tum.de"));
        assert!(!account.sends_as(""));

        let unset = AccountConfig::default();
        assert!(!unset.sends_as(""));
        assert!(!unset.sends_as("someone@example.com"));
    }

    // -----------------------------------------------------------------------
    // config_dir + the one-time #0022 legacy move
    //
    // These override HOME and MAILYPOPPINS_CONFIG_DIR through the thread-local
    // test seam rather than the process environment (#0077).
    // -----------------------------------------------------------------------

    use test_env::ConfigDirOverride as ConfigEnv;

    /// A profile moves the config root under `profiles/<name>` (PERSO-176),
    /// and every file the config dir holds follows it.
    #[test]
    fn a_profile_moves_the_config_and_data_roots_under_profiles() {
        let tmp = tempfile::tempdir().unwrap();
        let _env = ConfigEnv::new(tmp.path());
        let _profile = test_env::ProfileOverride::set(Some("demo"));
        let expected = tmp
            .path()
            .join(".config")
            .join("mailypoppins")
            .join("profiles")
            .join("demo");
        assert_eq!(config_dir(), expected);
        assert_eq!(config_path(), expected.join("config.toml"));
        assert_eq!(crate::secrets::secrets_path(), expected.join("secrets.enc"));
        assert_eq!(
            data_dir_from(None, PathBuf::from("/share/mailypoppins")),
            PathBuf::from("/share/mailypoppins/profiles/demo")
        );
        // An explicit directory is the caller's, profile or not; the entry
        // point refuses the two together before anything resolves a path.
        assert_eq!(
            data_dir_from(Some("/chosen".into()), PathBuf::from("/share/mailypoppins")),
            PathBuf::from("/chosen")
        );
    }

    /// No profile, and the default one, are exactly the paths there were
    /// before profiles: nothing moves without the flag.
    #[test]
    fn no_profile_keeps_todays_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let _env = ConfigEnv::new(tmp.path());
        let today = tmp.path().join(".config").join("mailypoppins");
        for value in [None, Some(""), Some("default")] {
            let _profile = test_env::ProfileOverride::set(value);
            assert_eq!(config_dir(), today, "{value:?}");
            assert_eq!(
                data_dir_from(None, PathBuf::from("/share/mailypoppins")),
                PathBuf::from("/share/mailypoppins"),
                "{value:?}"
            );
        }
    }

    /// The legacy `~/.config/email` belongs to the default profile, so a run on
    /// a profile never moves it into `profiles/<name>`.
    #[test]
    fn the_legacy_config_move_is_skipped_under_a_profile() {
        let tmp = tempfile::tempdir().unwrap();
        let _env = ConfigEnv::new(tmp.path());
        let legacy = seed_legacy_dir(tmp.path());
        let _profile = test_env::ProfileOverride::set(Some("demo"));

        migrate_legacy_config_dir().unwrap();

        assert!(legacy.join("config.toml").exists(), "legacy dir was moved");
        assert!(!config_dir().exists(), "the profile dir was created");
    }

    fn seed_legacy_dir(home: &Path) -> PathBuf {
        let legacy = home.join(".config").join("email");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("config.toml"), "[[accounts]]\nname = \"a\"\n").unwrap();
        fs::write(legacy.join("secrets.enc"), b"cipher").unwrap();
        legacy
    }

    /// An explicit override names a location the caller chose: it must never
    /// pull a directory out from under another install.
    #[test]
    fn legacy_move_is_skipped_when_the_override_is_set() {
        let tmp = tempfile::tempdir().unwrap();
        let env = ConfigEnv::new(tmp.path());
        let legacy = seed_legacy_dir(tmp.path());
        let elsewhere = tmp.path().join("chosen");
        env.set_config_dir(&elsewhere);

        migrate_legacy_config_dir().unwrap();

        assert!(legacy.join("config.toml").exists(), "legacy dir was moved");
        assert!(!elsewhere.exists(), "override dir was created");
        assert_eq!(config_path(), elsewhere.join("config.toml"));
    }

    /// A pre-existing new directory is truth. The move must not clobber it and
    /// must not merge into it.
    #[test]
    fn legacy_move_never_overwrites_an_existing_config_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let _env = ConfigEnv::new(tmp.path());
        let legacy = seed_legacy_dir(tmp.path());
        let current = tmp.path().join(".config").join("mailypoppins");
        fs::create_dir_all(&current).unwrap();
        fs::write(
            current.join("config.toml"),
            "[[accounts]]\nname = \"kept\"\n",
        )
        .unwrap();

        migrate_legacy_config_dir().unwrap();

        assert_eq!(
            fs::read_to_string(current.join("config.toml")).unwrap(),
            "[[accounts]]\nname = \"kept\"\n"
        );
        assert!(
            legacy.join("config.toml").exists(),
            "legacy dir was consumed"
        );
    }

    /// Nothing reads the old location. A config that failed to move must fail
    /// loudly rather than be served from `~/.config/email` forever.
    #[test]
    fn config_and_secrets_paths_never_resolve_into_the_legacy_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let _env = ConfigEnv::new(tmp.path());
        seed_legacy_dir(tmp.path());

        // Deliberately no migrate call: the legacy dir is the only one present.
        let expected = tmp.path().join(".config").join("mailypoppins");
        assert_eq!(config_dir(), expected);
        assert_eq!(config_path(), expected.join("config.toml"));
        assert_eq!(crate::secrets::secrets_path(), expected.join("secrets.enc"));
    }

    /// The gap `fs::rename` leaves: the file moves, the strings inside it do
    /// not. A signature path into the old directory becomes an unsigned
    /// message with only an easily-missed stderr line behind it.
    #[test]
    fn self_reference_scan_names_the_key_the_old_value_and_the_replacement() {
        let prefixes = vec![
            (
                "~/.config/email".to_string(),
                "~/.config/mailypoppins".to_string(),
            ),
            (
                "/home/u/.config/email".to_string(),
                "/home/u/.config/mailypoppins".to_string(),
            ),
        ];
        let toml = r#"
[[accounts]]
name = "work"

[accounts.signatures.robin]
path = "~/.config/email/signatures/robin.html"

[accounts.signatures.plain]
path = "/home/u/.config/email/signatures/plain.html"
"#;
        let hits = self_referencing_values(toml, &prefixes);
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert_eq!(hits[0].0, "accounts.signatures.robin.path");
        assert_eq!(hits[0].1, "~/.config/email/signatures/robin.html");
        assert_eq!(hits[0].2, "~/.config/mailypoppins/signatures/robin.html");
        assert_eq!(hits[1].0, "accounts.signatures.plain.path");
        assert_eq!(
            hits[1].2,
            "/home/u/.config/mailypoppins/signatures/plain.html"
        );
    }

    /// Directory prefix, not substring: a value that merely contains the words
    /// is not a stale reference, and neither is a longer sibling directory.
    #[test]
    fn self_reference_scan_does_not_false_positive() {
        let prefixes = vec![(
            "~/.config/email".to_string(),
            "~/.config/mailypoppins".to_string(),
        )];
        let toml = r#"
[[accounts]]
default_from = "me@example.com"
note = "my ~/.config/email-archive/notes"
other = "/srv/.config/email/thing"
"#;
        assert!(self_referencing_values(toml, &prefixes).is_empty());
    }

    #[test]
    fn legacy_move_relocates_the_whole_directory_once() {
        let tmp = tempfile::tempdir().unwrap();
        let _env = ConfigEnv::new(tmp.path());
        let legacy = seed_legacy_dir(tmp.path());

        migrate_legacy_config_dir().unwrap();

        let current = tmp.path().join(".config").join("mailypoppins");
        assert!(!legacy.exists(), "legacy dir survived the move");
        assert_eq!(
            fs::read_to_string(current.join("config.toml")).unwrap(),
            "[[accounts]]\nname = \"a\"\n"
        );
        assert_eq!(fs::read(current.join("secrets.enc")).unwrap(), b"cipher");

        // Idempotent: a second pass, and every later run, is a no-op.
        migrate_legacy_config_dir().unwrap();
        assert!(current.join("config.toml").exists());
    }

    /// What a process that lost the rename race sees: old gone, new there.
    #[test]
    fn legacy_move_is_a_no_op_with_nothing_to_move() {
        let tmp = tempfile::tempdir().unwrap();
        let _env = ConfigEnv::new(tmp.path());

        // Neither directory exists: no config yet, nothing created.
        migrate_legacy_config_dir().unwrap();
        assert!(!tmp.path().join(".config").join("mailypoppins").exists());

        // Only the new one exists.
        let current = tmp.path().join(".config").join("mailypoppins");
        fs::create_dir_all(&current).unwrap();
        migrate_legacy_config_dir().unwrap();
        assert!(current.exists());
    }

    // -----------------------------------------------------------------------
    // mailypoppins_data_dir + derived path helpers
    // -----------------------------------------------------------------------

    /// A thread the test spawns has none of its thread-local overrides, and
    /// still resolves home, config and data outside the real home, into the
    /// process's sandbox (PERSO-369).
    #[test]
    fn a_spawned_thread_resolves_no_directory_under_the_real_home() {
        let home = PathBuf::from(std::env::var("HOME").expect("HOME"));
        let _o = test_env::DataDirOverride::set("/tmp/only-this-thread");
        let (data, config, legacy) =
            std::thread::spawn(|| (mailypoppins_data_dir(), config_dir(), legacy_config_dir()))
                .join()
                .expect("the spawned thread");
        for (what, dir) in [("data", &data), ("config", &config), ("legacy", &legacy)] {
            assert!(
                !dir.starts_with(&home),
                "{what} dir {} is under the real home {}",
                dir.display(),
                home.display()
            );
        }
        assert_ne!(data, PathBuf::from("/tmp/only-this-thread"));
    }

    /// The sandbox is the floor, not the ceiling: a thread-local override
    /// still decides for its own thread (PERSO-369).
    #[test]
    fn a_thread_local_override_sits_on_top_of_the_sandbox() {
        let home = tempfile::tempdir().expect("tempdir");
        let _c = test_env::ConfigDirOverride::new(home.path());
        assert_eq!(
            config_dir(),
            home.path().join(".config").join("mailypoppins")
        );
        assert_eq!(
            mailypoppins_data_dir(),
            home.path().join(".local/share/mailypoppins")
        );
        let data = tempfile::tempdir().expect("tempdir");
        let _d = test_env::DataDirOverride::set(data.path());
        assert_eq!(mailypoppins_data_dir(), data.path());
    }

    /// A test process that gets the pid of an earlier run finds none of that
    /// run's files, neither in its sandbox home nor in its thread's temp
    /// root: an earlier run named both after the pid alone (PERSO-410).
    #[test]
    fn a_reused_pid_inherits_nothing_from_an_earlier_run() {
        let probe = "left-by-an-earlier-run-with-this-pid";
        let earlier = std::env::temp_dir()
            .join("mailypoppins-tests")
            .join(std::process::id().to_string());
        let thread_key = crate::parse::test_temp_root()
            .file_name()
            .expect("a thread key")
            .to_owned();
        let planted = [
            earlier.join("sandbox-home").join(probe),
            earlier.join(&thread_key).join(probe),
        ];
        for file in &planted {
            std::fs::create_dir_all(file.parent().expect("a parent")).expect("the earlier dir");
            std::fs::write(file, "an earlier run's secrets").expect("the earlier file");
        }
        let home = test_env::sandbox_home().expect("a test process has a sandbox");
        let root = crate::parse::test_temp_root();
        let inherited = [home.join(probe), root.join(probe)].map(|p| p.exists());
        for file in &planted {
            let _ = std::fs::remove_file(file);
            let _ = std::fs::remove_dir(file.parent().expect("a parent"));
        }
        let _ = std::fs::remove_dir(&earlier);
        assert_eq!(
            inherited,
            [false, false],
            "sandbox {} or temp root {} is the earlier run's",
            home.display(),
            root.display()
        );
    }

    /// A run's first use removes the other runs' directories older than a
    /// day, and keeps its own, a younger run's and any stray file (PERSO-410).
    #[test]
    fn a_run_prunes_only_the_other_runs_older_than_a_day() {
        let parent = tempfile::tempdir().expect("tempdir");
        let own = parent.path().join("1-2");
        let other = parent.path().join("3-4");
        let stray = parent.path().join("notes.txt");
        for dir in [&own, &other] {
            std::fs::create_dir_all(dir.join("sandbox-home")).expect("a run dir");
        }
        std::fs::write(&stray, "kept").expect("a stray file");
        let now = std::time::SystemTime::now();

        test_env::prune_stale_runs(parent.path(), &own, now);
        assert!(other.exists(), "a run younger than a day is kept");

        let later = now + test_env::STALE_RUN_AGE + std::time::Duration::from_secs(60);
        test_env::prune_stale_runs(parent.path(), &own, later);
        assert_eq!(
            [own.exists(), other.exists(), stray.exists()],
            [true, false, true]
        );
    }

    /// A run is judged by the newest of its root and the entries in it, so a
    /// live run whose root last changed more than a day ago, but whose
    /// threads still write, is kept (PERSO-410).
    #[test]
    fn a_run_whose_root_is_old_but_whose_entries_are_fresh_is_kept() {
        let parent = tempfile::tempdir().expect("tempdir");
        let own = parent.path().join("1-2");
        let other = parent.path().join("3-4");
        let (home, thread) = (other.join("sandbox-home"), other.join("main"));
        for dir in [&own, &home, &thread] {
            std::fs::create_dir_all(dir).expect("a run dir");
        }
        let now = std::time::SystemTime::now();
        let old = now - test_env::STALE_RUN_AGE - std::time::Duration::from_secs(60);
        let age = |dir: &std::path::Path| {
            std::fs::File::open(dir)
                .and_then(|f| f.set_modified(old))
                .expect("an aged dir");
        };
        age(&home);
        age(&other);

        test_env::prune_stale_runs(parent.path(), &own, now);
        assert!(other.exists(), "a thread wrote under it within the day");

        age(&thread);
        age(&other);
        test_env::prune_stale_runs(parent.path(), &own, now);
        assert!(!other.exists(), "nothing in it changed for a day");
    }

    /// A run's directory carries its start time beside the pid, so two runs
    /// with one pid get two names (PERSO-410).
    #[test]
    fn two_runs_with_one_pid_get_two_directories() {
        let start =
            std::time::UNIX_EPOCH + std::time::Duration::from_nanos(1_700_000_000_123_456_789);
        let later = start + std::time::Duration::from_nanos(1);
        assert_eq!(test_env::run_dir_name(42, start), "42-1700000000123456789");
        assert_ne!(
            test_env::run_dir_name(42, start),
            test_env::run_dir_name(42, later)
        );
        assert!(test_env::run_root()
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(&format!("{}-", std::process::id()))));
    }

    #[test]
    fn data_dir_env_override() {
        let _o = test_env::DataDirOverride::set("/tmp/mailypoppins-test");
        assert_eq!(
            mailypoppins_data_dir(),
            PathBuf::from("/tmp/mailypoppins-test")
        );
    }

    #[test]
    fn account_dir_layout() {
        let _o = test_env::DataDirOverride::set("/tmp/x");
        assert_eq!(account_dir("alice"), PathBuf::from("/tmp/x/accounts/alice"));
        assert_eq!(
            drafts_dir("alice"),
            PathBuf::from("/tmp/x/accounts/alice/drafts")
        );
        assert_eq!(
            contacts_cache_path("alice"),
            PathBuf::from("/tmp/x/accounts/alice/contacts-cache.json")
        );
        assert_eq!(
            store_path("alice"),
            PathBuf::from("/tmp/x/accounts/alice/store.sqlite3")
        );
        assert_eq!(
            blobs_dir("alice"),
            PathBuf::from("/tmp/x/accounts/alice/blobs")
        );
        assert_eq!(tokens_dir(), PathBuf::from("/tmp/x/tokens"));
        assert_eq!(logs_dir(), PathBuf::from("/tmp/x/logs"));
    }

    #[test]
    fn latest_log_file_picks_newest_and_handles_missing_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let tmp = tmp.path().join("data");
        let _o = test_env::DataDirOverride::set(&tmp);

        // Missing logs dir -> None, no crash.
        assert_eq!(latest_log_file(), None);

        // Empty logs dir -> None.
        fs::create_dir_all(logs_dir()).unwrap();
        assert_eq!(latest_log_file(), None);

        // Newest daily file wins; non-matching files are ignored.
        fs::write(logs_dir().join("mailypoppins-2026-05-01.log"), "").unwrap();
        fs::write(logs_dir().join("mailypoppins-2026-05-03.log"), "").unwrap();
        fs::write(logs_dir().join("mailypoppins-2026-05-02.log"), "").unwrap();
        fs::write(logs_dir().join("unrelated.txt"), "").unwrap();
        assert_eq!(
            latest_log_file(),
            Some(logs_dir().join("mailypoppins-2026-05-03.log"))
        );
    }

    #[test]
    fn reject_legacy_directories_block() {
        let toml = r#"
[[accounts]]
name = "x"

[accounts.directories]
root = "~/notes/email"
"#;
        let path = std::path::PathBuf::from("/tmp/fake.toml");
        let err = reject_legacy_keys(toml, &path).unwrap_err();
        assert!(err.to_string().contains("directories"));
    }

    #[test]
    fn reject_legacy_local_field() {
        let toml = r#"
[[accounts]]
name = "x"

[accounts.mailboxes.inbox]
server = "INBOX"
local = "inbox"
"#;
        let path = std::path::PathBuf::from("/tmp/fake.toml");
        let err = reject_legacy_keys(toml, &path).unwrap_err();
        assert!(err.to_string().contains("local"));
    }

    #[test]
    fn reject_legacy_passes_clean_config() {
        let toml = r#"
[[accounts]]
name = "x"

[accounts.smtp]
host = "smtp.example.com"

[accounts.mailboxes.inbox]
server = "INBOX"
"#;
        let path = std::path::PathBuf::from("/tmp/fake.toml");
        assert!(reject_legacy_keys(toml, &path).is_ok());
    }

    // -----------------------------------------------------------------------
    // config_warnings: every key the load ignores (PERSO-118)
    // -----------------------------------------------------------------------

    /// The shape the ticket was found with: a named table where an `extra`
    /// entry was meant, on the second of two accounts.
    const STRAY_MAILBOX: &str = r#"
[[accounts]]
name = "home"

[accounts.mailboxes.inbox]
server = "INBOX"

[[accounts]]
name = "tum"

[accounts.mailboxes.inbox]
server = "INBOX"

[accounts.mailboxes.spesen]
server = "Spesen"

[[accounts.mailboxes.extra]]
server = "Projects"
"#;

    #[test]
    fn config_warnings_names_a_stray_mailbox_table_and_its_account() {
        let warnings = config_warnings(STRAY_MAILBOX);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("account \"tum\""), "{}", warnings[0]);
        assert!(
            warnings[0].contains("accounts.mailboxes.spesen"),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].contains("[[accounts.mailboxes.extra]]"),
            "the warning names the list the entry belongs in: {}",
            warnings[0]
        );
    }

    /// Every key the types know, at every level, the legacy flattened
    /// signature tables and a hook's free-form `headers` map included: a
    /// realistic config yields no warning at all.
    const EVERY_KEY: &str = r#"
theme = "mailypoppins"
glyphs = "plain"
notifications = true
secrets_backend = "keyring"

[email]
font_family = "Georgia, serif"
font_size = "15px"
include_signature = false
send_hold_secs = 10

[retention]
metadata_horizon_days = 0
body_horizon_days = 365
attachment_horizon_days = 90
max_disk_bytes = 5000000000

[[accounts]]
name = "tum"
default_from = "Sylvain <s@tum.example>"
auth_method = "password"
save_to_sent = "never"

[accounts.smtp]
host = "smtp.tum.example"
port = 587
username = "s"
accept_invalid_certs = false

[accounts.imap]
host = "imap.tum.example"
port = 993
username = "s"
accept_invalid_certs = false
fetch_concurrency = 2
body_fetch_deadline_secs = 60
sync_interval_secs = 600

[accounts.mailboxes.inbox]
server = "INBOX"
[accounts.mailboxes.archive]
server = "Archive"
[accounts.mailboxes.sent]
server = "Sent"
[accounts.mailboxes.drafts]
server = "Drafts"
[accounts.mailboxes.trash]
server = "Trash"
[accounts.mailboxes.junk]
server = "Spam"
[[accounts.mailboxes.extra]]
server = "Spesen"
[[accounts.mailboxes.override]]
match = "Labels/*"
policy = "ignore"

[accounts.signatures]
default = "work"
[accounts.signatures.work]
name = "Work"
text = "Best regards"
[accounts.signatures.short]
path = "~/sig.md"

[accounts.retention]
body_horizon_days = 30

[[accounts.hooks]]
name = "invoices"
mailbox = "Spesen"
exec = ["/usr/local/bin/file-invoice"]
timeout_secs = 30
[accounts.hooks.match]
authenticated_from = ["billing@vendor.example"]
authserv_id = "mx.tum.example"
accept_spf = true
to = ["s+invoices@tum.example"]
subject = "(?i)rechnung"
[accounts.hooks.match.headers]
X-Mailer = "Vendor"

[[accounts]]
name = "hines"
auth_method = "graph"

[accounts.oauth2]
client_id = "00000000-0000-0000-0000-000000000000"
tenant_id = "common"
"#;

    #[test]
    fn config_warnings_is_silent_on_a_config_that_uses_every_key() {
        let config: GlobalConfig = toml::from_str(EVERY_KEY).expect("the fixture parses");
        validate_hooks(&config).expect("and its hook is one the daemon runs");
        assert_eq!(config_warnings(EVERY_KEY), Vec::<String>::new());
        assert!(config_warnings("theme = \"terminal\"\n").is_empty());
        assert!(config_warnings("[[accounts]\nbroken").is_empty());
    }

    /// The TUI's icon set (PERSO-429) reads as written, and a config without
    /// the key leaves it empty, which the TUI takes as the Nerd Font set.
    #[test]
    fn the_glyphs_key_reads_as_written_and_defaults_to_empty() {
        let plain: GlobalConfig = toml::from_str("glyphs = \"plain\"\n").unwrap();
        assert_eq!(plain.glyphs, "plain");
        let unset: GlobalConfig = toml::from_str("theme = \"terminal\"\n").unwrap();
        assert_eq!(unset.glyphs, "");
        assert!(config_warnings("glyphs = \"plain\"\n").is_empty());
    }

    /// The override globs (#0141): `*` spans the delimiter, `?` is one
    /// character, and the match ignores case.
    #[test]
    fn override_globs_match_server_names() {
        assert!(glob_matches("Labels/*", "Labels/AI"));
        assert!(glob_matches("labels/*", "LABELS/Receipt"));
        assert!(glob_matches("*", "INBOX/reimbursements"));
        assert!(glob_matches("Sync Issues*", "Sync Issues/Conflicts"));
        assert!(glob_matches("Archive?", "Archive1"));
        assert!(!glob_matches("Archive?", "Archive"));
        assert!(!glob_matches("Labels/*", "Labels"));
        assert!(glob_matches("*Items", "Deleted Items"));
        assert!(glob_matches("a*b*c", "aXbYbZc"));
        assert!(!glob_matches("a*b*c", "aXbYbZ"));
    }

    /// An override entry parses with its policy spelled as on the wire.
    #[test]
    fn a_mailbox_override_parses() {
        let config: GlobalConfig = toml::from_str(
            "[[accounts]]\nname = \"p\"\n[[accounts.mailboxes.override]]\nmatch = \"Labels/*\"\npolicy = \"status-only\"\n",
        )
        .unwrap();
        assert_eq!(
            config.accounts[0].mailboxes.overrides,
            [MailboxOverride {
                pattern: "Labels/*".to_string(),
                policy: FolderPolicy::StatusOnly,
            }]
        );
    }

    #[test]
    fn config_warnings_names_a_top_level_typo() {
        let warnings = config_warnings("notifcations = true\n\n[emial]\nfont_size = \"14px\"\n");
        assert_eq!(
            warnings,
            [
                "unknown key `notifcations` is ignored",
                "unknown key `emial` is ignored"
            ]
        );
        assert_eq!(
            config_warnings("[email]\nsend_hold_sec = 5\n"),
            ["unknown key `email.send_hold_sec` is ignored"]
        );
    }

    #[test]
    fn config_warnings_names_an_account_typo_by_the_account() {
        let toml = "[[accounts]]\nname = \"home\"\n\n[[accounts]]\nname = \"tum\"\ndefault_form = \"x\"\n\n[accounts.imap]\nsync_intervall_secs = 60\n\n[accounts.oauth2]\nclient = \"x\"\n";
        assert_eq!(
            config_warnings(toml),
            [
                "account \"tum\": unknown key `accounts.default_form` is ignored",
                "account \"tum\": unknown key `accounts.imap.sync_intervall_secs` is ignored",
                "account \"tum\": unknown key `accounts.oauth2.client` is ignored",
            ]
        );
    }

    #[test]
    fn config_warnings_names_the_entry_of_an_inner_array_of_tables() {
        let toml = "[[accounts]]\nname = \"tum\"\n\n[[accounts.hooks]]\nname = \"a\"\nexec = [\"x\"]\n\n[[accounts.hooks]]\nname = \"b\"\nexec = [\"x\"]\n[accounts.hooks.mtach]\nto = [\"x\"]\n";
        assert_eq!(
            config_warnings(toml),
            ["account \"tum\": unknown key `accounts.hooks.mtach` (entry 2 of `accounts.hooks`) is ignored"]
        );
    }

    #[test]
    fn config_warnings_falls_back_to_the_account_position_without_a_name() {
        let warnings = config_warnings("[[accounts]]\n[accounts.mailboxes]\ndraft = 1\n");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].starts_with("account #1:"), "{}", warnings[0]);
    }

    /// The warning does not cost the load: the account and its known
    /// mailboxes still come through.
    #[test]
    fn a_stray_mailbox_table_warns_and_still_loads() {
        let home = tempfile::tempdir().unwrap();
        let env = test_env::ConfigDirOverride::new(home.path());
        let dir = home.path().join("cfg");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.toml"), STRAY_MAILBOX).unwrap();
        env.set_config_dir(&dir);

        let (config, warnings) = load_global_config_with_warnings().expect("loads");
        assert_eq!(config.accounts.len(), 2);
        assert_eq!(
            all_configured_mailboxes(&config.accounts[1])
                .iter()
                .map(|(_, m)| m.server.as_str())
                .collect::<Vec<_>>(),
            ["INBOX", "Projects"]
        );
        assert_eq!(warnings, config_warnings(STRAY_MAILBOX));
        assert!(load_global_config().is_ok());
    }

    // -----------------------------------------------------------------------
    // Config deserialization edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn test_parse_config_with_custom_email_settings() {
        let toml_str = r#"
[email]
font_family = "Georgia, serif"
font_size = "14px"
include_signature = false

[[accounts]]
name = "test"

[accounts.smtp]
host = "smtp.example.com"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.email.font_family, "Georgia, serif");
        assert_eq!(config.email.font_size, "14px");
        assert!(!config.email.include_signature);
    }

    #[test]
    fn test_parse_config_with_extra_mailboxes() {
        let toml_str = r#"
[[accounts]]
name = "test"

[accounts.smtp]
host = "smtp.example.com"

[accounts.mailboxes.inbox]
server = "INBOX"

[[accounts.mailboxes.extra]]
server = "Spam"

[[accounts.mailboxes.extra]]
server = "Newsletters"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        let extras = config.accounts[0].mailboxes.extra.as_ref().unwrap();
        assert_eq!(extras.len(), 2);
        assert_eq!(extras[0].server, "Spam");
        assert_eq!(extras[1].server, "Newsletters");
    }

    #[test]
    fn test_default_account() {
        let config = GlobalConfig {
            accounts: vec![
                AccountConfig {
                    name: "first".to_string(),
                    ..Default::default()
                },
                AccountConfig {
                    name: "second".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(default_account(&config).unwrap().name, "first");
    }

    #[test]
    fn test_default_account_empty() {
        let config = GlobalConfig::default();
        assert!(default_account(&config).is_none());
    }

    // -----------------------------------------------------------------
    // Retention config
    // -----------------------------------------------------------------

    #[test]
    fn retention_absent_section_yields_documented_defaults() {
        let toml_str = r#"
[[accounts]]
name = "test"

[accounts.smtp]
host = "smtp.example.com"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.retention, RetentionConfig::default());

        let policy = retention_for(&config, &config.accounts[0]).unwrap();
        assert_eq!(policy, RetentionPolicy::default());
        assert_eq!(
            policy.metadata_horizon_days, 0,
            "metadata defaults to keep-all"
        );
        assert_eq!(policy.body_horizon_days, 365);
        assert_eq!(policy.attachment_horizon_days, 90);
        assert_eq!(
            policy.max_disk_bytes, 10_000_000_000,
            "#0060 signed-off 10 GB default"
        );
    }

    #[test]
    fn retention_every_field_round_trips() {
        let toml_str = r#"
[retention]
metadata_horizon_days = 3650
body_horizon_days = 180
attachment_horizon_days = 30
max_disk_bytes = 2000000000

[[accounts]]
name = "test"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.retention.metadata_horizon_days, Some(3650));
        assert_eq!(config.retention.body_horizon_days, Some(180));
        assert_eq!(config.retention.attachment_horizon_days, Some(30));
        assert_eq!(config.retention.max_disk_bytes, Some(2_000_000_000));

        let policy = retention_for(&config, &config.accounts[0]).unwrap();
        assert_eq!(
            policy,
            RetentionPolicy {
                metadata_horizon_days: 3650,
                body_horizon_days: 180,
                attachment_horizon_days: 30,
                max_disk_bytes: 2_000_000_000,
            }
        );
    }

    #[test]
    fn retention_account_overrides_the_global_field_by_field() {
        let toml_str = r#"
[retention]
body_horizon_days = 180
max_disk_bytes = 2000000000

[[accounts]]
name = "inherits"

[[accounts]]
name = "overrides"

[accounts.retention]
attachment_horizon_days = 7
max_disk_bytes = 500000000
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();

        let inherits = retention_for(&config, &config.accounts[0]).unwrap();
        assert_eq!(inherits.body_horizon_days, 180);
        assert_eq!(
            inherits.attachment_horizon_days, 90,
            "falls back to the default"
        );
        assert_eq!(inherits.max_disk_bytes, 2_000_000_000);

        let overrides = retention_for(&config, &config.accounts[1]).unwrap();
        assert_eq!(overrides.attachment_horizon_days, 7);
        assert_eq!(overrides.max_disk_bytes, 500_000_000);
        assert_eq!(
            overrides.body_horizon_days, 180,
            "unset account fields keep the global value"
        );
        assert_eq!(overrides.metadata_horizon_days, 0);
    }

    #[test]
    fn retention_zero_horizon_means_keep_all() {
        let toml_str = r#"
[retention]
body_horizon_days = 0
attachment_horizon_days = 0

[[accounts]]
name = "test"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        let policy = retention_for(&config, &config.accounts[0]).unwrap();
        assert_eq!(policy.body_horizon_days, 0);
        assert_eq!(policy.attachment_horizon_days, 0);
    }

    #[test]
    fn retention_out_of_range_horizon_is_rejected_clearly() {
        let toml_str = r#"
[retention]
body_horizon_days = 40000

[[accounts]]
name = "test"
"#;
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        let err = validate_retention(&config).unwrap_err().to_string();
        assert!(
            err.contains("body_horizon_days"),
            "missing field name: {err}"
        );
        assert!(err.contains("40000"), "missing offending value: {err}");
        assert!(err.contains("36500"), "missing allowed range: {err}");
    }

    #[test]
    fn retention_out_of_range_disk_budget_is_rejected_clearly() {
        for value in ["1000", "9000000000000"] {
            let toml_str = format!(
                "[[accounts]]\nname = \"test\"\n\n[accounts.retention]\nmax_disk_bytes = {value}\n"
            );
            let config: GlobalConfig = toml::from_str(&toml_str).unwrap();
            let err = validate_retention(&config).unwrap_err();
            let msg = format!("{err:#}");
            assert!(msg.contains("max_disk_bytes"), "missing field name: {msg}");
            assert!(msg.contains(value), "missing offending value: {msg}");
            assert!(msg.contains("test"), "missing account name: {msg}");
        }
    }

    #[test]
    fn retention_negative_value_is_rejected_at_parse_time() {
        let toml_str = r#"
[retention]
body_horizon_days = -1
"#;
        let err = toml::from_str::<GlobalConfig>(toml_str)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("body_horizon_days"),
            "parse error should name the field: {err}"
        );
    }

    #[test]
    fn retention_global_is_validated_without_any_account() {
        let toml_str = "[retention]\nmax_disk_bytes = 1\n";
        let config: GlobalConfig = toml::from_str(toml_str).unwrap();
        assert!(config.accounts.is_empty());
        assert!(validate_retention(&config).is_err());
    }

    #[test]
    fn test_is_loopback_host() {
        // Loopback: localhost, 127.0.0.0/8, ::1
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("LOCALHOST"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("127.1.2.3"));
        assert!(is_loopback_host("::1"));
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host(" localhost "));

        // Not loopback
        assert!(!is_loopback_host("smtp.example.com"));
        assert!(!is_loopback_host("192.168.1.10"));
        assert!(!is_loopback_host("128.0.0.1"));
        assert!(!is_loopback_host("::2"));
        assert!(!is_loopback_host("localhost.evil.com"));
        assert!(!is_loopback_host(""));
    }

    #[test]
    fn test_ensure_invalid_certs_allowed() {
        assert!(ensure_invalid_certs_allowed("127.0.0.1").is_ok());
        assert!(ensure_invalid_certs_allowed("localhost").is_ok());
        let err = ensure_invalid_certs_allowed("imap.example.com").unwrap_err();
        assert!(err.to_string().contains("accept_invalid_certs"));
        assert!(err.to_string().contains("imap.example.com"));
    }

    // -----------------------------------------------------------------------
    // resolve_signature_markdown (#0099, app-managed storage since #0107)
    // -----------------------------------------------------------------------

    /// Redirects `config_dir()` (signature files) and `mailypoppins_data_dir()`
    /// (the state file holding the default) into one tempdir.
    struct SigFixture {
        _dir: tempfile::TempDir,
        _config: test_env::ConfigDirOverride,
        _data: test_env::TestDataDir,
    }

    fn sig_fixture() -> SigFixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = test_env::ConfigDirOverride::new(dir.path());
        config.set_config_dir(&dir.path().join("config"));
        SigFixture {
            _dir: dir,
            _config: config,
            _data: test_env::TestDataDir::new(),
        }
    }

    /// Writes a signature file and makes it the account's default.
    fn account_with_signature(content: &str) -> AccountConfig {
        crate::signatures::write("default", content).unwrap();
        crate::signatures::set_default_signature("work", Some("default")).unwrap();
        AccountConfig {
            name: "work".to_string(),
            ..Default::default()
        }
    }

    /// A line-oriented block keeps its breaks: each non-blank line followed by
    /// another non-blank line gets a hard break, blank lines stay as they are,
    /// and the last line of a block is not padded (#0106).
    #[test]
    fn to_hard_breaks_forces_line_breaks_within_a_block() {
        let sig = "Sylvain Hellin\nManaging Director\n\nTUM\nArcisstrasse 21";
        assert_eq!(
            to_hard_breaks(sig),
            "Sylvain Hellin  \nManaging Director\n\nTUM  \nArcisstrasse 21"
        );
    }

    /// Running it twice changes nothing (a padded line already ends in a space),
    /// and the paragraph break between blocks is preserved.
    #[test]
    fn to_hard_breaks_is_idempotent_and_keeps_blank_lines() {
        let once = to_hard_breaks("a\nb\n\nc");
        assert_eq!(to_hard_breaks(&once), once);
        assert!(once.contains("\n\n"), "paragraph break lost: {once:?}");
    }

    /// The RFC 3676 delimiter line ends in one space already, so it is left
    /// exactly as authored rather than padded to a two-space hard break.
    #[test]
    fn to_hard_breaks_preserves_the_signature_delimiter() {
        assert_eq!(to_hard_breaks("-- \nAlice"), "-- \nAlice");
    }

    /// End to end: a multi-line signature file comes back hard-broken, which
    /// is the #0106 normalisation #0107 left untouched.
    #[test]
    fn resolve_signature_markdown_hard_breaks_a_multiline_sig() {
        let _fx = sig_fixture();
        let account = account_with_signature("Sylvain Hellin\nManaging Director");
        assert_eq!(
            resolve_signature_markdown(&account, None).as_deref(),
            Some("Sylvain Hellin  \nManaging Director")
        );
    }

    /// The file's trailing whitespace is trimmed so the caller owns the
    /// spacing around the block.
    #[test]
    fn resolve_signature_reads_the_file_and_trims_trailing_ws() {
        let _fx = sig_fixture();
        let account = account_with_signature("-- \nBob from a file\n\n");
        assert_eq!(
            resolve_signature_markdown(&account, None).as_deref(),
            Some("-- \nBob from a file")
        );
    }

    /// An explicit name wins over the account's recorded default.
    #[test]
    fn resolve_signature_honours_an_explicit_name() {
        let _fx = sig_fixture();
        let account = account_with_signature("the default");
        crate::signatures::write("other", "the other one").unwrap();
        assert_eq!(
            resolve_signature_markdown(&account, Some("other")).as_deref(),
            Some("the other one")
        );
    }

    /// An HTML signature file is converted to Markdown at resolve time, so the
    /// editable draft and both MIME parts never see raw HTML (#0102 follow-up).
    #[test]
    fn resolve_signature_converts_html_to_markdown() {
        let _fx = sig_fixture();
        let account = account_with_signature(
            "<p>--<br>\nRobin<br>\n<a href=\"mailto:robin@example.com\">robin@example.com</a></p>",
        );
        let md = resolve_signature_markdown(&account, None).expect("signature resolves");
        assert!(
            !md.contains('<'),
            "raw HTML leaked into the signature: {md:?}"
        );
        assert!(
            md.contains("[robin@example.com](mailto:robin@example.com)"),
            "link not preserved as Markdown: {md:?}"
        );
    }

    /// An account with no default and no explicit name resolves to `None`.
    #[test]
    fn resolve_signature_is_none_when_unconfigured() {
        let _fx = sig_fixture();
        let account = AccountConfig {
            name: "work".to_string(),
            ..Default::default()
        };
        assert!(resolve_signature_markdown(&account, None).is_none());
    }

    /// A name with no file behind it resolves to `None` rather than an empty
    /// signature block.
    #[test]
    fn resolve_signature_is_none_for_a_missing_file() {
        let _fx = sig_fixture();
        let account = AccountConfig {
            name: "work".to_string(),
            ..Default::default()
        };
        assert!(resolve_signature_markdown(&account, Some("ghost")).is_none());
    }

    /// An empty signature file is no signature.
    #[test]
    fn resolve_signature_is_none_for_an_empty_file() {
        let _fx = sig_fixture();
        let account = account_with_signature("   \n\n");
        assert!(resolve_signature_markdown(&account, None).is_none());
    }

    /// The legacy `[accounts.signatures]` tables no longer resolve anything:
    /// only the migration reads them (#0107).
    #[test]
    fn resolve_signature_ignores_the_legacy_config_tables() {
        let _fx = sig_fixture();
        let mut entries = HashMap::new();
        entries.insert(
            "default".to_string(),
            SignatureEntry {
                name: None,
                text: Some("-- \nFrom config".to_string()),
                path: None,
            },
        );
        let account = AccountConfig {
            name: "work".to_string(),
            signatures: SignaturesConfig {
                default: Some("default".to_string()),
                entries,
            },
            ..Default::default()
        };
        assert!(resolve_signature_markdown(&account, None).is_none());
    }
}

/// Resolve an account's signature to Markdown text (#0099, storage moved in
/// #0107).
///
/// The signature is a Markdown snippet appended to the draft body at
/// creation (compose, reply, forward), so it is visible and editable rather
/// than injected at send time. `signature_name` picks a signature file by
/// name; `None` uses the account's recorded default. The source is
/// `config_dir()/signatures/<name>.md` and the default comes from the app
/// state file, both via [`crate::signatures`]. Trailing whitespace is trimmed
/// so the caller controls the spacing around the block.
///
/// Returns `None` (no signature block) when the account has no default and no
/// name was given, when the named file does not exist (which logs: by the time
/// this runs the TUI owns the terminal, so stderr would be noise), or when the
/// file is empty.
pub fn resolve_signature_markdown(
    account: &AccountConfig,
    signature_name: Option<&str>,
) -> Option<String> {
    let sig_name = signature_name
        .map(|s| s.to_string())
        .or_else(|| crate::signatures::default_signature_name(&account.name))?;

    let Some(content) = crate::signatures::read(&sig_name) else {
        log::warn!(
            "[signatures] account '{}' names signature '{sig_name}', but {} does not exist",
            account.name,
            crate::signatures::signature_file(&sig_name).display()
        );
        return None;
    };

    let content = content.trim_end();
    if content.is_empty() {
        return None;
    }
    Some(signature_source_to_markdown(content))
}

/// The signature a new draft body carries (#0099), honouring the global
/// `--no-signature` / `--signature <name>` flags and the `include_signature`
/// setting.
///
/// `None` means no signature block: the user opted out, or nothing is
/// configured. One owner for the rule, because both ends of the socket apply
/// it now - the CLI for `mp draft send` and `mp event respond`, the daemon for the drafts
/// `draft.create`, `draft.reply` and `draft.forward` write (P4-U6) - and two
/// copies would drift the day a flag gains a meaning.
pub fn body_signature(
    account: &AccountConfig,
    no_signature: bool,
    signature_name: Option<&str>,
    email: &EmailSettings,
) -> Option<String> {
    if no_signature {
        None
    } else if email.include_signature {
        resolve_signature_markdown(account, signature_name)
    } else {
        // include_signature is off, but an explicit --signature still selects one.
        signature_name.and_then(|name| resolve_signature_markdown(account, Some(name)))
    }
}

/// Normalise a signature source to Markdown with hard line breaks.
///
/// A signature is stored verbatim (inline `text` or a file at `path`) and may be
/// an HTML fragment (the common case for a rich signature exported from a mail
/// client) or already Markdown/plain text. The draft body the user edits, and
/// both outgoing MIME parts, are Markdown, so an HTML source is converted here
/// (`parse::html_to_markdown`, links preserved as `[text](url)`) and anything
/// else is taken as-is. This is the single point where every caller (draft
/// creation, direct sends, invites) gets its Markdown.
///
/// The result is then run through [`to_hard_breaks`]: a signature is
/// line-oriented, but CommonMark collapses a run of single-`\n` lines into one
/// wrapped paragraph (#0106), so without this the name, title, address and link
/// lines render as one blob. Forcing hard breaks keeps the authored layout in
/// the HTML part.
pub fn signature_source_to_markdown(source: &str) -> String {
    let markdown = if crate::parse::looks_like_html(source) {
        crate::parse::html_to_markdown(source)
    } else {
        source.to_string()
    };
    to_hard_breaks(&markdown)
}

/// Append the two trailing spaces that make a CommonMark hard break to every
/// non-blank line followed by another non-blank line, so a line-oriented block
/// survives Markdown rendering as separate lines rather than one wrapped
/// paragraph (#0106).
///
/// Blank lines are paragraph breaks and are left alone, so the spacing between
/// signature blocks is preserved. A line that already ends in a space is left
/// untouched: that covers a line already carrying a hard break and the RFC 3676
/// signature delimiter (two hyphens and a space), whose trailing space must
/// stay exactly one. The padding is meaningful only in the HTML part; the
/// `text/plain` part carries it as invisible trailing whitespace.
fn to_hard_breaks(markdown: &str) -> String {
    let lines: Vec<&str> = markdown.split('\n').collect();
    let mut out = String::with_capacity(markdown.len() + lines.len() * 2);
    for (i, line) in lines.iter().enumerate() {
        out.push_str(line);
        let this_nonblank = !line.trim().is_empty();
        let next_nonblank = lines.get(i + 1).is_some_and(|n| !n.trim().is_empty());
        if this_nonblank && next_nonblank && !line.ends_with(' ') {
            out.push_str("  ");
        }
        if i + 1 < lines.len() {
            out.push('\n');
        }
    }
    out
}
