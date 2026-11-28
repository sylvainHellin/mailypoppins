use std::path::Path;

use anyhow::Result;
use colored::*;

use std::collections::HashMap;

use mp_protocol::account::{AccountCredential, AccountCredentials, TokenState};
use mp_protocol::signature::SignatureFile;

use crate::config::{
    all_configured_mailboxes, blobs_dir, config_path, drafts_dir, mailypoppins_data_dir,
    retention_for, store_path, AccountConfig, AuthMethod, GlobalConfig,
};
use crate::store::sweep::human_bytes;
use mp_protocol::state::MailboxRow;

/// A horizon in days, with `0` spelled as the keep-all it means.
fn horizon_label(days: u32) -> String {
    if days == 0 {
        "0 (keep all)".to_string()
    } else {
        format!("{days}")
    }
}

/// The signatures `mp config show` lists, as the daemon answered for them:
/// every file with its content (`signature.read`) and each account's default
/// (`signature.list`).
#[derive(Clone, Debug, Default)]
pub struct Signatures {
    /// Every signature, in name order.
    pub files: Vec<SignatureFile>,
    /// Each account's default, `None` when it has none.
    pub defaults: HashMap<String, Option<String>>,
}

/// The daemon's answer about `account`, `None` when it named no such account.
fn credential_of<'a>(
    credentials: &'a AccountCredentials,
    account: &str,
) -> Option<&'a AccountCredential> {
    credentials.accounts.iter().find(|c| c.account == account)
}

/// The `[smtp]` password column: stored or not, never the value.
fn smtp_password_line(credential: Option<&AccountCredential>) -> String {
    match credential.and_then(|c| c.smtp_password) {
        Some(true) => "****".green().to_string(),
        _ => "(not set)".red().to_string(),
    }
}

/// The `[imap]` password column, which falls back to the SMTP password when
/// the account has no IMAP one of its own.
fn imap_password_line(credential: Option<&AccountCredential>) -> String {
    match credential.map(|c| (c.imap_password, c.smtp_password)) {
        Some((Some(true), _)) => "****".green().to_string(),
        Some((_, Some(true))) => format!("{} (falls back to smtp)", "****".green()),
        _ => "(not set)".red().to_string(),
    }
}

/// The `[oauth2]` token line of a Graph account.
fn token_line(credential: Option<&AccountCredential>) -> String {
    match credential.and_then(|c| c.token) {
        Some(TokenState::Valid) => "valid".green().to_string(),
        Some(TokenState::Expired) => format!("{} (run `mp config oauth2-login`)", "expired".red()),
        Some(TokenState::Invalid) => {
            format!("{} (corrupt or undecryptable cache file)", "invalid".red())
        }
        Some(TokenState::NotCached) | None => {
            format!("{} (run `mp config oauth2-login`)", "not cached".red())
        }
    }
}

/// The re-login prompt of an account whose sign-in lacks a scope its calendar
/// needs (PERSO-200), `None` when the daemon reported nothing missing.
fn missing_scope_line(account: &str, credential: Option<&AccountCredential>) -> Option<String> {
    credential
        .filter(|c| !c.missing_scopes.is_empty())
        .map(|_| {
            format!(
                "{} {}",
                "\u{26a0}".yellow(),
                crate::oauth2::calendar_relogin_prompt(account)
            )
        })
}

/// The `calendar_backend` line (PERSO-200): the resolved backend, marked when
/// it is the default the auth method implies.
fn calendar_backend_line(account: &AccountConfig) -> String {
    let kind = account.calendar_backend();
    let mut line = format!("calendar_backend = {}", kind.as_str());
    if account.calendar_backend.is_none() {
        line.push_str(&" (default)".dimmed().to_string());
    }
    line
}

/// The `[ews]` lines of an account whose calendar backend is EWS
/// (PERSO-256): the endpoint, the login name, the stored password the login
/// uses and the delegate calendars when it lists any, or the sentence saying
/// what `[accounts.ews]` lacks. Empty for every other backend.
fn ews_lines(account: &AccountConfig) -> Vec<String> {
    if account.calendar_backend() != crate::config::CalendarBackendKind::Ews {
        return Vec::new();
    }
    match crate::config::EwsLogin::of(account) {
        Ok(login) => {
            let mut lines = vec![
                "[ews]".bold().to_string(),
                format!("  endpoint      = {}", login.endpoint),
                format!("  username      = {}", login.username),
                format!("  password_from = {}", login.password_from.as_str()),
            ];
            if !login.delegate_calendars.is_empty() {
                lines.push(format!(
                    "  delegate_calendars = {}",
                    login.delegate_calendars.join(", ")
                ));
            }
            lines
        }
        Err(err) => vec![format!("{} {err}", "\u{26a0}".yellow())],
    }
}

