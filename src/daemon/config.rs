//! The configuration the daemon owns, and the swap that replaces it (P3b-U8).
//!
//! The daemon is the only component that parses a complete configuration, so
//! the configuration is daemon state rather than a file every command re-reads:
//! one [`ConfigStore`] holds the live [`Snapshot`], every read of it is a lock
//! taken and released, and a swap installs a whole new snapshot or none at all.
//!
//! Three rules the rest of the daemon depends on:
//!
//! - **A candidate is validated before anything is stopped or written.** A
//!   document that does not load leaves the previous snapshot live, moves no
//!   revision, and is reported once as `-32007` and once as a `config.invalid`
//!   event carrying the same three fields.
//! - **The config revision starts at 0 and moves by one per successful swap.**
//!   It is not the state revision: a client comparing configuration copies
//!   needs a counter that moves only when a configuration does.
//! - **Effective means after serde defaults, not after the engine's clamps.**
//!   [`effective_config`] reports what [`GlobalConfig`] holds once it has
//!   loaded, with retention resolved and both password fields replaced by
//!   [`REDACTED`](super::methods::config::REDACTED).
//!
//! [`reconcile`] is the runtime half: stop removed, update, start added, in
//! that order, each step committing its own revision, so an account can be
//! renamed in one edit without the new runtime racing the old one for the
//! engine lock.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard};

use log::{debug, error, info, warn};
use serde_json::{json, Value};

use crate::config::{
    AccountConfig, AuthMethod, GlobalConfig, RetentionConfig, RetentionPolicy, SaveToSent,
};
use crate::secrets::SecretsBackendKind;

use super::methods::config::REDACTED;
use super::server::RuntimeTable;
use super::session::ConfigReport;
use super::state::{seeds_from_config, CanonicalState, Change};

/// Whether the daemon has a configuration, as `config.get` and the handshake
/// both spell it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConfigState {
    /// It loaded.
    Ok,
    /// There is no `config.toml`; the daemon serves zero accounts and the
    /// `config.*` family, which is how one gets written.
    Absent,
    /// It exists and does not load, with the one-line reason.
    Invalid(String),
}

impl ConfigState {
    /// The string this state travels as.
    pub fn as_str(&self) -> &'static str {
        match self {
            ConfigState::Ok => "ok",
            ConfigState::Absent => "absent",
            ConfigState::Invalid(_) => "invalid",
        }
    }
}

/// One whole configuration, at the revision it was installed at.
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// 0 for the configuration the daemon started with, +1 per swap.
    pub revision: u64,
    /// Which of the three cases this daemon is in.
    pub state: ConfigState,
    /// The loaded configuration, empty for `absent` and `invalid`.
    pub config: Arc<GlobalConfig>,
    /// Its accounts, shared with the read methods so they see every swap.
    pub accounts: Arc<Vec<AccountConfig>>,
}

/// The live configuration, and the only writer of it.
#[derive(Debug)]
pub struct ConfigStore {
    /// The file the daemon read, or would have read.
    path: PathBuf,
    inner: RwLock<Snapshot>,
    /// Held exclusively across a whole swap, so two reloads cannot interleave
    /// their stops and starts, and shared by the startup starts, which touch
    /// one account each and so may run side by side but never beside a swap.
    /// Async, because both hold it across `spawn_blocking`.
    swap: tokio::sync::RwLock<()>,
    /// Whether this daemon starts account runtimes at all (plan section 3.0).
    pub account_runtimes: bool,
}

impl ConfigStore {
    /// The store a daemon starts with.
    pub fn new(
        path: PathBuf,
        state: ConfigState,
        config: GlobalConfig,
        account_runtimes: bool,
    ) -> Self {
        let accounts = Arc::new(config.accounts.clone());
        ConfigStore {
            path,
            inner: RwLock::new(Snapshot {
                revision: 0,
                state,
                config: Arc::new(config),
                accounts,
            }),
            swap: tokio::sync::RwLock::new(()),
            account_runtimes,
        }
    }

    /// The live snapshot, cloned so no caller holds the lock.
    pub fn snapshot(&self) -> Snapshot {
        self.read().clone()
    }

    /// The configured accounts, in the file's order.
    pub fn accounts(&self) -> Arc<Vec<AccountConfig>> {
        Arc::clone(&self.read().accounts)
    }

    /// The file this daemon reads its configuration from.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The accounts `daemon.status` reports, which is none at all for a daemon
    /// that starts no runtimes: there would be nothing to report a state for.
    pub fn status_accounts(&self) -> Vec<String> {
        if !self.account_runtimes {
            return Vec::new();
        }
        self.read()
            .accounts
            .iter()
            .map(|account| account.name.clone())
            .collect()
    }

    /// The `config_status` object of an `initialize` result, recomputed from
    /// the live snapshot rather than from what startup found.
    pub fn report(&self) -> ConfigReport {
        let snapshot = self.read();
        let path = self.path.clone();
        match &snapshot.state {
            ConfigState::Ok => ConfigReport::Loaded {
                path,
                accounts: snapshot.accounts.len(),
            },
            ConfigState::Absent => ConfigReport::Absent { path },
            ConfigState::Invalid(problem) => ConfigReport::Invalid {
                path,
                problem: problem.clone(),
            },
        }
    }

    /// The `result` of `config.get`.
    pub fn get_json(&self) -> Value {
        let snapshot = self.read();
        json!({
            "revision": snapshot.revision,
            "path": self.path.display().to_string(),
            "state": snapshot.state.as_str(),
            "config": effective_config(&snapshot.config),
        })
    }

    /// Install a validated configuration and return the revision it moved to.
    pub fn install(&self, state: ConfigState, config: GlobalConfig) -> u64 {
        let mut snapshot = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        snapshot.revision += 1;
        snapshot.accounts = Arc::new(config.accounts.clone());
        snapshot.config = Arc::new(config);
        snapshot.state = state;
        snapshot.revision
    }

    /// Take the swap lock, so one reload at a time reconciles runtimes, and
    /// none while a startup start is in flight.
    pub async fn lock_swap(&self) -> tokio::sync::RwLockWriteGuard<'_, ()> {
        self.swap.write().await
    }

    /// Share the swap lock with the other startup starts: each opens its own
    /// account's store (a `PRAGMA integrity_check` on first open), so they run
    /// in parallel, and a swap waits until they are all done.
    async fn share_swap(&self) -> tokio::sync::RwLockReadGuard<'_, ()> {
        self.swap.read().await
    }

    fn read(&self) -> RwLockReadGuard<'_, Snapshot> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Why a candidate was refused: the 1-based line of the offending token when
/// the diagnostic has a span, and a message a user can act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// The offending line, `None` for a semantic refusal.
    pub line: Option<u32>,
    /// One line for the user.
    pub message: String,
}

/// Whether `text` would load, as a pure function of the string.
///
/// The same three checks [`crate::config::load_global_config`] runs - legacy
/// keys, the TOML parse, retention - against the parameter instead of against
/// the file, so `config.validate` answers exactly what a reload would decide.
pub fn validate_document(text: &str, path: &Path) -> Result<GlobalConfig, Diagnostic> {
    if let Err(e) = crate::config::reject_legacy_keys(text, path) {
        return Err(Diagnostic {
            line: None,
            message: format!("{e:#}"),
        });
    }
    let config: GlobalConfig = toml::from_str(text).map_err(|e| Diagnostic {
        line: e.span().map(|span| line_of(text, span.start)),
        message: e.message().to_string(),
    })?;
    crate::config::validate_retention(&config).map_err(|e| Diagnostic {
        line: None,
        message: format!("{e:#}"),
    })?;
    crate::config::validate_account_names(&config).map_err(|e| Diagnostic {
        line: None,
        message: format!("{e:#}"),
    })?;
    crate::config::validate_hooks(&config).map_err(|e| Diagnostic {
        line: None,
        message: format!("{e:#}"),
    })?;
    crate::config::validate_notes(&config).map_err(|e| Diagnostic {
        line: None,
        message: format!("{e:#}"),
    })?;
    check_secrets_backend(&config, crate::secrets::active_backend())?;
    Ok(config)
}

