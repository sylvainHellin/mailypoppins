//! Building the TUI's model from a `state.bootstrap` snapshot (P5-U2, #0124).
//!
//! Two entry points, one of them the other's caller:
//!
//! - [`App::from_bootstrap`] builds a whole `App` out of a snapshot, which is
//!   what the daemon-backed golden frames (`ui::golden_frames_daemon`) render.
//! - [`App::apply_bootstrap`] lands a snapshot on an `App` that is already on
//!   screen, which is what the running TUI does: the shell paints from
//!   [`App::new`] first (#0003), and the bootstrap arrives a beat later.
//!
//! # What a bootstrap owns
//!
//! Four things a frame can show: which accounts there are, how each one is
//! doing, which mailboxes they have, and what the counts are. It carries no
//! message row by design - the whole-list transfer
//! (`docs/baselines/decisions/list-transfer.md`) is a query per mailbox open,
//! which is P5-U3's - so the list, the cursor, the overlays and the preview
//! stay whatever they were. Nothing here opens a store, takes an engine lock or
//! walks a mail directory.
//!
//! # The rule that keeps today's frames byte-identical
//!
//! [`App::apply_bootstrap`] touches an account **only while it is still
//! `opening`**: the background open of #0003 clears that marker when it lands
//! with the counts the account really has, and a bootstrap that arrives a beat
//! after it at startup may not put a snapshot's numbers back over them.
//!
//! # The rule that keeps a recovered client honest
//!
//! [`App::apply_resync_bootstrap`] is the other entry, and it skips nothing.
//! A `state.resync_required` or a reconnect to a new instance means the events
//! between the last watermark and this snapshot are gone, so an account that
//! opened long ago holds mailboxes, counts and cached listings that no event
//! will ever correct: the watermark moves past them. That entry therefore
//! drops every per-account listing cache, re-applies the snapshot's mailboxes
//! and counts over every account it names, and reloads the open mailbox
//! through [`App::reload_current_mailbox`], the same off-thread daemon-backed
//! path a mailbox switch takes.
//!
//! Both entries are the one place the event watermark is set (P5-U8), which is
//! why a resync and a reconnect are spelled "bootstrap again" rather than
//! "clear a flag".

use mp_protocol::state::{AccountState as WireAccountState, Bootstrap, FolderPolicy, MailboxRow};

use crate::glyphs;

use super::{AccountState, App, MailboxInfo, MailboxKind, StatusLevel};

impl App {
    /// Build an `App` from a daemon snapshot and the configuration the same
    /// daemon was seeded from.
    ///
    /// The accounts are the *snapshot's*, in the snapshot's order (which is
    /// `config.toml`'s), with `active_account` at 0: the daemon is the
    /// authority on which accounts exist, and a client that iterated its own
    /// config instead would show an account the daemon has never heard of.
    /// `global_config` supplies each account's [`mp_core::config::AccountConfig`]
    /// (paths, mailbox mapping, credentials), because none of that is on the
    /// wire; an account the snapshot names and the config does not gets a
    /// default config carrying its name, so it renders as a row rather than
    /// vanishing.
    pub fn from_bootstrap(
        global_config: mp_core::config::GlobalConfig,
        bootstrap: &Bootstrap,
    ) -> App {
        // Before the first frame, as `App::new` does it: `theme::init` is a
        // `OnceLock`, so whichever constructor runs first decides the theme for
        // the process.
        let theme_warning = crate::theme::init(&global_config.theme);
        let glyphs_warning = crate::glyphs::init(&global_config.glyphs);

        let accounts: Vec<AccountState> = bootstrap
            .snapshot
            .accounts
            .iter()
            .map(|account| {
                let config = global_config
                    .accounts
                    .iter()
                    .find(|configured| configured.name == account.name)
                    .cloned()
                    .unwrap_or_else(|| mp_core::config::AccountConfig {
                        name: account.name.clone(),
                        ..Default::default()
                    });
                AccountState::new(config)
            })
            .collect();

        let mut app = App::shell(global_config, accounts);
        app.apply_bootstrap(bootstrap);
        // The active account's fields become the live ones. Safe here and only
        // here: this `App` has never been on screen, so there is no cursor,
        // no selection and no scroll position to overwrite.
        app.load_from_account(0);

        for warning in [theme_warning, glyphs_warning].into_iter().flatten() {
            app.push_status(warning, StatusLevel::Warning);
        }

        app
    }