/// The `[caldav]` lines of an account whose calendar backend is CalDAV
/// (PERSO-257): the URL, the login name and the stored password the login
/// uses, or the sentence saying what `[accounts.caldav]` lacks. Empty for
/// every other backend.
fn caldav_lines(account: &AccountConfig) -> Vec<String> {
    if account.calendar_backend() != crate::config::CalendarBackendKind::Caldav {
        return Vec::new();
    }
    match crate::config::CaldavLogin::of(account) {
        Ok(login) => vec![
            "[caldav]".bold().to_string(),
            format!("  url           = {}", login.url),
            format!("  username      = {}", login.username),
            format!("  password_from = {}", login.password_from.as_str()),
        ],
        Err(err) => vec![format!("{} {err}", "\u{26a0}".yellow())],
    }
}

/// Print the config file path.
pub fn cmd_config_path() {
    println!("{}", config_path().display());
}

/// What the daemon said about each account's folders, for `[folders]`: the
/// rows of `mailbox.list` with `ignored: true`, or why there are none.
pub type AccountFolders = HashMap<String, Result<Vec<MailboxRow>, String>>;

/// The `[folders]` lines of one account: every folder of the last listing
/// with its policy and, for a role folder, the role (#0141).
pub fn folder_lines(rows: &[MailboxRow]) -> Vec<String> {
    let rows: Vec<(&str, &MailboxRow)> = rows
        .iter()
        .filter_map(|row| Some((row.server.as_deref()?, row)))
        .collect();
    let width = rows
        .iter()
        .map(|(server, _)| server.len())
        .max()
        .unwrap_or(0);
    rows.iter()
        .map(|(server, row)| {
            let line = format!("{server:width$}  {}", row.policy);
            if row.role == "other" {
                line
            } else {
                format!("{line:width2$}  {}", row.role, width2 = width + 2 + 11)
            }
        })
        .collect()
}

