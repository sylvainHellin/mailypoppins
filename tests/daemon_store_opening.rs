//! A store that takes long to open holds up its own account and nothing else
//! (PERSO-109).
//!
//! `Store::open` runs `PRAGMA integrity_check` on the first open of a file in
//! a process, which took 12 to 16 s on a 1.6 GB store. The daemon used to run
//! one such open per account on its main thread, to seed each account's
//! mailbox hierarchy, before it served anything, so every `mp` command, the
//! TUI and the desktop app waited that long after each start. What this file
//! pins:
//!
//! - the daemon answers `daemon.status`, `diagnostic.health` and the handshake
//!   while an account's store open is held, reporting that account `opening`
//!   and the other one `ready`;
//! - a store method on the held account is refused with `-32006`
//!   `account_not_ready` and `state: "opening"` instead of opening the store a
//!   second time (a second open would run a second integrity check, and here
//!   would block on the same hold until the call timed out);
//! - once the open is released the account turns `ready` and its hierarchy is
//!   the store's, a listed folder the configuration does not name included,
//!   announced to a bootstrapped client before the `ready` event.
//!
//! The slow open is the daemon's `MAILYPOPPINS_DAEMON_FAKE_OPEN_HOLD` hook
//! (`mailypoppins::store::FAKE_OPEN_HOLD_ENV`): the first open of an account's
//! store waits before its integrity check for as long as `<dir>/<account>.hold`
//! exists, after writing `<dir>/<account>.held`.

use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tempfile::TempDir;

use mailypoppins::catalogue::listing::{self, ListedFolder};
use mailypoppins::ingest::{ingest_message, IngestInput};
use mailypoppins::parse::FetchedEmail;
use mailypoppins::store::{BlobStore, Store, FAKE_OPEN_HOLD_ENV};

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::ErrorCode;

const MP: &str = env!("CARGO_BIN_EXE_mp");

/// Upper bound on any single wait. Shorter than the hook's own 30 s limit, so
/// a daemon whose answer waits on the held open fails here rather than
/// passing once the hook gives up.
const DEADLINE: Duration = Duration::from_secs(20);

/// Poll interval for every bounded wait.
const TICK: Duration = Duration::from_millis(25);

/// The account whose store opens at once.
const SMALL: &str = "small";

/// The account whose store open the test holds.
const LARGE: &str = "large";

/// The folder `large`'s server listed and its configuration does not name.
const LISTED: &str = "Projects";

struct Sandbox {
    root: TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let root = TempDir::new().expect("tempdir");
        for sub in ["home", "config", "data", "hold"] {
            fs::create_dir_all(root.path().join(sub)).expect("sandbox subdir");
        }
        let sandbox = Self { root };
        sandbox.write_config(&both_accounts("large@example.com"));
        for account in [SMALL, LARGE] {
            sandbox.ingest(account);
        }
        let store = Store::open(sandbox.account_dir(LARGE).join("store.sqlite3")).expect("store");
        listing::replace(
            &store,
            LARGE,
            &[
                ListedFolder::named("INBOX").with_attributes(&["\\Inbox"]),
                ListedFolder::named(LISTED),
                ListedFolder::named("Junk").with_attributes(&["\\Junk"]),
            ],
        )
        .expect("record the listing");
        sandbox
    }

    fn ingest(&self, account: &str) {
        let dir = self.account_dir(account);
        fs::create_dir_all(&dir).expect("account dir");
        let store = Store::open(dir.join("store.sqlite3")).expect("store");
        let email = FetchedEmail {
            from: "someone@example.com".to_string(),
            to: format!("{account}@example.com"),
            cc: None,
            reply_to: None,
            bcc: None,
            subject: format!("Hello {account}"),
            date: "Fri, 1 May 2026 05:00:00 +0000".to_string(),
            body_text: "body\n".to_string(),
            html_body: None,
            has_attachments: false,
            server_has_attachments: None,
            message_id: Some(format!("<{account}@example.com>")),
            attachments: Vec::new(),
            flags: Default::default(),
            calendar_ics: None,
            event: None,
        };
        ingest_message(
            &store,
            &BlobStore::new(dir.join("blobs")),
            &IngestInput {
                account,
                mailbox: "inbox",
                uid: 1,
                email: &email,
                raw: None,
            },
        )
        .expect("ingest");
    }

    fn config_dir(&self) -> PathBuf {
        self.root.path().join("config")
    }

    fn write_config(&self, text: &str) {
        fs::write(self.config_dir().join("config.toml"), text).expect("write config.toml");
    }

    fn data_dir(&self) -> PathBuf {
        self.root.path().join("data")
    }

    fn hold_dir(&self) -> PathBuf {
        self.root.path().join("hold")
    }

    fn account_dir(&self, account: &str) -> PathBuf {
        self.data_dir().join("accounts").join(account)
    }

    fn socket(&self) -> PathBuf {
        self.data_dir().join("runtime").join("daemon.sock")
    }

    fn identity(&self) -> Identity {
        Identity {
            data_dir: self.data_dir(),
            config_dir: self.config_dir(),
        }
    }

    /// Spawn `mp daemon run` with the open hold armed, killed on drop. It
    /// does not wait for the daemon: when it answers is what is under test.
    fn spawn_daemon(&self) -> Proc {
        let child = Command::new(MP)
            .args(["daemon", "run"])
            .env("HOME", self.root.path().join("home"))
            .env("MAILYPOPPINS_DATA_DIR", self.data_dir())
            .env("MAILYPOPPINS_CONFIG_DIR", self.config_dir())
            .env("MAILYPOPPINS_DAEMON_AUTOSTART", "0")
            .env(FAKE_OPEN_HOLD_ENV, self.hold_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mp daemon run");
        Proc(Some(child))
    }
}