/// Refuse a candidate that names another secrets backend than the one this
/// process already opened: the backend is a process-wide singleton, so the
/// swap would report the new kind while every read and write still went to
/// the old one. `None` is a daemon that has not opened one yet, which takes
/// whatever the configuration names on first use.
fn check_secrets_backend(
    config: &GlobalConfig,
    active: Option<SecretsBackendKind>,
) -> Result<(), Diagnostic> {
    match active {
        Some(active) if active != config.secrets_backend => Err(Diagnostic {
            line: None,
            message: format!(
                "secrets_backend changed from {} to {}; restart the daemon to apply",
                backend_name(active),
                backend_name(config.secrets_backend)
            ),
        }),
        _ => Ok(()),
    }
}

/// Open the secrets backend a loaded configuration names, before any account
/// runtime reads a password (PERSO-170).
///
/// Every other `mp` process opens it in `main`'s client preamble, which the
/// daemon skips, and the runtimes read credentials with no client call in
/// front of them: the IMAP watcher's first round and every scheduled tick go
/// through `ImapConfig::load`, which failed with `secrets backend not
/// initialized` until some method happened to open the backend.
///
/// Only a configuration that loaded selects one. A daemon with no
/// `config.toml`, or one that does not load, opens nothing, so the first
/// configuration it does load still chooses: the backend is a first-kind-wins
/// singleton, and opening the default here would lock a later
/// `secrets_backend = "keyring"` out until a restart. Once one is open this is
/// a no-op, and a failure is logged rather than fatal, since the methods that
/// need a credential retry the open and report its error themselves.
pub async fn open_secrets_backend(state: &ConfigState, config: &GlobalConfig) {
    if *state != ConfigState::Ok || crate::secrets::active_backend().is_some() {
        return;
    }
    let kind = config.secrets_backend;
    let name = backend_name(kind);
    match tokio::task::spawn_blocking(move || crate::secrets::init(kind)).await {
        Ok(Ok(())) => info!("[daemon] opened the {name} secrets backend"),
        Ok(Err(e)) => error!("[daemon] could not open the {name} secrets backend: {e}"),
        Err(e) => error!("[daemon] the task opening the {name} secrets backend {e}"),
    }
}

/// Run `gate`, a call of the login gate that reads the secrets backend
/// ([`crate::login_gate::keep`], [`crate::login_gate::secrets_reset`]), on a
/// blocking thread, as [`open_secrets_backend`] opens that backend: a
/// keyring may take its time over the key of the refused logins, or ask the
/// user for it, and holds no runtime thread meanwhile (PERSO-309). The
/// caller still waits for it, since the dials that follow hash under the
/// key it reads.
pub async fn login_gate_task(gate: fn()) {
    let delay = fake_gate_delay();
    let task = tokio::task::spawn_blocking(move || {
        if let Some(delay) = delay {
            std::thread::sleep(delay);
        }
        gate();
    });
    if let Err(e) = task.await {
        error!("[daemon] the login gate's task {e}");
    }
}

/// Test-only hook: every [`login_gate_task`] waits this many milliseconds
/// before it calls the gate, so the kept refusals are read that much later.
///
/// Reading `login-holds.json` takes far less than a TCP connect and a login,
/// so a daemon that started its account runtimes before it read the file
/// would still send no refused password in a test: the read would win. With
/// the read made slow, such a daemon dials first, which is what
/// `a_restarted_daemon_reads_its_kept_refusals_before_its_first_login` in
/// `tests/daemon_diagnostics.rs` pins (PERSO-309). On the
/// [`FAKE_READY_ENV`](super::state::FAKE_READY_ENV) precedent: no flag
/// exposes it and `mp --help` never moves.
pub const FAKE_GATE_DELAY_ENV: &str = "MAILYPOPPINS_DAEMON_FAKE_GATE_DELAY_MS";

/// The delay [`FAKE_GATE_DELAY_ENV`] asks for, or `None` when it is unset,
/// zero or not a number.
fn fake_gate_delay() -> Option<std::time::Duration> {
    std::env::var(FAKE_GATE_DELAY_ENV)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|ms| *ms > 0)
        .map(std::time::Duration::from_millis)
}

fn backend_name(kind: SecretsBackendKind) -> &'static str {
    match kind {
        SecretsBackendKind::EncryptedFile => "encrypted-file",
        SecretsBackendKind::Keyring => "keyring",
    }
}

/// The 1-based line byte offset `at` falls on.
fn line_of(text: &str, at: usize) -> u32 {
    let at = at.min(text.len());
    (text[..at].matches('\n').count() + 1) as u32
}

// ---------------------------------------------------------------------------
// The effective configuration
// ---------------------------------------------------------------------------

/// The whole configuration as `config.get` reports it: serde defaults applied,
/// retention resolved, both password fields redacted.
pub fn effective_config(config: &GlobalConfig) -> Value {
    json!({
        "theme": config.theme,
        "notifications": config.notifications,
        "secrets_backend": backend_name(config.secrets_backend),
        "email": {
            "font_family": config.email.font_family,
            "font_size": config.email.font_size,
            "include_signature": config.email.include_signature,
            "send_hold_secs": config.email.send_hold_secs,
        },
        // The policy the daemon writes its renditions under, so a reader
        // that applies a policy of its own follows the same snapshot
        // (PERSO-386).
        "reader": {
            "remote_images": config.reader.remote_images,
        },
        "retention": retention_json(
            &RetentionPolicy::resolve(&config.retention, &RetentionConfig::default())
                .unwrap_or_default(),
        ),
        "accounts": config
            .accounts
            .iter()
            .map(|account| effective_account(config, account))
            .collect::<Vec<_>>(),
    })
}