    /// Land a snapshot on an `App` that already exists.
    ///
    /// Per account, matched by name: the mailbox rows, the counts, and whether
    /// it is still opening. Accounts the snapshot does not name are left alone
    /// rather than removed, because a configuration reload is
    /// `config.changed`'s business (P5-U8) and dropping an `AccountState` here
    /// would invalidate `active_account` mid-frame.
    ///
    /// An account whose store has already been opened in the background is
    /// skipped whole (see the module header): at startup that open is the
    /// fresher answer, and the events that follow keep it fresh.
    /// [`App::apply_resync_bootstrap`] is the entry for the case where they
    /// did not.
    pub fn apply_bootstrap(&mut self, bootstrap: &Bootstrap) {
        self.land_bootstrap(bootstrap, false);
    }

    /// Land the snapshot the client asked for at startup, then count the
    /// notes for the sidebar's agent notes (PERSO-429): the snapshot carries
    /// no notes, so one `note.list` follows it, and every `note.changed`
    /// after it carries the whole list again.
    pub fn apply_startup_bootstrap(&mut self, bootstrap: &Bootstrap) {
        self.apply_bootstrap(bootstrap);
        self.load_note_counts();
    }

    /// Land a snapshot after a resync or a reconnect, over every account.
    ///
    /// The recovery entry, and the difference from [`App::apply_bootstrap`] is
    /// that nothing is skipped: the client has just been told that the events
    /// between its watermark and this snapshot are unavailable, so an account
    /// that opened before the gap keeps mailboxes, counts and cached listings
    /// that nothing will refresh once the watermark moves past them. Every
    /// account the snapshot names takes the snapshot's mailboxes and counts,
    /// every per-account listing cache is dropped, and the open mailbox is
    /// reloaded through the ordinary off-thread path.
    pub fn apply_resync_bootstrap(&mut self, bootstrap: &Bootstrap) {
        self.land_bootstrap(bootstrap, true);
        // Off the UI thread, through `Action::LoadMailbox`, which is where the
        // daemon-backed listing comes from since P5-U4: the stale list stays
        // visible until the fresh one lands, as it does on a same-mailbox
        // reload.
        self.reload_current_mailbox();
    }