/// `config.toml` with `small` alone.
fn small_account() -> String {
    small_sending_as("small@example.com")
}

/// `config.toml` with `small` alone, sending as `from`.
fn small_sending_as(from: &str) -> String {
    format!(
        r#"
[[accounts]]
name = "{SMALL}"
default_from = "{from}"
"#
    )
}

/// `config.toml` with `small` and `large`, `large` sending as
/// `large_from`.
fn both_accounts(large_from: &str) -> String {
    both_sending_as("small@example.com", large_from)
}

/// `config.toml` with `small` sending as `small_from` and `large` as
/// `large_from`.
fn both_sending_as(small_from: &str, large_from: &str) -> String {
    format!(
        r#"{}
[[accounts]]
name = "{LARGE}"
default_from = "{large_from}"

[accounts.imap]
host = "127.0.0.1"
port = 9
username = "large@example.com"
sync_interval_secs = 0
"#,
        small_sending_as(small_from)
    )
}

/// A spawned `mp daemon run`, killed and reaped on drop.
struct Proc(Option<Child>);

impl Drop for Proc {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

async fn within<T>(label: &str, fut: impl Future<Output = T>) -> T {
    match tokio::time::timeout(DEADLINE, fut).await {
        Ok(value) => value,
        Err(_) => panic!("{label} did not finish within {DEADLINE:?}"),
    }
}

/// One `daemon.status` round trip on a fresh connection, `None` when nothing
/// answered within `budget`.
async fn status(socket: &Path, budget: Duration) -> Option<Value> {
    let mut conn = tokio::time::timeout(budget, Connection::connect(socket))
        .await
        .ok()?
        .ok()?;
    tokio::time::timeout(budget, conn.call("daemon.status", json!({})))
        .await
        .ok()?
        .ok()
}

/// Poll `daemon.status` until `accept` takes the answer, failing with `what`
/// after [`DEADLINE`].
async fn status_until(socket: &Path, what: &str, accept: impl Fn(&Value) -> bool) -> Value {
    let start = Instant::now();
    let mut last = None;
    while start.elapsed() < DEADLINE {
        if let Some(answer) = status(socket, TICK.max(Duration::from_millis(500))).await {
            if accept(&answer) {
                return answer;
            }
            last = Some(answer);
        }
        tokio::time::sleep(TICK).await;
    }
    panic!("{what} within {DEADLINE:?}; the last daemon.status was {last:?}");
}

/// The state `daemon.status` (or a health report's `runtime`) gives `name`.
fn state_of<'a>(accounts: &'a Value, name: &str, key: &str) -> Option<&'a str> {
    accounts
        .as_array()?
        .iter()
        .find(|a| a["name"] == name)?
        .get(key)?
        .as_str()
}

async fn connected(sandbox: &Sandbox) -> Connection {
    let mut conn = within("connect", Connection::connect(&sandbox.socket()))
        .await
        .expect("connect");
    within(
        "initialize",
        conn.initialize(
            ClientInfo {
                kind: ClientKind::Cli,
                app_version: env!("CARGO_PKG_VERSION").to_string(),
            },
            sandbox.identity(),
            &[],
            &[],
        ),
    )
    .await
    .expect("the handshake is answered while a store is still opening");
    conn
}

async fn call(conn: &mut Connection, method: &str, params: Value) -> Result<Value, ClientError> {
    within(method, conn.call(method, params)).await
}