/// One account as `config.get` reports it, which is also what
/// [`reconcile`] compares to decide whether an account was *updated*.
pub fn effective_account(config: &GlobalConfig, account: &AccountConfig) -> Value {
    let retention = crate::config::retention_for(config, account).unwrap_or_default();
    json!({
        "name": account.name,
        "default_from": account.default_from,
        "auth_method": match account.auth_method {
            AuthMethod::Password => "password",
            AuthMethod::Graph => "graph",
            AuthMethod::RetiredOAuth2 => "oauth2",
        },
        // A public identifier, never redacted: `mp config show` prints it in
        // the clear and it is the one thing a Graph setup is diagnosed from.
        "oauth2": account.oauth2.as_ref().map(|settings| json!({
            "client_id": settings.client_id,
            "tenant_id": settings.tenant_id,
        })),
        // As the file writes it, `null` when the auth method decides it
        // (PERSO-256), so `mp config show` can mark the default.
        "calendar_backend": account.calendar_backend.map(|kind| kind.as_str()),
        // `[accounts.ews]` names which stored password the login uses, by
        // its kind; no secret is read for it.
        "ews": account.ews.as_ref().map(|ews| json!({
            "endpoint": ews.endpoint,
            "username": ews.username,
            "password_from": ews.password_from.map(|source| source.as_str()),
            "delegate_calendars": ews.delegate_calendars,
        })),
        // `[accounts.caldav]` the same way (PERSO-257).
        "caldav": account.caldav.as_ref().map(|caldav| json!({
            "url": caldav.url,
            "username": caldav.username,
            "password_from": caldav.password_from.map(|source| source.as_str()),
        })),
        "smtp": {
            "host": account.smtp.host,
            "port": account.smtp.port,
            "username": account.smtp.username,
            "accept_invalid_certs": account.smtp.accept_invalid_certs,
            // Present and always the literal: an absent field would say "no
            // password is stored", which is a fact about the secrets backend
            // and one a redacted read must not go and look up.
            "password": REDACTED,
        },
        "imap": {
            "host": account.imap.host,
            "port": account.imap.port,
            "username": account.imap.username,
            "accept_invalid_certs": account.imap.accept_invalid_certs,
            "fetch_concurrency": account.imap.fetch_concurrency,
            "body_fetch_deadline_secs": account.imap.body_fetch_deadline_secs,
            "sync_interval_secs": account.imap.sync_interval_secs,
            "password": REDACTED,
        },
        "mailboxes": {
            "inbox": mapping_json(account.mailboxes.inbox.as_ref()),
            "archive": mapping_json(account.mailboxes.archive.as_ref()),
            "sent": mapping_json(account.mailboxes.sent.as_ref()),
            "extra": account
                .mailboxes
                .extra
                .as_ref()
                .map(|list| {
                    list.iter()
                        .map(|m| json!({"server": m.server}))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
        },
        "retention": retention_json(&retention),
        "save_to_sent": match account.save_to_sent {
            SaveToSent::Auto => "auto",
            SaveToSent::Always => "always",
            SaveToSent::Never => "never",
        },
        // Part of the comparison a reload makes, so an edited hook restarts
        // the account's runtime and with it the hook runner (#0135).
        "hooks": account.hooks.iter().map(hook_json).collect::<Vec<_>>(),
    })
}

/// One `[[accounts.hooks]]` entry with its defaults applied.
fn hook_json(hook: &crate::config::HookConfig) -> Value {
    let criteria = &hook.criteria;
    json!({
        "name": hook.name,
        "mailbox": hook.mailbox,
        "exec": hook.exec,
        "timeout_secs": hook.timeout_secs,
        "match": {
            "authenticated_from": criteria.authenticated_from,
            "authserv_id": criteria.authserv_id,
            "accept_spf": criteria.accept_spf,
            "to": criteria.to,
            "subject": criteria.subject,
            "headers": criteria.headers,
        },
    })
}

/// One mailbox mapping, `null` for a role nothing maps.
fn mapping_json(mapping: Option<&crate::config::MailboxMapping>) -> Value {
    mapping
        .map(|mapping| json!({"server": mapping.server}))
        .unwrap_or(Value::Null)
}

/// A resolved retention policy, which is what the engine acts on.
fn retention_json(policy: &RetentionPolicy) -> Value {
    json!({
        "metadata_horizon_days": policy.metadata_horizon_days,
        "body_horizon_days": policy.body_horizon_days,
        "attachment_horizon_days": policy.attachment_horizon_days,
        "max_disk_bytes": policy.max_disk_bytes,
    })
}

// ---------------------------------------------------------------------------
// Reconciliation
// ---------------------------------------------------------------------------

/// What one swap did to the runtime table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reconcile {
    /// Accounts started, sorted.
    pub added: Vec<String>,
    /// Accounts whose effective configuration changed, sorted.
    pub updated: Vec<String>,
    /// Accounts stopped, sorted.
    pub removed: Vec<String>,
}

impl Reconcile {
    /// The `result` of `config.reload` and `config.add_account`.
    pub fn to_json(&self) -> Value {
        json!({"added": self.added, "updated": self.updated, "removed": self.removed})
    }

    /// Every account the swap touched, as the resources it invalidated.
    pub fn affected(&self) -> Vec<super::dispatch::ResourceId> {
        self.added
            .iter()
            .chain(&self.updated)
            .chain(&self.removed)
            .map(|name| super::dispatch::ResourceId::new(format!("account:{name}")))
            .collect()
    }

    /// Which accounts changed, comparing the effective JSON of each and the
    /// runtime keys it leaves out: comparing the loaded structs would need a
    /// `PartialEq` the config types do not have, and comparing the raw text
    /// would call a reformatted file a change.
    fn between(previous: &GlobalConfig, next: &GlobalConfig) -> Reconcile {
        let mut reconcile = Reconcile::default();
        for account in &next.accounts {
            match previous
                .accounts
                .iter()
                .find(|other| other.name == account.name)
            {
                None => reconcile.added.push(account.name.clone()),
                Some(before) => {
                    if effective_account(previous, before) != effective_account(next, account)
                        || runtime_keys(before) != runtime_keys(account)
                    {
                        reconcile.updated.push(account.name.clone());
                    }
                }
            }
        }
        for account in &previous.accounts {
            if !next.accounts.iter().any(|other| other.name == account.name) {
                reconcile.removed.push(account.name.clone());
            }
        }
        for list in [
            &mut reconcile.added,
            &mut reconcile.updated,
            &mut reconcile.removed,
        ] {
            list.sort();
        }
        reconcile
    }
}

/// The keys of an account its runtime reads from the configuration it started
/// with that `config.get` does not report (PERSO-320): the role folders a
/// server marks none of, the folder overrides and the draft mirror switch.
/// Without them in [`Reconcile::between`], an edit of one alone left the
/// running account on the old value until the next daemon restart.
fn runtime_keys(account: &AccountConfig) -> Value {
    let server = |mapping: &Option<crate::config::MailboxMapping>| {
        mapping.as_ref().map(|mapping| mapping.server.clone())
    };
    let mailboxes = &account.mailboxes;
    json!({
        "drafts": server(&mailboxes.drafts),
        "trash": server(&mailboxes.trash),
        "junk": server(&mailboxes.junk),
        "overrides": mailboxes
            .overrides
            .iter()
            .map(|rule| json!([rule.pattern, rule.policy]))
            .collect::<Vec<_>>(),
        "mirror": account.drafts.mirror,
    })
}

/// Install `config` and bring the runtimes in line with it.
///
/// The order is stop-removed, then update, then start-added, and every step
/// commits its own revision, so everything the swap did is in front of the
/// `config.changed` the caller publishes afterwards. It returns only once every
/// runtime it touched has settled: a stopped one is dropped and its engine lock
/// is free, a started one is `ready` or `blocked`. An account it starts is
/// `opening` until its start commits, as at the daemon's start
/// ([`super::opening`]): an added one from before the configuration that
/// names it is installed, a changed one from just before its runtime stops.
pub async fn reconcile(
    store: &ConfigStore,
    runtimes: &Arc<RuntimeTable>,
    canonical: &Arc<CanonicalState>,
    watch: &Arc<super::watch::DraftWatch>,
    copies: &super::server_copies::ServerCopies,
    state: ConfigState,
    config: GlobalConfig,
) -> Reconcile {
    let previous = store.snapshot();
    let plan = Reconcile::between(&previous.config, &config);

    // A copy downloaded for a removed account, or for one whose server or
    // credentials may have changed, is not the account's any more.
    for account in plan.removed.iter().chain(&plan.updated) {
        copies.forget_account(account);
    }
    for account in &plan.removed {
        super::methods::markup_cache::forget_account(account);
        stop_account(runtimes, account).await;
        canonical.publish(super::state::events::Event::Remove {
            resource: super::dispatch::ResourceId::new(format!("account:{account}")),
        });
    }

    // Each account this swap starts is marked opening as the daemon's start
    // marks its accounts (PERSO-109), each for its own start alone. An added
    // account is marked before the configuration that names it is installed:
    // a request in between would otherwise find no mark, open the store on
    // the request path and run a second integrity check of the file beside
    // its runtime's. A changed account is marked just before its runtime
    // stops, so it is served by its old runtime until then rather than
    // refused while the accounts before it restart: a request after the stop
    // would otherwise be served before its start has reseeded it and moved
    // the mail owed to a block. The reseed below reads a changed account's
    // catalogue from the store its old runtime has open, as it does an
    // untouched account's; one whose last start failed has no runtime and
    // no store open, and is read as an untouched blocked account's is. Each
    // start lifts its mark before it commits; a
    // mark dropped unlifted covers a start that never ran.
    let _added: Vec<super::opening::Mark> = plan
        .added
        .iter()
        .map(|account| super::opening::begin(account))
        .collect();

    // Before any runtime reports: a change naming an account the state does
    // not have is dropped, so gamma must exist in the state before its
    // readiness is committed, and alpha must be gone before the swap is over.
    // The secrets backend opens before any runtime starts, for a daemon that
    // started with no configuration to select one from.
    open_secrets_backend(&state, &config).await;
    // Kept from the first backend on, as at the daemon's start (PERSO-309);
    // nothing for a list that is kept already.
    login_gate_task(crate::login_gate::keep).await;
    store.install(state, config);
    canonical.reseed(seeds_from_config(&store.accounts()));
    // The watched roots are one per configured account, so a swap that added
    // or removed one moves them: an added account's drafts are watched from
    // the next poll, and a removed account's are forgotten with its rows.
    watch.set_roots(super::watch::roots_from(&store.accounts()));

    let accounts = store.accounts();
    let of = |name: &String| accounts.iter().find(|a| &a.name == name).cloned();
    for name in &plan.updated {
        let _mark = super::opening::begin(name);
        stop_account(runtimes, name).await;
        if let Some(cfg) = of(name) {
            start_account(runtimes, canonical, store, cfg).await;
        }
    }
    for name in &plan.added {
        if let Some(cfg) = of(name) {
            start_account(runtimes, canonical, store, cfg).await;
        }
    }
    plan
}

/// How long a swap waits for a removed runtime's tick to finish before it
/// starts the replacement anyway.
///
/// A ceiling rather than a wait for ever: the reload's caller is waiting on
/// the answer. A tick that outlives it keeps the engine lock, and the
/// replacement comes up blocked, which is what every reload did before the
/// wait existed.
const RETIRE_BOUND: std::time::Duration = std::time::Duration::from_secs(60);

/// Drop one account's runtime, off the reactor: the drop closes SQLite and
/// releases the engine lock, and the caller's promise is that both have
/// happened by the time the reload answers.
///
/// Retired first, because the table's clone is not the only one: a tick in
/// flight holds its own, and the replacement [`start_account`] builds next
/// needs the engine lock that clone would otherwise keep.
async fn stop_account(runtimes: &Arc<RuntimeTable>, account: &str) {
    let Some(runtime) = runtimes.remove(account) else {
        return;
    };
    info!("[daemon] stopping the runtime for {account}");
    runtime.retire(RETIRE_BOUND).await;
    if let Err(e) = tokio::task::spawn_blocking(move || drop(runtime)).await {
        warn!("[daemon] the stop task for {account} {e}");
    }
}

/// Start one account's runtime and commit what it reported.
///
/// The table is filled *before* the change is applied, so a client that reacts
/// to the event and immediately asks `daemon.status` cannot be told the account
/// is still opening. A daemon that starts no runtimes commits nothing: there is
/// no runtime to report a state for, and `daemon.status` lists no accounts.
///
/// The runtime opens the store, and with it runs the file's integrity check
/// (PERSO-109). Before the account's state is committed, the store methods'
/// `opening` refusal is lifted ([`super::opening::end`]) and a runtime that
/// came up completes the account's seed from the store
/// ([`super::runtime::publish::reseed_from_store`]), so a client that reacts
/// to the event finds the account served and its hierarchy whole. A
/// `sender.block` that came while the store was opening, in this daemon or
/// one that stopped before the account turned ready, moves the account's
/// Inbox mail from that sender to Junk here, before the state is committed
/// ([`super::runtime::sender_runner::move_owed`]), and the moves owed to an
/// account `store` no longer configures are dropped. `daemon.status` reports
/// the account of a start the daemon's start or a swap marked `opening` until
/// then ([`super::opening::committed`]), so a client that waited for no
/// account to be opening finds it served, its seed whole and the owed move
/// done.
pub async fn start_account(
    runtimes: &Arc<RuntimeTable>,
    canonical: &Arc<CanonicalState>,
    store: &ConfigStore,
    cfg: AccountConfig,
) {
    let account = cfg.name.clone();
    let change = start_runtime(runtimes, canonical, cfg.clone(), store.account_runtimes).await;
    super::opening::hold_commit(&account).await;
    super::opening::end(&account);
    let runtime = runtimes.get(&account);
    if change.is_some() && runtime.is_some() {
        super::runtime::publish::reseed_from_store(canonical, &cfg).await;
    }
    super::runtime::sender_runner::move_owed(
        runtime.as_deref(),
        canonical,
        &cfg,
        &store.accounts(),
    )
    .await;
    super::opening::committed(&account);
    if let Some(change) = change {
        canonical.apply(change);
    }
}

/// [`start_account`] up to the change it commits: the runtime started and
/// filed, or the failure recorded, and `None` for a daemon that starts no
/// runtimes.
async fn start_runtime(
    runtimes: &Arc<RuntimeTable>,
    canonical: &Arc<CanonicalState>,
    cfg: AccountConfig,
    account_runtimes: bool,
) -> Option<Change> {
    use super::runtime::account::{AccountRuntime, Readiness};
    use super::runtime::pool::DEFAULT_READ_POOL_SIZE;

    if !account_runtimes {
        return None;
    }
    // An account naming the retired `auth_method = "oauth2"` has no
    // transport left to run on. It comes up blocked with the sentence that
    // says how to switch it, and every other account starts as usual.
    if cfg.auth_method == AuthMethod::RetiredOAuth2 {
        let reason = crate::config::retired_oauth2_message(&cfg.name);
        return Some(blocked_by_failure(runtimes, &cfg.name, reason));
    }
    // An account with no store has never been synced, and a runtime would
    // *create* one: `ReadPool::open` opens SQLite read-write, which
    // materialises an empty database. That would turn "<account> has no local
    // store yet, so no received mail can be addressed; run `mp sync` first"
    // into an empty list on every read method, for an account the user has not
    // set up yet, which is a refusal the pre-daemon binary gives and the parity
    // gate compares against (P5-U8). It comes up blocked instead, with the
    // sentence that says what to do. The daemon's own first sync
    // ([`spawn_first_sync_if_new`]) or a `mp sync` then creates the store
    // through the guarded path, and [`start_after_first_sync`] brings the
    // runtime up without a restart.
    if !crate::config::store_path(&cfg.name).exists() {
        let reason = format!(
            "{} has no local store yet; run `mp sync` to create one",
            cfg.name
        );
        info!("[daemon] {reason}");
        return Some(blocked_by_failure(runtimes, &cfg.name, reason));
    }
    // The daemon's first sync has created the store and holds the engine
    // lock, so a runtime started now would come up blocked on it and nothing
    // would ever restart it. The pending start is recorded instead, and the
    // first sync starts the runtime once it is done ([`start_after_first_sync`]).
    if runtimes.first_sync_running(&cfg.name) {
        let reason = format!(
            "{} is running its first sync; its runtime starts when that finishes",
            cfg.name
        );
        info!("[daemon] {reason}");
        runtimes.insert_failure(&cfg.name, reason.clone());
        return Some(Change::AccountBlocked {
            account: cfg.name.clone(),
            reason,
        });
    }
    let account = cfg.name.clone();
    let cfg_for_watch = cfg.clone();
    let started =
        tokio::task::spawn_blocking(move || AccountRuntime::start(cfg, DEFAULT_READ_POOL_SIZE))
            .await;
    let change = match started {
        Ok(Ok(runtime)) => {
            let ready = matches!(runtime.readiness(), Readiness::Ready);
            let change = match runtime.readiness() {
                Readiness::Blocked { reason } => {
                    info!("[daemon] {account} is blocked: {reason}");
                    Change::AccountBlocked {
                        account: account.clone(),
                        reason,
                    }
                }
                _ => {
                    info!("[daemon] {account} is ready");
                    Change::AccountReady {
                        account: account.clone(),
                    }
                }
            };
            let runtime = Arc::new(runtime);
            runtimes.insert(Arc::clone(&runtime));
            // The watch the TUI used to run per client (P5-U8), bound to this
            // runtime rather than to the account's name, so the swap that
            // replaces it stops this watcher and leaves the replacement's. A
            // blocked runtime does not watch: the engine holding the lock is
            // watching the same mailbox.
            if ready {
                // The debounced drain after an interactive mutation (#0133),
                // bound to this runtime for the watcher's reasons.
                super::runtime::drainer::spawn(&runtime, Arc::clone(canonical), &cfg_for_watch);
                // The periodic quick tick for what the watcher cannot hear
                // (#0134), bound the same way again.
                super::runtime::scheduler::spawn(&runtime, Arc::clone(canonical), &cfg_for_watch);
                // The drafts mirror's reconcile between those ticks (#0143).
                super::runtime::drafts_poll::spawn(&runtime, &cfg_for_watch);
                // The trigram index of a store an older build wrote, filled
                // in the background until complete (PERSO-276).
                super::runtime::fts_backfill::spawn(&runtime, &cfg_for_watch);
                // The mail hooks, run after every tick that ingested (#0135).
                let hooks = super::runtime::hook_runner::spawn(&runtime, &cfg_for_watch).is_some();
                // The blocked senders, judged after every tick (PERSO-261).
                let senders = super::runtime::sender_runner::spawn(
                    &runtime,
                    Arc::clone(canonical),
                    &cfg_for_watch,
                )
                .is_some();
                // The new mail worth a notification, announced once both of
                // those are done with the tick that brought it (PERSO-186).
                super::runtime::arrival_runner::spawn(
                    &runtime,
                    Arc::clone(canonical),
                    &cfg_for_watch,
                    super::runtime::arrival_runner::Judges { senders, hooks },
                );
                super::runtime::watcher::spawn(&runtime, Arc::clone(canonical), cfg_for_watch);
            }
            change
        }
        // A start that failed and a start whose thread died read the same way
        // to a client: nothing about the account can be served, and the reason
        // says which it was.
        Ok(Err(e)) => blocked_by_failure(runtimes, &account, format!("{e:#}")),
        Err(e) => blocked_by_failure(runtimes, &account, format!("the start task {e}")),
    };
    Some(change)
}

/// The startup start of `account`'s runtime, taken under a shared hold on the
/// swap lock.
///
/// The daemon is accepting connections while its runtimes start, so a
/// `config.set` or `config.reload` can land in the window. Unserialised, a
/// startup start that came back after a swap removed its account would leave a
/// runtime, and its engine lock, for an account the configuration no longer
/// names; one that came back after a swap changed the account would replace
/// the swap's own runtime with a stale one, blocked on the lock the swap's
/// runtime holds. Under the lock, the account is started with the
/// configuration as it is now, and not at all when it is gone or a swap has
/// already started it.
///
/// The hold is shared rather than exclusive so the startup starts, one per
/// account, still open their stores in parallel. Building the runtime outside
/// the lock and taking it only to re-check and insert would not do: the
/// runtime holds the account's engine lock from the moment it is built, so a
/// swap that changed the account in that window would start its replacement
/// blocked on the startup's lock, and the startup would then discard its own
/// runtime, leaving the account blocked until the next reload.
///
/// `mark` is the account's opening mark the daemon's start took before it
/// served ([`super::opening::begin`]). The start lifts it before it commits;
/// it is dropped here, still under the hold, for an account that left the
/// configuration or that a swap started, and a start that panicked. Dropped
/// after the hold, it could end the mark a swap waiting on the lock had just
/// taken for the same account, since the marks are names and not counts.
///
/// `true` when this call started it.
pub async fn start_configured(
    store: &ConfigStore,
    runtimes: &Arc<RuntimeTable>,
    canonical: &Arc<CanonicalState>,
    account: &str,
    mark: super::opening::Mark,
) -> bool {
    let _guard = store.share_swap().await;
    // Bound after the guard, so dropped before it on every return.
    let _mark = mark;
    let Some(cfg) = store.accounts().iter().find(|a| a.name == account).cloned() else {
        info!("[daemon] {account} left the configuration before its runtime started");
        return false;
    };
    if runtimes.state_of(account).is_some() {
        debug!("[daemon] a configuration swap already started {account}");
        return false;
    }
    start_account(runtimes, canonical, store, cfg).await;
    true
}

/// Start the runtime of an account whose first sync just created its store.
///
/// Under a shared hold on the swap lock for [`start_configured`]'s reasons: a
/// swap that removed or changed the account meanwhile wins. Only the caller
/// that takes the failed start out of the table goes on, so the daemon's own
/// first sync and a concurrent `mp sync` cannot start the account twice; a
/// second start would come up blocked on the first one's engine lock and
/// replace it. `true` when this call started it.
pub async fn start_after_first_sync(
    store: &ConfigStore,
    runtimes: &Arc<RuntimeTable>,
    canonical: &Arc<CanonicalState>,
    account: &str,
) -> bool {
    let _guard = store.share_swap().await;
    let Some(cfg) = store.accounts().iter().find(|a| a.name == account).cloned() else {
        return false;
    };
    if !crate::config::store_path(account).exists() || !runtimes.take_failure(account) {
        return false;
    }
    info!("[daemon] {account} has a local store now; starting its runtime");
    start_account(runtimes, canonical, store, cfg).await;
    true
}

/// Run the first sync of `account` in the background when it has never been
/// synced: account runtimes on, a server configured (a calendar's alone
/// counts, PERSO-318), no runtime and no store.
///
/// What every mail client does after an account is added, and the reason a
/// new account no longer waits in `blocked` for a `mp sync` and a daemon
/// restart. Called by the two places an account comes into the table: the
/// daemon's start and a configuration swap.
pub fn spawn_first_sync_if_new(
    store: &Arc<ConfigStore>,
    runtimes: &Arc<RuntimeTable>,
    canonical: &Arc<CanonicalState>,
    account: &str,
) {
    if !store.account_runtimes || runtimes.get(account).is_some() {
        return;
    }
    let Some(cfg) = store.accounts().iter().find(|a| a.name == account).cloned() else {
        return;
    };
    if (cfg.is_local_only() && !cfg.syncs_only_a_calendar())
        || cfg.auth_method == AuthMethod::RetiredOAuth2
        || crate::config::store_path(account).exists()
    {
        return;
    }
    // Cleared by the first sync itself, whichever way it ends.
    if !runtimes.begin_first_sync(account) {
        return;
    }
    tokio::spawn(super::methods::sync::first_sync(
        Arc::clone(store),
        Arc::clone(runtimes),
        Arc::clone(canonical),
        account.to_string(),
    ));
}

/// Record a start that never produced a runtime and build the change that says
/// so.
pub(crate) fn blocked_by_failure(runtimes: &RuntimeTable, account: &str, reason: String) -> Change {
    warn!("[daemon] could not start the runtime for {account}: {reason}");
    runtimes.insert_failure(account, reason.clone());
    Change::AccountBlocked {
        account: account.to_string(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::super::server::RuntimeHealth;
    use super::*;
    use crate::gate;

    fn parse(text: &str) -> GlobalConfig {
        validate_document(text, Path::new("/c/config.toml")).expect("a valid document")
    }

    /// An omitted field reports the default the loader applied, not nothing,
    /// and both password fields are present and redacted.
    #[test]
    fn the_effective_config_carries_serde_defaults_and_no_secret() {
        let config = parse("[[accounts]]\nname = \"alpha\"\n");
        let json = effective_config(&config);
        assert_eq!(json["email"]["send_hold_secs"], json!(20));
        assert_eq!(json["secrets_backend"], json!("encrypted-file"));
        assert_eq!(json["accounts"][0]["smtp"]["port"], json!(465));
        assert_eq!(json["accounts"][0]["imap"]["password"], json!(REDACTED));
        assert_eq!(json["accounts"][0]["oauth2"], Value::Null);
        assert_eq!(json["accounts"][0]["mailboxes"]["extra"], json!([]));
    }

    /// `[reader] remote_images` is served as the daemon loaded it, the
    /// setting its renditions are written under, so the desktop reader
    /// applies the policy the file `tb` opens carries, and not its own reading
    /// of a `config.toml` edited since the last reload (PERSO-386).
    #[test]
    fn the_effective_config_carries_the_reader_policy_the_renditions_follow() {
        let config = parse("[[accounts]]\nname = \"alpha\"\n");
        assert_eq!(
            effective_config(&config)["reader"],
            json!({"remote_images": false})
        );
        let config = parse("[reader]\nremote_images = true\n\n[[accounts]]\nname = \"alpha\"\n");
        assert_eq!(
            effective_config(&config)["reader"],
            json!({"remote_images": true})
        );
    }

    /// A syntax error reports the 1-based line of the offending token; a
    /// semantic refusal has no span and reports none.
    #[test]
    fn a_diagnostic_has_a_line_only_when_the_parser_gave_one() {
        let broken = "[[accounts]]\nname = \"alpha\"\nnot a key = value = pair\n";
        let diagnostic = validate_document(broken, Path::new("/c/config.toml"))
            .expect_err("the document does not parse");
        assert_eq!(diagnostic.line, Some(3));

        let refused = validate_document(
            "[retention]\nmetadata_horizon_days = 40000\n",
            Path::new("/c/config.toml"),
        )
        .expect_err("the horizon is out of range");
        assert_eq!(refused.line, None);
        assert!(refused.message.contains("metadata_horizon_days"));
    }

    /// An account name that cannot be a directory of its own, or that another
    /// account already has up to case, is refused with a diagnostic naming it.
    #[test]
    fn an_account_name_that_cannot_be_a_directory_is_refused() {
        let doc = |names: &[&str]| {
            names
                .iter()
                .map(|name| format!("[[accounts]]\nname = {}\n", toml::Value::from(*name)))
                .collect::<String>()
        };
        for (names, named) in [
            (vec![""], "empty name"),
            (vec!["a/b"], "\"a/b\""),
            (vec!["a\\b"], "\"a\\\\b\""),
            (vec!["a\0b"], "\"a\\0b\""),
            (vec!["."], "\".\""),
            (vec![".."], "\"..\""),
            (vec!["Work", "work"], "\"work\" duplicates account \"Work\""),
        ] {
            let refused = validate_document(&doc(&names), Path::new("/c/config.toml"))
                .expect_err(&format!("{names:?} is refused"));
            assert!(
                refused.message.contains(named),
                "{names:?}: {:?} does not name {named}",
                refused.message
            );
        }
        validate_document(&doc(&["work", "home"]), Path::new("/c/config.toml"))
            .expect("distinct plain names load");
    }

    /// An account is updated when its effective JSON changed, and a global
    /// setting that resolves into it counts.
    #[test]
    fn the_three_lists_are_sorted_and_derived_from_the_effective_json() {
        let previous = parse("[[accounts]]\nname = \"beta\"\n\n[[accounts]]\nname = \"alpha\"\n");
        let next = parse(
            "[retention]\nbody_horizon_days = 30\n\n[[accounts]]\nname = \"beta\"\n\n\
             [[accounts]]\nname = \"gamma\"\n",
        );
        let plan = Reconcile::between(&previous, &next);
        assert_eq!(plan.added, vec!["gamma".to_string()]);
        assert_eq!(plan.updated, vec!["beta".to_string()]);
        assert_eq!(plan.removed, vec!["alpha".to_string()]);
    }

    /// The scheduled sync interval is part of the effective account, so a
    /// reload that changes it restarts that account's runtime, and with it the
    /// scheduler (#0134).
    #[test]
    fn a_changed_sync_interval_updates_the_account() {
        let previous = parse("[[accounts]]\nname = \"alpha\"\n");
        let next =
            parse("[[accounts]]\nname = \"alpha\"\n\n[accounts.imap]\nsync_interval_secs = 0\n");
        assert_eq!(
            effective_account(&previous, &previous.accounts[0])["imap"]["sync_interval_secs"],
            json!(900),
            "the default"
        );
        let plan = Reconcile::between(&previous, &next);
        assert_eq!(plan.updated, vec!["alpha".to_string()]);
    }

    /// A hook is part of the effective account too, so editing one restarts
    /// the runtime and its hook runner (#0135); a hook that does not validate
    /// is refused before anything is swapped.
    #[test]
    fn a_changed_hook_updates_the_account_and_a_broken_one_is_refused() {
        let hook = |exec: &str| {
            format!(
                "[[accounts]]\nname = \"alpha\"\n\n[[accounts.hooks]]\nname = \"h\"\nexec = [\"{exec}\"]\nmatch = {{ subject = \"x\" }}\n"
            )
        };
        let previous = parse(&hook("a"));
        let next = parse(&hook("b"));
        assert_eq!(
            effective_account(&previous, &previous.accounts[0])["hooks"][0]["timeout_secs"],
            json!(60)
        );
        assert_eq!(
            Reconcile::between(&previous, &next).updated,
            vec!["alpha".to_string()]
        );
        let broken = hook("a").replace("subject = \"x\"", "subject = \"(\"");
        let refused = validate_document(&broken, Path::new("config.toml")).unwrap_err();
        assert!(
            refused.message.contains("regular expression"),
            "{refused:?}"
        );
    }

    /// The keys an account runtime reads from the configuration it started
    /// with and `config.get` does not report, the role folders a server marks
    /// none of, the folder overrides and the draft mirror switch, update the
    /// account too, so a reload restarts its runtime and the edit takes effect
    /// without a daemon restart (PERSO-320).
    #[test]
    fn a_changed_runtime_key_that_config_get_does_not_report_updates_the_account() {
        let base = "[[accounts]]\nname = \"alpha\"\n";
        let previous = parse(base);
        for edit in [
            "\n[accounts.mailboxes]\ndrafts = { server = \"Entwürfe\" }\n",
            "\n[accounts.mailboxes]\ntrash = { server = \"Papierkorb\" }\n",
            "\n[accounts.mailboxes]\njunk = { server = \"Spam\" }\n",
            "\n[[accounts.mailboxes.override]]\nmatch = \"Archive/*\"\npolicy = \"ignore\"\n",
            "\n[accounts.drafts]\nmirror = false\n",
        ] {
            let next = parse(&format!("{base}{edit}"));
            assert_eq!(
                Reconcile::between(&previous, &next).updated,
                vec!["alpha".to_string()],
                "{edit}"
            );
            assert_eq!(
                Reconcile::between(&next, &next),
                Reconcile::default(),
                "an unchanged {edit} is no change"
            );
        }
    }

    /// A reformatted file is not a change.
    #[test]
    fn a_reformatted_document_reconciles_to_nothing() {
        let previous = parse("[[accounts]]\nname = \"alpha\"\n");
        let next = parse("# a comment\n\n[[accounts]]\n\nname = \"alpha\"\n\n");
        assert_eq!(Reconcile::between(&previous, &next), Reconcile::default());
    }

    /// A startup start that lost the race to a swap does nothing: not for an
    /// account the swap removed, not over the runtime the swap started, and it
    /// starts the account that is still configured and still unstarted.
    #[tokio::test]
    async fn a_startup_start_defers_to_a_swap_that_got_there_first() {
        let canonical = Arc::new(CanonicalState::new(
            super::super::state::InstanceId::new("test"),
            Vec::new(),
        ));
        let runtimes = Arc::new(RuntimeTable::default());
        let store = ConfigStore::new(
            PathBuf::from("/c/config.toml"),
            ConfigState::Ok,
            parse(
                "[[accounts]]\nname = \"zz-startup-kept\"\n\n\
                 [[accounts]]\nname = \"zz-startup-swapped\"\n",
            ),
            true,
        );

        // Removed by a swap before its start ran.
        assert!(
            !start_configured(
                &store,
                &runtimes,
                &canonical,
                "zz-startup-gone",
                super::super::opening::begin("zz-startup-gone")
            )
            .await
        );
        assert_eq!(runtimes.state_of("zz-startup-gone"), None);
        assert!(
            !super::super::opening::is_starting("zz-startup-gone"),
            "the start that never ran ends the startup's mark itself"
        );

        // Started by a swap already: its entry is left as the swap made it.
        runtimes.insert_failure("zz-startup-swapped", "the swap's own start".to_string());
        assert!(
            !start_configured(
                &store,
                &runtimes,
                &canonical,
                "zz-startup-swapped",
                super::super::opening::begin("zz-startup-swapped")
            )
            .await
        );
        assert_eq!(
            runtimes.health_of("zz-startup-swapped"),
            RuntimeHealth::Failed("the swap's own start".to_string())
        );
        assert!(!super::super::opening::is_starting("zz-startup-swapped"));

        // Still configured and unstarted: started, which for an account with
        // no local store is the `blocked` entry that says so.
        assert!(
            start_configured(
                &store,
                &runtimes,
                &canonical,
                "zz-startup-kept",
                super::super::opening::begin("zz-startup-kept")
            )
            .await
        );
        assert!(matches!(
            runtimes.health_of("zz-startup-kept"),
            RuntimeHealth::Failed(reason) if reason.contains("no local store")
        ));
        assert!(!super::super::opening::is_starting("zz-startup-kept"));
    }

    /// The startup's mark is dropped while its start still holds the swap
    /// lock shared, on each of its returns, so a swap queued on the lock
    /// cannot take its own mark on the account before the startup's ends it
    /// (the marks are names, not counts). The drop is observed on this
    /// thread: the default current-thread runtime runs `start_configured`
    /// here, and the observer is keyed by an account no other test marks.
    #[tokio::test]
    async fn a_startup_mark_is_dropped_under_the_shared_swap_lock() {
        use super::super::opening::{begin, drop_observer};
        use std::cell::RefCell;
        use std::rc::Rc;

        let canonical = Arc::new(CanonicalState::new(
            super::super::state::InstanceId::new("test"),
            Vec::new(),
        ));
        let runtimes = Arc::new(RuntimeTable::default());
        let store = Rc::new(ConfigStore::new(
            PathBuf::from("/c/config.toml"),
            ConfigState::Ok,
            parse(
                "[[accounts]]\nname = \"zz-order-kept\"\n\n\
                 [[accounts]]\nname = \"zz-order-swapped\"\n",
            ),
            true,
        ));
        runtimes.insert_failure("zz-order-swapped", "the swap's own start".to_string());

        // Left the configuration, started by a swap, started here.
        for (account, started) in [
            ("zz-order-gone", false),
            ("zz-order-swapped", false),
            ("zz-order-kept", true),
        ] {
            let locked_at_drop = Rc::new(RefCell::new(Vec::new()));
            let _observing = drop_observer::observe(account, {
                let store = Rc::clone(&store);
                let locked_at_drop = Rc::clone(&locked_at_drop);
                move || {
                    let locked = store.swap.try_write().is_err();
                    locked_at_drop.borrow_mut().push(locked);
                }
            });
            assert_eq!(
                start_configured(&store, &runtimes, &canonical, account, begin(account)).await,
                started,
                "{account}"
            );
            assert_eq!(
                *locked_at_drop.borrow(),
                vec![true],
                "{account}: the mark is dropped once, with the swap lock still held"
            );
        }
    }

    /// A swap that restarts an account while its first sync runs: the first
    /// sync has created the store and holds the engine lock, so the start
    /// records the pending state rather than bringing up a runtime blocked on
    /// that lock for good, and the first sync is then the one caller that may
    /// start it. Driven through `reconcile`, the path a `config.set` takes.
    #[tokio::test]
    async fn a_swap_during_the_first_sync_leaves_the_start_to_the_first_sync() {
        let account = "zz-first-sync-race";
        let data = tempfile::tempdir().expect("tempdir");
        // Thread-local, so every step below stays on this test's thread and
        // no runtime is built (`AccountRuntime::start` runs off-thread).
        let _data = crate::config::test_env::DataDirOverride::set(data.path());
        let store_file = crate::config::store_path(account);
        std::fs::create_dir_all(store_file.parent().expect("a parent")).expect("account dir");
        std::fs::write(&store_file, b"").expect("the store the first sync created");

        let canonical = Arc::new(CanonicalState::new(
            super::super::state::InstanceId::new("test"),
            Vec::new(),
        ));
        let runtimes = Arc::new(RuntimeTable::default());
        let watch = Arc::new(super::super::watch::DraftWatch::new(
            super::super::watch::WatchRoots::new(),
            super::super::watch::WatchConfig::default(),
        ));
        let document = |interval: u64| {
            parse(&format!(
                "[[accounts]]\nname = \"{account}\"\n\n[accounts.imap]\nsync_interval_secs = {interval}\n"
            ))
        };
        let store = ConfigStore::new(
            PathBuf::from("/c/config.toml"),
            ConfigState::Ok,
            document(300),
            true,
        );
        // Where `spawn_first_sync_if_new` leaves the account: the failed start
        // of an account with no store, and the first sync marked in flight.
        runtimes.insert_failure(account, "no local store yet".to_string());
        assert!(runtimes.begin_first_sync(account));
        assert!(
            !runtimes.begin_first_sync(account),
            "a second first sync is not spawned beside the first"
        );

        let (fetcher, _) = super::super::server_copies::tests::counting(b"raw");
        let copies = super::super::server_copies::ServerCopies::new(fetcher);
        let plan = reconcile(
            &store,
            &runtimes,
            &canonical,
            &watch,
            &copies,
            ConfigState::Ok,
            document(600),
        )
        .await;
        assert_eq!(plan.updated, vec![account.to_string()]);
        assert!(
            runtimes.get(account).is_none(),
            "no runtime beside the first sync"
        );
        assert!(matches!(
            runtimes.health_of(account),
            RuntimeHealth::Failed(reason) if reason.contains("running its first sync")
        ));

        // The first sync ends: its mark goes, and it is the one caller that
        // finds the pending start to replace.
        runtimes.end_first_sync(account);
        assert!(!runtimes.first_sync_running(account));
        assert!(runtimes.take_failure(account));
        assert!(!runtimes.take_failure(account));
    }

    /// A swap drops the server copies of an account it removes or changes,
    /// and keeps the ones of an account it leaves alone (PERSO-155); the
    /// markup kept of a removed account's messages goes too (D4).
    #[tokio::test]
    async fn a_swap_forgets_the_server_copies_of_a_removed_or_changed_account() {
        use super::super::server_copies::{tests::counting, Request, ServerCopies};

        let canonical = Arc::new(CanonicalState::new(
            super::super::state::InstanceId::new("test"),
            Vec::new(),
        ));
        let runtimes = Arc::new(RuntimeTable::default());
        let watch = Arc::new(super::super::watch::DraftWatch::new(
            super::super::watch::WatchRoots::new(),
            super::super::watch::WatchConfig::default(),
        ));
        let accounts = |kept_interval: u64, changed_interval: u64, removed: bool| {
            let mut text = format!(
                "[[accounts]]\nname = \"zz-kept\"\n\n[accounts.imap]\nsync_interval_secs = {kept_interval}\n\n\
                 [[accounts]]\nname = \"zz-changed\"\n\n[accounts.imap]\nsync_interval_secs = {changed_interval}\n"
            );
            if !removed {
                text.push_str("\n[[accounts]]\nname = \"zz-removed\"\n");
            }
            parse(&text)
        };
        // No account runtimes, so the swap starts and stops nothing.
        let store = ConfigStore::new(
            PathBuf::from("/c/config.toml"),
            ConfigState::Ok,
            accounts(300, 300, false),
            false,
        );
        let (fetcher, calls) = counting(b"raw");
        let copies = ServerCopies::new(fetcher);
        let request = |account: &str| Request {
            account: AccountConfig {
                name: account.to_string(),
                ..Default::default()
            },
            secrets: Default::default(),
            message_id: "<m@x>".to_string(),
            mailbox: "sent".to_string(),
        };
        for account in ["zz-kept", "zz-changed", "zz-removed"] {
            copies.get(request(account)).await.expect("a copy");
            super::super::methods::markup_cache::keep(account, 1, "a", "<p>kept</p>");
        }
        assert_eq!(copies.len(), 3);

        let plan = reconcile(
            &store,
            &runtimes,
            &canonical,
            &watch,
            &copies,
            ConfigState::Ok,
            accounts(300, 600, true),
        )
        .await;
        assert_eq!(plan.updated, vec!["zz-changed".to_string()]);
        assert_eq!(plan.removed, vec!["zz-removed".to_string()]);
        assert_eq!(copies.len(), 1);
        // The markup of a removed account's messages goes with it; a changed
        // account keeps its own, which names its blobs by their hashes.
        let markup_of = super::super::methods::markup_cache::entries_of;
        assert_eq!(markup_of("zz-removed"), 0, "the removed account's markup");
        assert_eq!(markup_of("zz-kept"), 1);
        assert_eq!(markup_of("zz-changed"), 1);
        copies.get(request("zz-kept")).await.expect("a copy");
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "the kept account's copy is served without a download"
        );
    }

    /// Startup starts share the swap lock, so one in flight does not hold up
    /// another account's, while a swap still waits for both.
    ///
    /// On a paused clock: the start's blocking work (the owed moves, behind
    /// the process-wide blocked-senders lock other tests hold) stops the
    /// clock from advancing, so a bound elapses only once nothing but a lock
    /// is left to wait on, however loaded the machine is.
    #[tokio::test(start_paused = true)]
    async fn startup_starts_run_beside_each_other_but_not_beside_a_swap() {
        let canonical = Arc::new(CanonicalState::new(
            super::super::state::InstanceId::new("test"),
            Vec::new(),
        ));
        let runtimes = Arc::new(RuntimeTable::default());
        let store = ConfigStore::new(
            PathBuf::from("/c/config.toml"),
            ConfigState::Ok,
            parse("[[accounts]]\nname = \"zz-startup-parallel\"\n"),
            true,
        );
        let bound = std::time::Duration::from_secs(5);

        let in_flight = store.share_swap().await;
        let started = tokio::time::timeout(
            bound,
            start_configured(
                &store,
                &runtimes,
                &canonical,
                "zz-startup-parallel",
                super::super::opening::begin("zz-startup-parallel"),
            ),
        )
        .await;
        assert_eq!(
            started,
            Ok(true),
            "a second startup start waited on the first"
        );
        let swap = tokio::time::timeout(std::time::Duration::from_millis(50), store.lock_swap());
        assert!(swap.await.is_err(), "a swap ran beside a startup start");
        drop(in_flight);
        assert!(tokio::time::timeout(bound, store.lock_swap()).await.is_ok());
    }

    /// A swap that changes an account while its tick runs: the stop waits for
    /// the tick, so the replacement takes the engine lock and comes up ready
    /// rather than blocked for good.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_reload_mid_tick_leaves_the_replacement_ready() {
        use crate::daemon::runtime::account::{AccountRuntime, DrainHook, TickHooks, TickKind};
        use futures::future::FutureExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = crate::config::AccountConfig {
            name: "alpha".to_string(),
            ..Default::default()
        };
        let gate = Arc::new(gate::Gate::new());
        let quiet: DrainHook = Arc::new(|_ctx| async { String::new() }.boxed());
        let held = Arc::clone(&gate);
        let hooks = TickHooks {
            outbox: Arc::clone(&quiet),
            mutations: quiet,
            body: Arc::new(move |_ctx| {
                let gate = Arc::clone(&held);
                async move {
                    gate.pass().await;
                    Ok(())
                }
                .boxed()
            }),
        };
        let runtimes = Arc::new(RuntimeTable::default());
        let old = AccountRuntime::start_at_with_hooks(dir.path(), cfg.clone(), 1, hooks)
            .expect("a free lock");
        runtimes.insert(Arc::new(old));
        assert_eq!(runtimes.state_of("alpha"), Some("ready"));

        // The tick holds its own clone, exactly as `tick_and_commit` does.
        let ticking = runtimes.get("alpha").expect("the runtime");
        // Kept past the tick's end, as `tick_and_commit` keeps it past the
        // commit: the lock must come free without waiting for this clone.
        let tick = tokio::spawn(async move {
            let outcome = ticking.tick(TickKind::Quick).await;
            (outcome, ticking)
        });
        gate.arrived(1).await;

        let stopper = Arc::clone(&runtimes);
        let stop = tokio::spawn(async move { stop_account(&stopper, "alpha").await });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!stop.is_finished(), "the stop waits for the tick in flight");
        gate.open(1);
        stop.await.expect("the stop task");

        // `start_account`'s own step, against the same lock file.
        let replacement = AccountRuntime::start_at_with_hooks(
            dir.path(),
            cfg,
            1,
            TickHooks {
                outbox: Arc::new(|_ctx| async { String::new() }.boxed()),
                mutations: Arc::new(|_ctx| async { String::new() }.boxed()),
                body: Arc::new(|_ctx| async { Ok(()) }.boxed()),
            },
        )
        .expect("the start");
        runtimes.insert(Arc::new(replacement));
        assert_eq!(
            runtimes.state_of("alpha"),
            Some("ready"),
            "the replacement took the lock the retired runtime gave up"
        );
        let (outcome, _clone) = tick.await.expect("the tick task");
        assert!(
            !outcome.blocked,
            "the tick that was running finished normally"
        );

        // And the retired runtime refuses a tick it is asked for afterwards.
        let other = tempfile::tempdir().expect("tempdir");
        let retired = AccountRuntime::start_at_with_hooks(
            other.path(),
            crate::config::AccountConfig::default(),
            1,
            TickHooks {
                outbox: Arc::new(|_ctx| async { String::new() }.boxed()),
                mutations: Arc::new(|_ctx| async { String::new() }.boxed()),
                body: Arc::new(|_ctx| async { panic!("a retired runtime ticks nothing") }.boxed()),
            },
        )
        .expect("a free lock");
        assert!(retired.retire(std::time::Duration::from_secs(1)).await);
        assert!(retired.tick(TickKind::Quick).await.blocked);
    }
}