    /// The body both entries share; `resync` is what the module header calls
    /// the recovery rule.
    fn land_bootstrap(&mut self, bootstrap: &Bootstrap, resync: bool) {
        // Which patches the daemon promised on this connection (T3).
        self.patches.negotiate(&bootstrap.capabilities);
        // The only place a watermark is set (P5-U8). The instance and the
        // revision are the daemon's word about the state this snapshot
        // describes, so every event above it is comparable and everything at or
        // below it is already here.
        // Read before the watermark clears it: a sync the stop left without
        // its end was cut short by that stop.
        let stopping = self.events.daemon_stopping();
        let orphaned = self
            .events
            .watermark(&bootstrap.instance_id, bootstrap.revision);
        // The holds are the daemon's word too, the very listing
        // `send.hold_status` answers. A restarted daemon's list drops the
        // timers that died with the previous one, so `u` is not caught as a
        // cancel for an operation it never saw; a same-instance reconnect's
        // list drops a hold whose fire or cancel was published while the
        // socket was down, which no event would ever remove.
        self.holds = bootstrap.snapshot.holds.clone();
        self.hold = self.holds.last().cloned();
        // The connection this snapshot was taken on, which a reminder names
        // when this TUI is the one to notify (PERSO-255); `0` is a daemon
        // that does not say.
        self.connection = (bootstrap.connection != 0).then_some(bootstrap.connection);
        if !orphaned.is_empty() {
            // The daemon that was running them is gone, so the spinner they
            // are holding up would never come down.
            log::warn!(
                "[events] {} operation(s) died with the previous daemon",
                orphaned.len()
            );
            self.bg_count = self.bg_count.saturating_sub(orphaned.len());
        }
        // A sync the announced stop left without its end says what
        // `mp sync` and the desktop say of it; one whose daemon died without
        // announcing a stop says it was dropped, as the desktop does.
        if stopping {
            self.say_syncs_cut_by_the_stop(&orphaned);
        } else {
            self.say_syncs_dropped(&orphaned);
        }
        // The daemon's current complaints, in its own report order, landed the
        // same way a `diagnostic.check_changed` is (P6-U8): a window that opens
        // the activity overlay a second after starting finds them in it rather
        // than waiting for the next flip, which may never come. A healthy
        // daemon sends an empty array and writes nothing, which is what keeps
        // every golden frame on its `No activity yet` line. A check already
        // held as it is (a same-instance reconnect, a warning that did not
        // move while the socket was down) is not logged again; the snapshot
        // then replaces the held map whole, so a check that cleared while away
        // is let go of without a line.
        let held = std::mem::take(&mut self.held_checks);
        for diagnostic in &bootstrap.snapshot.diagnostics {
            let known = held.get(&diagnostic.name).is_some_and(|(status, detail)| {
                *status == diagnostic.status && *detail == diagnostic.detail
            });
            if !known {
                crate::events::land_check(self, diagnostic);
            }
        }
        self.held_checks = bootstrap
            .snapshot
            .diagnostics
            .iter()
            .filter(|check| check.status != mp_protocol::diagnostic::CheckStatus::Ok)
            .map(|check| (check.name.clone(), (check.status, check.detail.clone())))
            .collect();
        // A refused login (PERSO-296) moves its account's check, whose event
        // this snapshot stands in for: an account the snapshot reports not ok
        // reads `account.credentials` again, and so does one held as rejected,
        // whose check may have cleared while away (a restarted daemon has
        // forgotten the refusal). An `App` with no session yet reads nothing,
        // and the account's background open asks for them anyway.
        let moved: Vec<usize> = (0..self.accounts.len())
            .filter(|&index| {
                let name = format!("account:{}", self.accounts[index].account_config.name);
                self.login_rejected(index).is_some() || self.held_checks.contains_key(&name)
            })
            .collect();
        for index in moved {
            self.refresh_credentials(index);
        }
        // The reminders that fired before this client started or while it
        // was away (PERSO-255) are the daemon's to list, as no event brings
        // them back.
        self.reload_reminders();
        // A row the drains stopped retrying while this client was away
        // (PERSO-330) moves no outbox counts once it is back, so an account
        // the snapshot counts a failed row in reads its outbox, and the row
        // is said once, as the desktop's first read of it says it.
        for (account, counts) in &bootstrap.snapshot.outbox {
            if counts.failed > 0 {
                self.tell_retry_stops(account);
            }
        }
        for account in &bootstrap.snapshot.accounts {
            let Some(index) = self
                .accounts
                .iter()
                .position(|state| state.account_config.name == account.name)
            else {
                continue;
            };
            // The runtime's own state lands on every bootstrap, an account
            // that already opened included: a runtime can block after it
            // served, and the picker says so.
            self.accounts[index].blocked = account.state == WireAccountState::Blocked;
            // The last pass's verdict too, so a sync that failed before this
            // client started (or while it was disconnected) is marked in the
            // picker and the sidebar, as the desktop's picker marks it.
            land_sync_health(&mut self.accounts[index].sync_health, &account.sync_health);
            self.accounts[index]
                .given_up
                .clone_from(&account.sync_health.given_up);
            if !resync && !self.accounts[index].opening {
                continue;
            }

            let rows = bootstrap.snapshot.mailboxes_of(&account.name);
            let state = &mut self.accounts[index];
            if resync {
                // Every cached listing predates the gap, whatever the rows
                // below do with the sidebar. Dropped rather than kept: a row
                // the client never heard about being removed is worse than a
                // reload.
                state.email_cache.fill(None);
            }
            if !rows.is_empty() {
                let template = super::build_mailboxes(&state.account_config);
                state.mailboxes = rows
                    .iter()
                    .map(|row| mailbox_info(&template, row))
                    .collect();
                state.mailbox_counts = rows.iter().map(|row| row.total as usize).collect();
                state.mailbox_unread = rows.iter().map(|row| row.unread as usize).collect();
                // The per-mailbox caches are indexed by the same position, so
                // they follow the row count or the next lookup is out of
                // bounds. Nothing is lost: on the startup entry this account
                // has not been opened, and on the resync entry the caches were
                // just dropped anyway.
                state.email_cache = vec![None; rows.len()];
            }
            // Ready clears the #0003 marker; `opening` and `blocked` both
            // leave it, because neither is an account whose counts can be
            // trusted. `blocked` is told apart above, for the picker.
            state.opening = !account.state.is_ready();

            if index == self.active_account {
                // Mirror what a bootstrap owns into the live view, the way
                // `BgResult::AccountOpened` does, rather than reloading the
                // whole account: the cursor, the selection and the scroll
                // positions belong to the frame that is already on screen.
                self.mailboxes = self.accounts[index].mailboxes.clone();
                self.mailbox_counts = self.accounts[index].mailbox_counts.clone();
                self.mailbox_unread = self.accounts[index].mailbox_unread.clone();
                self.email_cache = self.accounts[index].email_cache.clone();
                if self.active_mailbox >= self.mailboxes.len() {
                    self.active_mailbox = 0;
                    self.sidebar_index = 0;
                }
            }
        }
    }
}