/// The rows of `account` in a bootstrap snapshot.
fn snapshot_rows<'a>(bootstrap: &'a Value, account: &str) -> &'a Vec<Value> {
    bootstrap["snapshot"]["mailboxes"][account]
        .as_array()
        .unwrap_or_else(|| panic!("the snapshot carries {account}'s mailboxes: {bootstrap}"))
}

fn lists(rows: &[Value], server: &str) -> bool {
    rows.iter().any(|row| row["server"] == server)
}

#[tokio::test]
async fn a_held_store_open_holds_up_its_account_and_nothing_else() {
    let sandbox = Sandbox::new();
    let gate = sandbox.hold_dir().join(format!("{LARGE}.hold"));
    fs::write(&gate, b"").expect("arm the hold");
    let _daemon = sandbox.spawn_daemon();
    let socket = sandbox.socket();

    // The daemon answers while the large store's open is held, and the small
    // account comes up beside it.
    let answer = status_until(
        &socket,
        "daemon.status answered with small ready",
        |answer| state_of(&answer["accounts"], SMALL, "state") == Some("ready"),
    )
    .await;
    assert_eq!(
        state_of(&answer["accounts"], LARGE, "state"),
        Some("opening"),
        "the held account is opening: {answer}"
    );
    assert!(
        sandbox.hold_dir().join(format!("{LARGE}.held")).exists(),
        "the large store's open reached the hold"
    );

    let mut conn = connected(&sandbox).await;
    let health = call(&mut conn, "diagnostic.health", json!({}))
        .await
        .expect("diagnostic.health answers while a store is opening");
    assert_eq!(
        state_of(&health["accounts"], LARGE, "runtime"),
        Some("opening"),
        "{health}"
    );
    assert_eq!(
        state_of(&health["accounts"], SMALL, "runtime"),
        Some("ready"),
        "{health}"
    );

    // The held account's hierarchy is its configuration's until its store is
    // open: the listed folder is not in it yet.
    let bootstrap = call(&mut conn, "state.bootstrap", json!({}))
        .await
        .expect("state.bootstrap answers while a store is opening");
    assert!(
        !lists(snapshot_rows(&bootstrap, LARGE), LISTED),
        "a hierarchy read from the store the daemon has not opened: {bootstrap}"
    );

    // A store method on the held account is refused, and the small account is
    // served.
    let mut other = connected(&sandbox).await;
    let refused = call(&mut other, "mailbox.list", json!({"account": LARGE})).await;
    let Err(ClientError::Rpc(error)) = refused else {
        panic!("mailbox.list on the opening account must be refused, got {refused:?}");
    };
    assert_eq!(error.code, ErrorCode::AccountNotReady.code(), "{error:?}");
    let data = error.data.clone().expect("the refusal carries data");
    assert_eq!(data["account"], LARGE, "{error:?}");
    assert_eq!(data["state"], "opening", "{error:?}");
    let listed = call(&mut other, "account.list", json!({}))
        .await
        .expect("account.list");
    assert_eq!(
        state_of(&listed["accounts"], LARGE, "state"),
        Some("opening"),
        "account.list and the refusal agree: {listed}"
    );
    call(&mut other, "mailbox.list", json!({"account": SMALL}))
        .await
        .expect("the small account is served while the large one opens");

    // Release the open: the account turns ready with the store's hierarchy,
    // and the bootstrapped client hears of the listed folder first.
    fs::remove_file(&gate).expect("release the hold");
    let mut announced = Vec::new();
    loop {
        let notification = within("the ready event", conn.next_notification())
            .await
            .expect("the daemon keeps the connection open");
        let params = &notification.params;
        if params["kind"] == "account.state_changed" && params["payload"]["account"] == LARGE {
            assert_eq!(params["payload"]["state"], "ready", "{params}");
            break;
        }
        // A count change travels as an invalidation of the mailbox resource.
        if let Some(resource) = params["payload"]["resource"].as_str() {
            announced.push(resource.to_string());
        }
    }

    let mailboxes = call(&mut other, "mailbox.list", json!({"account": LARGE}))
        .await
        .expect("mailbox.list answers once the store is open");
    let rows = mailboxes["mailboxes"].as_array().expect("mailbox rows");
    let projects = rows
        .iter()
        .find(|row| row["server"] == LISTED)
        .unwrap_or_else(|| panic!("the listed folder is a mailbox: {mailboxes}"));
    assert!(rows.iter().any(|row| row["role"] == "inbox"), "{mailboxes}");
    let resource = format!(
        "mailbox:{LARGE}/{}",
        projects["slug"].as_str().expect("a slug")
    );
    assert!(
        announced.contains(&resource),
        "the reseed announced {resource} before the ready event, got {announced:?}"
    );

    let fresh = call(&mut other, "state.bootstrap", json!({}))
        .await
        .expect("state.bootstrap");
    assert!(lists(snapshot_rows(&fresh, LARGE), LISTED), "{fresh}");
    let answer = status(&socket, DEADLINE).await.expect("daemon.status");
    assert_eq!(
        state_of(&answer["accounts"], LARGE, "state"),
        Some("ready"),
        "{answer}"
    );
}