/// Display the resolved config with masked passwords.
///
/// The configuration and the path it came from are the caller's, because since
/// P4-U14 they come off the wire: `mp config show` renders `config.get`'s
/// effective configuration, which is the loaded document after serde defaults
/// (`docs/daemon-protocol.md`), rather than re-reading the file the daemon owns.
/// Whether each password and token is there is `account.credentials`'s answer,
/// so this process reads no secret and no token cache of its own.
/// `folders` is each account's folder list the same way, from `mailbox.list`.
pub fn cmd_config_show(
    config: &GlobalConfig,
    path: &Path,
    credentials: &AccountCredentials,
    signatures: &Signatures,
    folders: &AccountFolders,
) -> Result<()> {
    println!("{}", "=== mailypoppins configuration ===".bold().cyan());
    println!("{}: {}", "Config file".bold(), path.display());
    println!(
        "{}: {}",
        "Data dir".bold(),
        mailypoppins_data_dir().display()
    );

    let theme_name = if config.theme.is_empty() {
        format!("{} (default)", crate::tui::theme::DEFAULT_THEME_NAME)
    } else {
        config.theme.clone()
    };
    println!("{}: {}", "Theme".bold(), theme_name);
    println!("{}: {}", "Notifications".bold(), config.notifications);

    println!("\n{}", "[email]".bold());
    println!("  font_family       = {}", config.email.font_family);
    println!("  font_size         = {}", config.email.font_size);
    println!("  include_signature = {}", config.email.include_signature);

    if config.accounts.is_empty() {
        println!("\n{}", "(no accounts configured)".yellow());
        return Ok(());
    }

    for account in &config.accounts {
        println!(
            "\n{}",
            format!("[[accounts]] name = \"{}\"", account.name)
                .bold()
                .cyan()
        );
        println!("  default_from = {}", account.default_from);

        match account.auth_method {
            AuthMethod::Graph => {
                println!(
                    "  auth_method  = {}",
                    "graph (Microsoft Graph API)".yellow()
                );
                if let Some(ref oauth2) = account.oauth2 {
                    println!("\n  {}", "[oauth2]".bold());
                    println!("    client_id = {}", oauth2.client_id);
                    println!("    tenant_id = {}", oauth2.tenant_id);
                    println!(
                        "    token      = {}",
                        token_line(credential_of(credentials, &account.name))
                    );
                }
            }
            AuthMethod::Password => {
                println!("  auth_method  = password");
            }
            AuthMethod::RetiredOAuth2 => {
                println!("  auth_method  = {}", "oauth2 (retired)".red());
                println!(
                    "  {} {}",
                    "\u{26a0}".yellow(),
                    crate::config::retired_oauth2_message(&account.name)
                );
            }
        }

        println!("  {}", calendar_backend_line(account));
        for line in ews_lines(account).into_iter().chain(caldav_lines(account)) {
            println!("  {line}");
        }
        if let Some(line) =
            missing_scope_line(&account.name, credential_of(credentials, &account.name))
        {
            println!("  {line}");
        }

        if account.auth_method == AuthMethod::Graph {
            // Graph accounts don't use SMTP/IMAP -- show a note instead
            println!("\n  {}", "[transport]".bold());
            println!("    Uses Microsoft Graph API (no SMTP/IMAP)");
        } else {
            println!("\n  {}", "[smtp]".bold());
            println!("    host     = {}", account.smtp.host);
            println!("    port     = {}", account.smtp.port);
            println!("    username = {}", account.smtp.username);
            let credential = credential_of(credentials, &account.name);
            println!("    password = {}", smtp_password_line(credential));
            if account.smtp.accept_invalid_certs {
                println!("    accept_invalid_certs = {}", "true".yellow());
            }

            println!("\n  {}", "[imap]".bold());
            println!(
                "    host     = {}",
                if account.imap.host.is_empty() {
                    format!("{} (falls back to smtp.host)", account.smtp.host)
                        .dimmed()
                        .to_string()
                } else {
                    account.imap.host.clone()
                }
            );
            println!("    port     = {}", account.imap.port);
            println!(
                "    username = {}",
                if account.imap.username.is_empty() {
                    format!("{} (falls back to smtp.username)", account.smtp.username)
                        .dimmed()
                        .to_string()
                } else {
                    account.imap.username.clone()
                }
            );
            println!("    password = {}", imap_password_line(credential));
            if account.imap.accept_invalid_certs {
                println!("    accept_invalid_certs = {}", "true".yellow());
            }
        }

        println!("\n  {}", "[local paths]".bold());
        println!("    store  = {}", store_path(&account.name).display());
        println!("    blobs  = {}", blobs_dir(&account.name).display());
        println!("    drafts = {}", drafts_dir(&account.name).display());

        // Role to server folder, and nothing else: a mailbox has no local
        // directory since received mail moved into the store above. This block
        // used to print `<account_dir>/inbox` per mailbox, a path nothing has
        // created since the cutover (#0057).
        println!("\n  {}", "[mailboxes]".bold());
        let all = all_configured_mailboxes(account);
        if all.is_empty() {
            println!("    (none configured)");
        } else {
            for (role, mapping) in &all {
                println!("    {} -> {}", format!("[{}]", role).bold(), mapping.server);
            }
        }
        let roles = [
            ("drafts", &account.mailboxes.drafts),
            ("trash", &account.mailboxes.trash),
            ("junk", &account.mailboxes.junk),
        ];
        for (role, mapping) in roles {
            if let Some(mapping) = mapping {
                println!("    {} -> {}", format!("[{role}]").bold(), mapping.server);
            }
        }
        for rule in &account.mailboxes.overrides {
            println!(
                "    {} {} -> {}",
                "[override]".bold(),
                rule.pattern,
                rule.policy
            );
        }

        // Every folder the server listed with the policy the daemon keeps it
        // by (#0141), configured or not.
        println!("\n  {}", "[folders]".bold());
        match folders.get(&account.name) {
            Some(Ok(rows)) => {
                let lines = folder_lines(rows);
                if lines.is_empty() {
                    println!("    (none listed yet: the first sync lists the server)");
                }
                for line in lines {
                    println!("    {line}");
                }
            }
            Some(Err(why)) => println!("    {}", format!("(not available: {why})").dimmed()),
            None => println!("    {}", "(not available)".dimmed()),
        }

        // Retention is enforced as of #0060: the sweep runs after every sync
        // and via `mp store gc`. This block used to (and must no longer) label
        // it unenforced.
        match retention_for(config, account) {
            Ok(policy) => {
                println!("\n  {}", "[retention]".bold());
                println!(
                    "    enforced             = {}",
                    "yes (sweep after sync + `mp store gc`)".green()
                );
                println!(
                    "    max_disk_bytes       = {}",
                    human_bytes(policy.max_disk_bytes)
                );
                println!(
                    "    body_horizon_days    = {}",
                    horizon_label(policy.body_horizon_days)
                );
                println!(
                    "    attachment_horizon_days = {}",
                    horizon_label(policy.attachment_horizon_days)
                );
            }
            Err(e) => {
                println!("\n  {}", "[retention]".bold());
                println!("    {}", format!("invalid: {e:#}").red());
            }
        }

        // Signatures are app-managed files since #0107, not config keys: the
        // daemon's `signature.list` and `signature.read` answer for the
        // directory and the state file.
        println!("\n  {}", "[signatures]".bold());
        println!(
            "    dir     = {}",
            crate::signatures::signatures_dir().display()
        );
        println!(
            "    default = {}",
            signatures
                .defaults
                .get(&account.name)
                .cloned()
                .flatten()
                .unwrap_or_else(|| "(none)".to_string())
        );
        if signatures.files.is_empty() {
            println!("    (none)");
        }
        for file in &signatures.files {
            // First line with content, skipping the RFC 3676 delimiter, which
            // every signature starts with and which identifies none of them.
            let preview: String = file
                .content
                .lines()
                .find(|l| !l.trim().is_empty() && l.trim() != "--")
                .unwrap_or_default()
                .chars()
                .take(60)
                .collect();
            println!("    {}.md: {preview}", file.name);
        }
        if !account.signatures.entries.is_empty() || account.signatures.default.is_some() {
            println!(
                "    {}",
                "[accounts.signatures] in config.toml is legacy and no longer read (#0107)"
                    .yellow()
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{caldav_lines, calendar_backend_line, ews_lines, folder_lines, missing_scope_line};
    use crate::config::{AccountConfig, AuthMethod, CalendarBackendKind};
    use mp_protocol::state::{FolderPolicy, MailboxRow};

    /// PERSO-200: the line names the resolved backend and says when it is
    /// the auth method's default.
    #[test]
    fn the_calendar_backend_line_marks_the_default() {
        colored::control::set_override(false);
        let graph = AccountConfig {
            auth_method: AuthMethod::Graph,
            ..Default::default()
        };
        let tum = AccountConfig {
            calendar_backend: Some(CalendarBackendKind::Ews),
            ..Default::default()
        };
        let none = AccountConfig {
            calendar_backend: Some(CalendarBackendKind::None),
            ..Default::default()
        };
        assert_eq!(
            calendar_backend_line(&graph),
            "calendar_backend = graph (default)"
        );
        assert_eq!(calendar_backend_line(&tum), "calendar_backend = ews");
        assert_eq!(calendar_backend_line(&none), "calendar_backend = none");
        let caldav = AccountConfig {
            calendar_backend: Some(CalendarBackendKind::Caldav),
            ..Default::default()
        };
        assert_eq!(calendar_backend_line(&caldav), "calendar_backend = caldav");
    }

    /// PERSO-257: a CalDAV account shows its `[accounts.caldav]` login, or
    /// what the table lacks; another backend shows no such lines.
    #[test]
    fn a_caldav_account_shows_its_login_or_what_its_table_lacks() {
        colored::control::set_override(false);
        let bare = AccountConfig {
            name: "assistant".into(),
            calendar_backend: Some(CalendarBackendKind::Caldav),
            ..Default::default()
        };
        assert_eq!(
            caldav_lines(&bare),
            [
                "\u{26a0} account \"assistant\": calendar_backend = \"caldav\" needs an \
                 [accounts.caldav] table with url, username and password_from"
            ]
        );
        let assistant = AccountConfig {
            caldav: Some(crate::config::CaldavSettings {
                url: "https://zimbra1.mail.ovh.net/".into(),
                username: "assistant@mailypoppins.com".into(),
                password_from: Some(crate::config::PasswordSource::Imap),
            }),
            ..bare
        };
        assert_eq!(
            caldav_lines(&assistant),
            [
                "[caldav]",
                "  url           = https://zimbra1.mail.ovh.net/",
                "  username      = assistant@mailypoppins.com",
                "  password_from = imap",
            ]
        );
        let none = AccountConfig {
            caldav: assistant.caldav.clone(),
            ..Default::default()
        };
        assert!(caldav_lines(&none).is_empty());
    }

    /// PERSO-256: an EWS account shows its `[accounts.ews]` login, or what
    /// the table lacks; another backend shows no such lines.
    #[test]
    fn an_ews_account_shows_its_login_or_what_its_table_lacks() {
        colored::control::set_override(false);
        let bare = AccountConfig {
            name: "tum".into(),
            calendar_backend: Some(CalendarBackendKind::Ews),
            ..Default::default()
        };
        assert_eq!(
            ews_lines(&bare),
            [
                "\u{26a0} account \"tum\": calendar_backend = \"ews\" needs an [accounts.ews] \
              table with endpoint, username and password_from"
            ]
        );
        let tum = AccountConfig {
            ews: Some(crate::config::EwsSettings {
                endpoint: "https://mail.tum.de/ews/exchange.asmx".into(),
                username: "ab12cde".into(),
                password_from: Some(crate::config::PasswordSource::Imap),
                delegate_calendars: Vec::new(),
            }),
            ..bare
        };
        assert_eq!(
            ews_lines(&tum),
            [
                "[ews]",
                "  endpoint      = https://mail.tum.de/ews/exchange.asmx",
                "  username      = ab12cde",
                "  password_from = imap",
            ]
        );
        let mut rooms = tum.clone();
        if let Some(ews) = rooms.ews.as_mut() {
            ews.delegate_calendars = vec!["room-1@tum.de".into(), "room-2@tum.de".into()];
        }
        assert_eq!(
            ews_lines(&rooms).last().map(String::as_str),
            Some("  delegate_calendars = room-1@tum.de, room-2@tum.de")
        );
        let graph = AccountConfig {
            ews: tum.ews.clone(),
            ..Default::default()
        };
        assert!(ews_lines(&graph).is_empty());
    }

    /// PERSO-200: an account whose sign-in lacks the calendar scope gets the
    /// re-login prompt under its calendar line; one lacking nothing gets none.
    #[test]
    fn a_missing_calendar_scope_prints_the_relogin_prompt() {
        colored::control::set_override(false);
        let mut credential = mp_protocol::account::AccountCredential {
            account: "work".to_string(),
            auth_method: "graph".to_string(),
            smtp_password: None,
            imap_password: None,
            shared_password: None,
            token: Some(mp_protocol::account::TokenState::Valid),
            missing_scopes: vec!["Calendars.ReadWrite".to_string()],
            rejected_logins: Vec::new(),
        };
        assert_eq!(
            missing_scope_line("work", Some(&credential)).as_deref(),
            Some("\u{26a0} calendar needs a re-login (mp config oauth2-login -A work)")
        );
        credential.missing_scopes.clear();
        assert_eq!(missing_scope_line("work", Some(&credential)), None);
        assert_eq!(missing_scope_line("work", None), None);
    }

    /// #0141 follow-up: `[folders]` lists every folder the server listed,
    /// configured or not, ignored ones included, with its policy and role.
    #[test]
    fn every_listed_folder_is_shown_with_its_policy() {
        let row = |role: &str, server: Option<&str>, policy: FolderPolicy| MailboxRow {
            role: role.to_string(),
            server: server.map(str::to_string),
            policy,
            ..Default::default()
        };
        let lines = folder_lines(&[
            row("inbox", Some("INBOX"), FolderPolicy::Sync),
            row("drafts", None, FolderPolicy::Sync),
            row("trash", Some("Deleted Items"), FolderPolicy::StatusOnly),
            row("other", Some("Spesen"), FolderPolicy::Sync),
            row("other", Some("Calendar"), FolderPolicy::Ignore),
        ]);
        assert_eq!(
            lines,
            vec![
                "INBOX          sync         inbox",
                "Deleted Items  status-only  trash",
                "Spesen         sync",
                "Calendar       ignore",
            ]
        );
    }
}