/// A snapshot's `sync_health` landed on the account's own mark (#0071).
///
/// The mark follows the daemon's verdict and keeps what the client counted:
/// a failure the client already marks keeps its repeat count, a clean pass
/// clears it, and `unknown` (a daemon no pass has finished on, as after a
/// restart) leaves whatever the client knew. The time is the daemon's, so the
/// headline names when the pass failed rather than when the client heard.
fn land_sync_health(
    mark: &mut mp_core::sync_health::SyncHealth,
    wire: &mp_protocol::state::SyncHealth,
) {
    use mp_core::sync_health::SyncHealth;
    use mp_protocol::state::SyncHealthState;

    let at = wire
        .at
        .as_deref()
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        .map(|at| at.with_timezone(&chrono::Local))
        .unwrap_or_else(chrono::Local::now);
    match wire.state {
        SyncHealthState::Unknown => {}
        SyncHealthState::Failed if !mark.is_failed() => {
            *mark = mark.updated(Err(wire.reason.as_deref().unwrap_or_default()), at);
        }
        SyncHealthState::Ok if !matches!(mark, SyncHealth::Ok { .. }) => {
            *mark = SyncHealth::Ok { at };
        }
        SyncHealthState::Failed | SyncHealthState::Ok => {}
    }
}

/// One wire mailbox row as the sidebar's [`MailboxInfo`].
///
/// The icon and the [`MailboxKind`] a renderer branches on come from the role,
/// via the same [`build_mailboxes`](super::build_mailboxes) the four fixed rows
/// are drawn from, so the two cannot disagree about what an Inbox looks like.
/// The label, the slug and the server name come from the wire, because those
/// are what a daemon can know that a client's own config cannot: the label an
/// account gave its Inbox, the store key its messages are filed under, and
/// the folder the server lists for it (#0141). A daemon that predates the
/// `server` member leaves it out, and the row then takes the configured
/// mailbox's server name, as it did before.
///
/// The template is matched by slug first and by kind second, the second only
/// for the role rows: two extra mailboxes are two `Extra` entries only their
/// slug tells apart, so one the config does not describe never borrows a
/// sibling's server name.
pub(super) fn mailbox_info(template: &[MailboxInfo], row: &MailboxRow) -> MailboxInfo {
    let kind = match row.role.as_str() {
        "inbox" => MailboxKind::Inbox,
        "drafts" => MailboxKind::Drafts,
        "sent" => MailboxKind::Sent,
        "archive" => MailboxKind::Archive,
        _ => MailboxKind::Extra,
    };
    let base = template
        .iter()
        .find(|info| info.id == row.slug)
        .or_else(|| {
            (kind != MailboxKind::Extra)
                .then(|| template.iter().find(|info| info.kind == kind))
                .flatten()
        });
    let icon = match (row.role.as_str(), row.policy, base) {
        ("trash", ..) => glyphs::MAILBOX_TRASH.get(),
        ("junk", ..) => glyphs::MAILBOX_JUNK.get(),
        (_, _, Some(info)) => info.icon,
        (_, FolderPolicy::StatusOnly, None) => glyphs::MAILBOX_STATUS_ONLY.get(),
        (_, _, None) => glyphs::MAILBOX_OTHER.get(),
    };
    // A daemon that predates the `server` member: the configured mailbox's
    // name, and for a mailbox the config does not describe its label, which is
    // what `build_mailboxes` does for a configured extra.
    let server_name = match (kind, &row.server, base) {
        (MailboxKind::Drafts, ..) => None,
        (_, Some(server), _) => Some(server.clone()),
        (_, None, Some(info)) => info.server_name.clone(),
        (MailboxKind::Extra, None, None) => Some(row.label.clone()),
        (_, None, None) => None,
    };
    MailboxInfo {
        label: row.label.clone(),
        icon,
        id: row.slug.clone(),
        kind,
        server_name,
    }
}