/// A daemon serving [`Sandbox`] with `large`'s store open held, once it
/// reports `small` ready and `large` opening. The hold is released by
/// removing the returned gate.
async fn held() -> (Sandbox, Proc, PathBuf) {
    let sandbox = Sandbox::new();
    let (daemon, gate) = held_in(&sandbox).await;
    (sandbox, daemon, gate)
}

/// [`held`] on a sandbox a daemon already served.
async fn held_in(sandbox: &Sandbox) -> (Proc, PathBuf) {
    let gate = sandbox.hold_dir().join(format!("{LARGE}.hold"));
    fs::write(&gate, b"").expect("arm the hold");
    let daemon = sandbox.spawn_daemon();
    let answer = status_until(
        &sandbox.socket(),
        "daemon.status answered with small ready",
        |answer| state_of(&answer["accounts"], SMALL, "state") == Some("ready"),
    )
    .await;
    assert_eq!(
        state_of(&answer["accounts"], LARGE, "state"),
        Some("opening"),
        "{answer}"
    );
    (daemon, gate)
}

/// Assert `answer` is the `-32006` `opening` refusal of `large`.
fn assert_opening(method: &str, answer: Result<Value, ClientError>) {
    let Err(ClientError::Rpc(error)) = answer else {
        panic!("{method} on the opening account must be refused, got {answer:?}");
    };
    assert_eq!(
        error.code,
        ErrorCode::AccountNotReady.code(),
        "{method}: {error:?}"
    );
    let data = error.data.clone().expect("the refusal carries data");
    assert_eq!(data["account"], LARGE, "{method}: {error:?}");
    assert_eq!(data["state"], "opening", "{method}: {error:?}");
}

/// Wait for `large`'s `account.state_changed` to `ready` on `conn`.
async fn until_ready(conn: &mut Connection) {
    loop {
        let notification = within("the ready event", conn.next_notification())
            .await
            .expect("the daemon keeps the connection open");
        let params = &notification.params;
        if params["kind"] == "account.state_changed" && params["payload"]["account"] == LARGE {
            assert_eq!(params["payload"]["state"], "ready", "{params}");
            return;
        }
    }
}

/// `hook.list` and `contact.rebuild` refuse an account still opening its
/// store, as every other store method does, rather than opening the store a
/// second time on the request path (PERSO-109); the CLI waits on that
/// refusal. Once the account is ready both are served.
#[tokio::test]
async fn hook_list_and_contact_rebuild_refuse_an_opening_account() {
    let (sandbox, _daemon, gate) = held().await;
    let mut conn = connected(&sandbox).await;
    for method in ["hook.list", "contact.rebuild"] {
        let answer = call(&mut conn, method, json!({"account": LARGE})).await;
        assert_opening(method, answer);
    }
    call(&mut conn, "hook.list", json!({"account": SMALL}))
        .await
        .expect("the small account's hooks are listed while the large one opens");

    let mut events = connected(&sandbox).await;
    call(&mut events, "state.bootstrap", json!({}))
        .await
        .expect("state.bootstrap");
    fs::remove_file(&gate).expect("release the hold");
    until_ready(&mut events).await;
    call(&mut conn, "hook.list", json!({"account": LARGE}))
        .await
        .expect("hook.list answers once the store is open");
}

/// `daemon.status` reports an account `opening` until its start has committed
/// the account's state, so a client that waited for no account to be opening
/// is never refused with `-32006` (PERSO-109). The start is held after its
/// runtime is filed and before it commits, the window in which the status
/// used to read the filed runtime as `ready` while the store methods still
/// refused the account.
#[tokio::test]
async fn daemon_status_reports_opening_until_the_start_commits() {
    let sandbox = Sandbox::new();
    let gate = sandbox.hold_dir().join(format!("{LARGE}.commit.hold"));
    fs::write(&gate, b"").expect("arm the commit hold");
    let _daemon = sandbox.spawn_daemon();
    let held = sandbox.hold_dir().join(format!("{LARGE}.commit.held"));
    let start = Instant::now();
    while !held.exists() {
        assert!(
            start.elapsed() < DEADLINE,
            "the large account's start never reached the commit hold"
        );
        tokio::time::sleep(TICK).await;
    }

    let answer = status(&sandbox.socket(), DEADLINE)
        .await
        .expect("daemon.status");
    assert_eq!(
        state_of(&answer["accounts"], LARGE, "state"),
        Some("opening"),
        "an account whose start has not committed is opening: {answer}"
    );
    let mut conn = connected(&sandbox).await;
    let answer = call(&mut conn, "mailbox.list", json!({"account": LARGE})).await;
    assert_opening("mailbox.list", answer);

    let mut events = connected(&sandbox).await;
    call(&mut events, "state.bootstrap", json!({}))
        .await
        .expect("state.bootstrap");
    fs::remove_file(&gate).expect("release the commit hold");
    until_ready(&mut events).await;
    let answer = status(&sandbox.socket(), DEADLINE)
        .await
        .expect("daemon.status");
    assert_eq!(
        state_of(&answer["accounts"], LARGE, "state"),
        Some("ready"),
        "{answer}"
    );
    call(&mut conn, "mailbox.list", json!({"account": LARGE}))
        .await
        .expect("mailbox.list answers once the start committed");
}

/// Blocking a sender while an account is still opening its store answers at
/// once, names that account in `skipped` with the reason, and moves the
/// sender's mail already in its Inbox to Junk as soon as the store is open:
/// the blocked-senders runner only judges mail that arrives later, so the
/// block's own move is owed to that account (PERSO-109).
#[tokio::test]
async fn blocking_a_sender_while_an_account_opens_moves_its_inbox_mail_once_ready() {
    let (sandbox, _daemon, gate) = held().await;
    let mut conn = connected(&sandbox).await;
    let blocked = call(
        &mut conn,
        "sender.block",
        json!({"address": "someone@example.com"}),
    )
    .await
    .expect("sender.block answers while an account opens");
    assert_eq!(blocked["added"], true, "{blocked}");
    let skipped = blocked["skipped"].as_array().expect("skipped");
    let reason = skipped
        .iter()
        .find(|row| row["account"] == LARGE)
        .and_then(|row| row["reason"].as_str())
        .unwrap_or_else(|| panic!("the opening account is named in skipped: {blocked}"));
    assert!(reason.contains("opening"), "{reason}");
    assert!(reason.contains("once it is ready"), "{reason}");

    let mut events = connected(&sandbox).await;
    call(&mut events, "state.bootstrap", json!({}))
        .await
        .expect("state.bootstrap");
    fs::remove_file(&gate).expect("release the hold");
    until_ready(&mut events).await;

    let store_path = sandbox.account_dir(LARGE).join("store.sqlite3");
    let start = Instant::now();
    loop {
        let mailbox: String = Store::open(&store_path)
            .expect("store")
            .conn()
            .query_row(
                "SELECT mailbox FROM messages WHERE message_id = ?1",
                [format!("<{LARGE}@example.com>")],
                |row| row.get(0),
            )
            .expect("the large account's message");
        if mailbox == "Junk" {
            break;
        }
        assert!(
            start.elapsed() < DEADLINE,
            "the blocked sender's Inbox mail stayed in {mailbox} after the account opened"
        );
        tokio::time::sleep(TICK).await;
    }
}

/// The Inbox move a block owed an opening account announces each row it took
/// out of the Inbox, by the uid the row had there, and the Junk listing they
/// joined, as a block on an open account does, so a client holding either
/// listing drops or reads the rows without a reload; the start publishes both
/// before the account's ready event (PERSO-109, PERSO-286).
#[tokio::test]
async fn the_owed_move_announces_the_rows_it_took_out_of_the_inbox() {
    let (sandbox, _daemon, gate) = held().await;
    let mut conn = connected(&sandbox).await;
    block_while_opening(&mut conn).await;

    let mut events = connected(&sandbox).await;
    call(&mut events, "state.bootstrap", json!({}))
        .await
        .expect("state.bootstrap");
    fs::remove_file(&gate).expect("release the hold");
    let mut heard = Vec::new();
    loop {
        let notification = within("the ready event", events.next_notification())
            .await
            .expect("the daemon keeps the connection open");
        let params = &notification.params;
        let payload = &params["payload"];
        let resource = payload["resource"].as_str().unwrap_or_default();
        match params["kind"].as_str().unwrap_or_default() {
            "account.state_changed" if payload["account"] == LARGE => {
                assert_eq!(payload["state"], "ready", "{params}");
                break;
            }
            "state.remove" if resource.starts_with("message:") => {
                heard.push(format!("remove {resource}"));
            }
            "state.invalidate" if payload["scope"]["query"] == "list" => {
                heard.push(format!("invalidate {resource}"));
            }
            _ => {}
        }
    }
    assert_eq!(large_mailbox(&sandbox), "Junk", "the owed move ran");
    assert_eq!(
        heard,
        [
            format!("remove message:{LARGE}/inbox/1"),
            format!("invalidate mailbox:{LARGE}/Junk"),
        ],
        "the owed move announced its row and the Junk listing before the ready event"
    );
}