impl App {
    /// Take the daemon's sidebar hierarchy for the active account when it is
    /// not the one on screen (#0141): a tick listed a folder the server just
    /// created, or one it stopped listing.
    ///
    /// The open mailbox, the sidebar cursor and every cached listing follow
    /// their mailbox by slug rather than by position, so a row added above the
    /// open one does not swap the list under the user; a mailbox that went
    /// away falls back to the Inbox. Answers whether anything changed.
    pub(crate) fn adopt_mailbox_rows(&mut self, rows: &[MailboxRow]) -> bool {
        if rows.is_empty() {
            return false;
        }
        let template = super::build_mailboxes(&self.account_config);
        let fresh: Vec<MailboxInfo> = rows
            .iter()
            .map(|row| mailbox_info(&template, row))
            .collect();
        let same = fresh.len() == self.mailboxes.len()
            && fresh.iter().zip(&self.mailboxes).all(|(a, b)| {
                a.id == b.id
                    && a.label == b.label
                    && a.server_name == b.server_name
                    && a.kind == b.kind
            });
        if same {
            return false;
        }
        let id_at = |index: usize, list: &[MailboxInfo]| list.get(index).map(|m| m.id.clone());
        let follow = |id: Option<String>| {
            id.and_then(|id| fresh.iter().position(|m| m.id == id))
                .unwrap_or(0)
        };
        let active = follow(id_at(self.active_mailbox, &self.mailboxes));
        let cursor = follow(id_at(self.sidebar_index, &self.mailboxes));
        let cache: Vec<_> = fresh
            .iter()
            .map(|m| {
                self.mailboxes
                    .iter()
                    .position(|old| old.id == m.id)
                    .and_then(|old| self.email_cache.get(old).cloned().flatten())
            })
            .collect();
        let moved_away = self
            .mailboxes
            .get(self.active_mailbox)
            .is_some_and(|m| !fresh.iter().any(|f| f.id == m.id));
        self.mailboxes = fresh;
        self.email_cache = cache;
        self.mailbox_counts.resize(self.mailboxes.len(), 0);
        self.sidebar_index = cursor;
        if let Some(state) = self.accounts.get_mut(self.active_account) {
            state.mailboxes = self.mailboxes.clone();
            state.email_cache = self.email_cache.clone();
        }
        if moved_away {
            self.switch_mailbox(active);
        } else {
            self.active_mailbox = active;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_protocol::state::{AccountSnapshot, Snapshot};
    use std::collections::BTreeMap;

    fn row(role: &str, slug: &str, label: &str, total: u64) -> MailboxRow {
        MailboxRow {
            role: role.to_string(),
            slug: slug.to_string(),
            label: label.to_string(),
            total,
            unread: 0,
            badge: 0,
            ..Default::default()
        }
    }

    /// The four rows a configured account always has, with the hand-built
    /// fixture's counts.
    fn four_rows() -> Vec<MailboxRow> {
        vec![
            row("inbox", "inbox", "Inbox", 5),
            row("drafts", "drafts", "Drafts", 2),
            row("sent", "sent", "Sent", 41),
            row("archive", "archive", "Archive", 128),
        ]
    }

    fn bootstrap(name: &str, state: WireAccountState, rows: Vec<MailboxRow>) -> Bootstrap {
        Bootstrap {
            instance_id: "test".to_string(),
            revision: 1,
            capabilities: vec!["state.bootstrap".to_string()],
            connection: 1,
            snapshot: Snapshot {
                accounts: vec![AccountSnapshot {
                    name: name.to_string(),
                    state,
                    ..Default::default()
                }],
                mailboxes: BTreeMap::from([(name.to_string(), rows)]),
                ..Default::default()
            },
        }
    }

    fn config(name: &str) -> mp_core::config::GlobalConfig {
        mp_core::config::GlobalConfig {
            accounts: vec![mp_core::config::AccountConfig {
                name: name.to_string(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// A ready snapshot gives one account, its rows in the snapshot's order,
    /// its counts, and no loading marker.
    #[test]
    fn a_ready_snapshot_becomes_the_sidebar() {
        let _data = mp_core::config::test_env::TestDataDir::new();
        let app = App::from_bootstrap(
            config("fixture"),
            &bootstrap("fixture", WireAccountState::Ready, four_rows()),
        );

        assert_eq!(app.accounts.len(), 1);
        assert_eq!(app.active_account, 0);
        assert!(!app.accounts[0].opening, "a ready account is not opening");
        assert_eq!(
            app.mailboxes
                .iter()
                .map(|m| m.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Inbox", "Drafts", "Sent", "Archive"]
        );
        assert_eq!(app.mailbox_counts, vec![5, 2, 41, 128]);
        assert_eq!(app.mailboxes[0].kind, MailboxKind::Inbox);
        assert_eq!(app.mailboxes[3].kind, MailboxKind::Archive);
        assert!(app.emails.is_empty(), "a bootstrap carries no message row");
    }

    /// An `opening` snapshot keeps the #0003 loading state, whatever counts it
    /// happens to carry.
    #[test]
    fn an_opening_snapshot_keeps_the_loading_state() {
        let _data = mp_core::config::test_env::TestDataDir::new();
        let app = App::from_bootstrap(
            config("fixture"),
            &bootstrap("fixture", WireAccountState::Opening, four_rows()),
        );
        assert!(app.accounts[0].opening);
        assert!(!app.accounts[0].blocked, "opening is not blocked");
    }

    /// A `blocked` snapshot is told apart from an opening one, for the account
    /// picker, and a later snapshot that reports the runtime ready clears it,
    /// on an account that already opened as well.
    #[test]
    fn a_blocked_snapshot_marks_the_account_blocked_until_a_ready_one() {
        let _data = mp_core::config::test_env::TestDataDir::new();
        let mut app = App::from_bootstrap(
            config("fixture"),
            &bootstrap("fixture", WireAccountState::Blocked, four_rows()),
        );
        assert!(app.accounts[0].blocked);
        assert!(
            app.accounts[0].opening,
            "a blocked account's counts are not trusted"
        );

        app.apply_bootstrap(&bootstrap("fixture", WireAccountState::Ready, four_rows()));
        assert!(!app.accounts[0].blocked);
        assert!(!app.accounts[0].opening);

        app.apply_bootstrap(&bootstrap(
            "fixture",
            WireAccountState::Blocked,
            four_rows(),
        ));
        assert!(
            app.accounts[0].blocked,
            "a runtime that blocks after it served is marked too"
        );
    }

    /// A snapshot whose account failed its last pass before this client
    /// started marks it failed, with the daemon's reason and time, so the
    /// picker says `sync failed` and the sidebar shows the reason, as they do
    /// for a pass this client saw.
    #[test]
    fn a_failed_sync_health_in_the_snapshot_marks_the_account() {
        let _data = mp_core::config::test_env::TestDataDir::new();
        let mut snapshot = bootstrap("fixture", WireAccountState::Ready, four_rows());
        snapshot.snapshot.accounts[0].sync_health = mp_protocol::state::SyncHealth {
            state: mp_protocol::state::SyncHealthState::Failed,
            reason: Some("IMAP login failed: no such user".to_string()),
            at: Some("2026-07-02T09:20:11+00:00".to_string()),
            ..Default::default()
        };
        let app = App::from_bootstrap(config("fixture"), &snapshot);

        let health = &app.accounts[0].sync_health;
        assert!(health.is_failed(), "got {health:?}");
        let at = chrono::DateTime::parse_from_rfc3339("2026-07-02T09:20:11+00:00")
            .expect("RFC 3339")
            .with_timezone(&chrono::Local);
        assert_eq!(
            health.failure_lines(),
            Some((
                format!("\u{26a0} sync failed {}", at.format("%H:%M")),
                "IMAP login failed: no such user".to_string()
            )),
            "the reason and the time are the daemon's"
        );
    }

    /// A later snapshot moves the mark with the daemon's verdict: a failure
    /// already marked keeps its repeat count, a clean pass clears it, and
    /// `unknown` (a restarted daemon) leaves it as it was.
    #[test]
    fn a_later_snapshot_moves_the_sync_mark_with_the_daemon() {
        use mp_core::sync_health::SyncHealth;
        use mp_protocol::state::SyncHealthState;

        let _data = mp_core::config::test_env::TestDataDir::new();
        let mut app = App::from_bootstrap(
            config("fixture"),
            &bootstrap("fixture", WireAccountState::Ready, four_rows()),
        );
        let now = chrono::Local::now();
        app.accounts[0].sync_health = SyncHealth::default()
            .updated(Err("nope"), now)
            .updated(Err("nope"), now);
        let with = |state, reason: Option<&str>| {
            let mut snapshot = bootstrap("fixture", WireAccountState::Ready, four_rows());
            snapshot.snapshot.accounts[0].sync_health = mp_protocol::state::SyncHealth {
                state,
                reason: reason.map(str::to_string),
                at: Some("2026-07-02T09:20:11+00:00".to_string()),
                ..Default::default()
            };
            snapshot
        };

        app.apply_bootstrap(&with(SyncHealthState::Failed, Some("nope")));
        assert!(
            matches!(
                app.accounts[0].sync_health,
                SyncHealth::Failed { consecutive: 2, .. }
            ),
            "a failure already marked keeps its count, got {:?}",
            app.accounts[0].sync_health
        );

        app.apply_bootstrap(&bootstrap("fixture", WireAccountState::Ready, four_rows()));
        assert!(
            app.accounts[0].sync_health.is_failed(),
            "unknown says nothing about the last pass"
        );

        app.apply_bootstrap(&with(SyncHealthState::Ok, None));
        assert!(
            matches!(app.accounts[0].sync_health, SyncHealth::Ok { .. }),
            "a clean pass the client missed clears the mark, got {:?}",
            app.accounts[0].sync_health
        );
    }

    /// The label and the slug are the wire's; the icon and the kind are the
    /// role's. An extra mailbox the config does not name still renders.
    #[test]
    fn a_row_takes_its_label_from_the_wire_and_its_icon_from_the_role() {
        let _data = mp_core::config::test_env::TestDataDir::new();
        let mut rows = four_rows();
        rows[0].label = "Posteingang".to_string();
        rows.push(row("other", "Projekte", "Projekte", 7));
        let app = App::from_bootstrap(
            config("fixture"),
            &bootstrap("fixture", WireAccountState::Ready, rows),
        );

        assert_eq!(app.mailboxes[0].label, "Posteingang");
        assert_eq!(app.mailboxes[0].kind, MailboxKind::Inbox);
        assert_eq!(app.mailboxes[0].icon, "\u{f0687}", "the icon is the role's");
        assert_eq!(app.mailboxes.len(), 5);
        assert_eq!(app.mailboxes[4].kind, MailboxKind::Extra);
        assert_eq!(app.mailboxes[4].id, "Projekte");
        assert_eq!(app.mailbox_counts, vec![5, 2, 41, 128, 7]);
    }

    /// A recount whose `mailbox.list` carries folders a tick discovered adopts
    /// the new hierarchy (#0141): the open mailbox and its cached listing
    /// follow it by slug, a discovered folder takes its server name and its
    /// role's icon from the wire, and a mailbox that went away falls back to
    /// the Inbox.
    #[test]
    fn a_recount_adopts_the_folders_a_tick_discovered() {
        let _data = mp_core::config::test_env::TestDataDir::new();
        let mut rows = four_rows();
        rows.push(row("other", "Spesen", "Spesen", 3));
        let mut app = App::from_bootstrap(
            config("fixture"),
            &bootstrap("fixture", WireAccountState::Ready, rows.clone()),
        );
        app.active_mailbox = 4;
        app.sidebar_index = 4;
        let cached = std::sync::Arc::new(Vec::new());
        app.email_cache[4] = Some(std::sync::Arc::clone(&cached));

        let mut trash = row("trash", "Deleted Items", "Trash", 120);
        trash.server = Some("Deleted Items".to_string());
        trash.policy = FolderPolicy::StatusOnly;
        let mut discovered = four_rows();
        discovered.push(trash);
        discovered.push(rows[4].clone());
        assert!(app.adopt_mailbox_rows(&discovered));
        assert_eq!(app.mailboxes.len(), 6);
        assert_eq!(
            app.mailboxes[app.active_mailbox].id, "Spesen",
            "the open mailbox follows"
        );
        assert_eq!(app.sidebar_index, 5);
        assert!(
            app.email_cache[5].is_some(),
            "and so does its cached listing"
        );
        assert_eq!(
            app.mailboxes[4].server_name.as_deref(),
            Some("Deleted Items")
        );
        assert_eq!(app.mailboxes[4].icon, "\u{f0a7a}");
        assert_eq!(app.accounts[0].mailboxes.len(), 6);
        assert!(
            !app.adopt_mailbox_rows(&discovered),
            "the same rows change nothing"
        );

        discovered.pop();
        assert!(app.adopt_mailbox_rows(&discovered));
        assert_eq!(
            app.active_mailbox, 0,
            "a mailbox that went away falls back to the Inbox"
        );
    }

    /// An account the snapshot names and the configuration does not still gets
    /// a row, built on a default config carrying its name.
    #[test]
    fn an_unconfigured_account_still_gets_a_row() {
        let _data = mp_core::config::test_env::TestDataDir::new();
        let app = App::from_bootstrap(
            config("fixture"),
            &bootstrap("stranger", WireAccountState::Ready, four_rows()),
        );
        assert_eq!(app.accounts.len(), 1);
        assert_eq!(app.accounts[0].account_config.name, "stranger");
        assert_eq!(app.mailbox_counts, vec![5, 2, 41, 128]);
    }

    /// The rule that keeps the running TUI's frames identical: a bootstrap
    /// that lands after the store-backed open of #0003 leaves that account
    /// alone, counts included.
    #[test]
    fn a_bootstrap_does_not_overwrite_an_account_that_already_opened() {
        let _data = mp_core::config::test_env::TestDataDir::new();
        let mut app = App::from_bootstrap(
            config("fixture"),
            &bootstrap("fixture", WireAccountState::Opening, four_rows()),
        );
        // What `BgResult::AccountOpened` does when the store answers.
        app.accounts[0].opening = false;
        app.accounts[0].mailbox_counts = vec![9, 9, 9, 9];
        app.mailbox_counts = vec![9, 9, 9, 9];

        app.apply_bootstrap(&bootstrap(
            "fixture",
            WireAccountState::Opening,
            vec![row("inbox", "inbox", "Inbox", 0)],
        ));

        assert!(!app.accounts[0].opening, "the marker does not come back");
        assert_eq!(app.mailbox_counts, vec![9, 9, 9, 9]);
        assert_eq!(app.mailboxes.len(), 4, "and the sidebar does not shrink");
    }

    /// A snapshot with no mailbox row for an account leaves that account's
    /// sidebar alone: "I have nothing to say about your mailboxes" is not
    /// "you have none".
    #[test]
    fn an_empty_mailbox_section_leaves_the_sidebar_alone() {
        let _data = mp_core::config::test_env::TestDataDir::new();
        let mut app = App::from_bootstrap(
            config("fixture"),
            &bootstrap("fixture", WireAccountState::Opening, four_rows()),
        );
        app.apply_bootstrap(&bootstrap("fixture", WireAccountState::Ready, Vec::new()));
        assert_eq!(app.mailboxes.len(), 4);
        assert_eq!(app.mailbox_counts, vec![5, 2, 41, 128]);
        assert!(!app.accounts[0].opening, "readiness still lands");
    }
}