/// The mailbox `large`'s message sits in, read from its store.
fn large_mailbox(sandbox: &Sandbox) -> String {
    Store::open(sandbox.account_dir(LARGE).join("store.sqlite3"))
        .expect("store")
        .conn()
        .query_row(
            "SELECT mailbox FROM messages WHERE message_id = ?1",
            [format!("<{LARGE}@example.com>")],
            |row| row.get(0),
        )
        .expect("the large account's message")
}

/// Block `someone@example.com`, the sender of `large`'s message, while
/// `large` is opening, and check the answer owes it the move.
async fn block_while_opening(conn: &mut Connection) {
    let blocked = call(
        conn,
        "sender.block",
        json!({"address": "someone@example.com"}),
    )
    .await
    .expect("sender.block answers while an account opens");
    assert!(
        blocked["skipped"]
            .as_array()
            .expect("skipped")
            .iter()
            .any(|row| row["account"] == LARGE),
        "the opening account is owed the move: {blocked}"
    );
}

/// The Inbox move a block owed an account still opening its store survives a
/// daemon that stops before the account turned ready: the next start moves
/// the mail, which the runner's scan never would, since it judges only mail
/// that arrives later (PERSO-109).
#[tokio::test]
async fn a_block_owed_to_an_opening_account_survives_a_daemon_restart() {
    let (sandbox, daemon, gate) = held().await;
    let mut conn = connected(&sandbox).await;
    block_while_opening(&mut conn).await;
    drop(conn);
    drop(daemon);
    fs::remove_file(&gate).expect("release the hold");
    assert_eq!(large_mailbox(&sandbox), "inbox", "nothing moved yet");

    // The next daemon holds the open too, so the test hears its ready event,
    // which the start publishes once the owed move ran.
    let (_daemon, gate) = held_in(&sandbox).await;
    let mut events = connected(&sandbox).await;
    call(&mut events, "state.bootstrap", json!({}))
        .await
        .expect("state.bootstrap");
    fs::remove_file(&gate).expect("release the hold");
    until_ready(&mut events).await;
    assert_eq!(
        large_mailbox(&sandbox),
        "Junk",
        "the next start moved the mail the block owed the account"
    );
}

/// The Inbox move a block owed an account that a later configuration no
/// longer names is dropped when the next daemon reads the owed moves, rather
/// than kept in the file for an account that will never start again
/// (PERSO-109).
#[tokio::test]
async fn a_move_owed_to_an_account_no_longer_configured_is_dropped() {
    let (sandbox, daemon, gate) = held().await;
    let mut conn = connected(&sandbox).await;
    block_while_opening(&mut conn).await;
    drop(conn);
    drop(daemon);
    fs::remove_file(&gate).expect("release the hold");
    let owed_file = sandbox
        .data_dir()
        .join(mailypoppins::daemon::senders::OWED_FILE);
    let owed = || fs::read_to_string(&owed_file).expect("the owed moves");
    assert!(owed().contains(LARGE), "the block owed {LARGE}: {}", owed());

    let config = sandbox.config_dir().join("config.toml");
    let only_small =
        format!("[[accounts]]\nname = \"{SMALL}\"\ndefault_from = \"small@example.com\"\n");
    fs::write(&config, only_small).expect("remove large from config.toml");
    let _daemon = sandbox.spawn_daemon();
    status_until(
        &sandbox.socket(),
        "daemon.status answered with small ready",
        |answer| state_of(&answer["accounts"], SMALL, "state") == Some("ready"),
    )
    .await;
    assert!(
        !owed().contains(LARGE),
        "the move owed to {LARGE}, which is no longer configured, is dropped: {}",
        owed()
    );
    assert_eq!(large_mailbox(&sandbox), "inbox", "nothing moved");
}

/// A sender unblocked while the move its block owed an opening account is
/// still pending keeps its mail in the Inbox once the account is ready
/// (PERSO-109).
#[tokio::test]
async fn an_unblock_while_the_account_opens_cancels_the_owed_move() {
    let (sandbox, _daemon, gate) = held().await;
    let mut conn = connected(&sandbox).await;
    block_while_opening(&mut conn).await;
    call(
        &mut conn,
        "sender.unblock",
        json!({"address": "someone@example.com"}),
    )
    .await
    .expect("sender.unblock answers while an account opens");

    let mut events = connected(&sandbox).await;
    call(&mut events, "state.bootstrap", json!({}))
        .await
        .expect("state.bootstrap");
    fs::remove_file(&gate).expect("release the hold");
    until_ready(&mut events).await;
    assert_eq!(
        large_mailbox(&sandbox),
        "inbox",
        "the mail of a sender unblocked meanwhile stays in the Inbox"
    );
}

/// `mp calendar list`, `view` and `reminders` read every account at once, and
/// the daemon leaves an account still opening its store out of such a read;
/// the CLI waits for it, saying so once, rather than printing a calendar
/// without it (PERSO-109).
#[tokio::test]
async fn mp_calendar_waits_for_an_opening_account() {
    let (sandbox, _daemon, gate) = held().await;
    let spawn = |args: &[&str]| {
        Command::new(MP)
            .args(args)
            .env("HOME", sandbox.root.path().join("home"))
            .env("MAILYPOPPINS_DATA_DIR", sandbox.data_dir())
            .env("MAILYPOPPINS_CONFIG_DIR", sandbox.config_dir())
            .env("MAILYPOPPINS_DAEMON_AUTOSTART", "0")
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn mp calendar")
    };
    let mut children: Vec<(&str, std::process::Child)> = ["list", "view", "reminders"]
        .into_iter()
        .map(|sub| (sub, spawn(&["calendar", sub])))
        .collect();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    for (name, child) in &mut children {
        let exited = child.try_wait().expect("poll the child");
        assert!(
            exited.is_none(),
            "mp calendar {name} answered while {LARGE} was still opening: {exited:?}"
        );
    }
    fs::remove_file(&gate).expect("release the hold");
    for (name, child) in children {
        let output = child.wait_with_output().expect("mp calendar");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "mp calendar {name} failed: {stderr} {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            stderr.contains(&format!("{LARGE} is still opening its store, waiting")),
            "mp calendar {name} says what it waits for: {stderr}"
        );
    }
}

/// Wait until `path` exists, failing with `what` after [`DEADLINE`].
async fn until_exists(path: &Path, what: &str) {
    let start = Instant::now();
    while !path.exists() {
        assert!(start.elapsed() < DEADLINE, "{what} within {DEADLINE:?}");
        tokio::time::sleep(TICK).await;
    }
}

/// Run `config.reload` on a connection of its own, so the test can ask the
/// daemon what it answers while the reload is starting `large`.
async fn reload_in_background(sandbox: &Sandbox) -> tokio::task::JoinHandle<Value> {
    let mut driver = connected(sandbox).await;
    tokio::spawn(async move {
        call(&mut driver, "config.reload", json!({}))
            .await
            .expect("config.reload")
    })
}

/// What a reload's start of `large` must answer while it is held, as the
/// daemon's own start does: `account.list` and `daemon.status` report the
/// account `opening`, and a store method is refused with `-32006` instead of
/// opening the store on the request path.
async fn assert_reload_start_is_opening(sandbox: &Sandbox, window: &str) {
    let mut conn = connected(sandbox).await;
    let listed = call(&mut conn, "account.list", json!({}))
        .await
        .expect("account.list");
    assert_eq!(
        state_of(&listed["accounts"], LARGE, "state"),
        Some("opening"),
        "account.list {window}: {listed}"
    );
    let answer = status(&sandbox.socket(), DEADLINE)
        .await
        .expect("daemon.status");
    assert_eq!(
        state_of(&answer["accounts"], LARGE, "state"),
        Some("opening"),
        "daemon.status {window}: {answer}"
    );
    let answer = call(&mut conn, "mailbox.list", json!({"account": LARGE})).await;
    assert_opening("mailbox.list", answer);
}

/// A reload that adds an account whose store exists starts it as the
/// daemon's start does: until the account's runtime has opened the store, a
/// store method is refused with `-32006` `opening` and the account reads
/// `opening`, rather than the request opening the store itself and running
/// a second integrity check of the file, or rebuilding it, beside the
/// runtime's open (PERSO-109).
#[tokio::test]
async fn a_reload_that_adds_an_account_refuses_its_store_until_it_is_open() {
    let sandbox = Sandbox::new();
    sandbox.write_config(&small_account());
    let _daemon = sandbox.spawn_daemon();
    status_until(
        &sandbox.socket(),
        "daemon.status answered with small ready",
        |answer| state_of(&answer["accounts"], SMALL, "state") == Some("ready"),
    )
    .await;

    let gate = sandbox.hold_dir().join(format!("{LARGE}.hold"));
    fs::write(&gate, b"").expect("arm the hold");
    sandbox.write_config(&both_accounts("large@example.com"));
    let reload = reload_in_background(&sandbox).await;
    until_exists(
        &sandbox.hold_dir().join(format!("{LARGE}.held")),
        "the reload's start of large reached the open hold",
    )
    .await;
    assert_reload_start_is_opening(&sandbox, "while the reload opens the store").await;

    fs::remove_file(&gate).expect("release the hold");
    let result = within("config.reload", reload)
        .await
        .expect("the reload task");
    assert_eq!(result["added"], json!([LARGE]), "{result}");
    let mut conn = connected(&sandbox).await;
    call(&mut conn, "mailbox.list", json!({"account": LARGE}))
        .await
        .expect("mailbox.list answers once the reload opened the store");
}

/// A reload that changes an account restarts it as the daemon's start does:
/// until the new start has committed the account's state, `daemon.status`
/// reports it `opening` and a store method is refused with `-32006`, so a
/// client that waited for no account to be opening finds the account served
/// with its seed whole (PERSO-109). The start is held after its runtime is
/// filed and before it commits.
#[tokio::test]
async fn a_reload_that_changes_an_account_refuses_its_store_until_the_start_commits() {
    let sandbox = Sandbox::new();
    let _daemon = sandbox.spawn_daemon();
    status_until(
        &sandbox.socket(),
        "daemon.status answered with both accounts ready",
        |answer| {
            [SMALL, LARGE]
                .iter()
                .all(|name| state_of(&answer["accounts"], name, "state") == Some("ready"))
        },
    )
    .await;

    let gate = sandbox.hold_dir().join(format!("{LARGE}.commit.hold"));
    fs::write(&gate, b"").expect("arm the commit hold");
    sandbox.write_config(&both_accounts("large-renamed@example.com"));
    let reload = reload_in_background(&sandbox).await;
    until_exists(
        &sandbox.hold_dir().join(format!("{LARGE}.commit.held")),
        "the reload's start of large reached the commit hold",
    )
    .await;
    assert_reload_start_is_opening(&sandbox, "while the reload's start has not committed").await;

    fs::remove_file(&gate).expect("release the commit hold");
    let result = within("config.reload", reload)
        .await
        .expect("the reload task");
    assert_eq!(result["updated"], json!([LARGE]), "{result}");
    let mut conn = connected(&sandbox).await;
    call(&mut conn, "mailbox.list", json!({"account": LARGE}))
        .await
        .expect("mailbox.list answers once the reload's start committed");
}

/// A reload that changes two accounts refuses each only for its own restart:
/// while the first one's start is held, the second is still served by its
/// old runtime and reads `ready`, as before the reload marked anything,
/// rather than waiting refused behind the first one's retirement and start.
/// The swap restarts its changed accounts in name order, `large` before
/// `small`.
#[tokio::test]
async fn a_reload_that_changes_two_accounts_serves_the_second_while_the_first_restarts() {
    let sandbox = Sandbox::new();
    let _daemon = sandbox.spawn_daemon();
    status_until(
        &sandbox.socket(),
        "daemon.status answered with both accounts ready",
        |answer| {
            [SMALL, LARGE]
                .iter()
                .all(|name| state_of(&answer["accounts"], name, "state") == Some("ready"))
        },
    )
    .await;

    let gate = sandbox.hold_dir().join(format!("{LARGE}.commit.hold"));
    fs::write(&gate, b"").expect("arm the commit hold");
    sandbox.write_config(&both_sending_as(
        "small-renamed@example.com",
        "large-renamed@example.com",
    ));
    let reload = reload_in_background(&sandbox).await;
    until_exists(
        &sandbox.hold_dir().join(format!("{LARGE}.commit.held")),
        "the reload's start of large reached the commit hold",
    )
    .await;

    let mut conn = connected(&sandbox).await;
    let listed = call(&mut conn, "account.list", json!({}))
        .await
        .expect("account.list");
    assert_eq!(
        state_of(&listed["accounts"], SMALL, "state"),
        Some("ready"),
        "account.list while large restarts: {listed}"
    );
    let answer = status(&sandbox.socket(), DEADLINE)
        .await
        .expect("daemon.status");
    assert_eq!(
        state_of(&answer["accounts"], SMALL, "state"),
        Some("ready"),
        "daemon.status while large restarts: {answer}"
    );
    call(&mut conn, "mailbox.list", json!({"account": SMALL}))
        .await
        .expect("mailbox.list on small answers while large restarts");

    fs::remove_file(&gate).expect("release the commit hold");
    let result = within("config.reload", reload)
        .await
        .expect("the reload task");
    assert_eq!(result["updated"], json!([LARGE, SMALL]), "{result}");
}
