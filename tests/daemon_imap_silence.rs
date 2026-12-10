//! An IMAP server that falls silent mid-turn does not wedge the account
//! (PERSO-394): the daemon's sync tick ends with an error naming the
//! silence, and the next one, against a server that answers again, goes
//! through on the same daemon, with no restart.
//!
//! The daemon runs with `MAILYPOPPINS_IMAP_SILENCE_MS` short, so a silent
//! connection costs the test a second and a half rather than two minutes,
//! and every call runs under a wall-clock bound, so a turn that never ends
//! fails the test rather than hanging it.

mod support;

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tempfile::TempDir;

use mp_client::{ClientInfo, ClientKind, Connection, Identity};

use support::fake_imap::{LoginPolicy, RejectingImapServer, Silence};
use support::parity::{socket_path, DaemonFixture};

/// Far past the few silences a turn meets at the short limit.
const NEVER: Duration = Duration::from_secs(60);

/// The pause between two polls of an operation.
const TICK: Duration = Duration::from_millis(50);

/// Far past the moment the daemon drops a connection that went silent,
/// which is within the turn the silence failed.
const HANG_UP: Duration = Duration::from_secs(10);

fn config(port: u16) -> String {
    format!(
        r#"
[[accounts]]
name = "alpha"
default_from = "alpha@example.com"

[accounts.imap]
host = "127.0.0.1"
port = {port}
username = "alpha@example.com"
accept_invalid_certs = true
sync_interval_secs = 0

[accounts.mailboxes.inbox]
server = "INBOX"
"#
    )
}

/// A daemon over a root whose one account syncs with `server`, which takes
/// its password, with the silence limit at `silence_ms`.
fn daemon_on(server: &RejectingImapServer, root: &Path, silence_ms: &str) -> DaemonFixture {
    use mailypoppins::secrets::{EncryptedFileBackend, SecretsBackend};

    std::fs::write(root.join("config.toml"), config(server.port())).unwrap();
    EncryptedFileBackend::open(root.join("secrets.enc"))
        .expect("the sandbox's secrets file opens")
        .set("imap-password-alpha", "hunter2")
        .expect("the sandbox's secrets file takes the password");
    DaemonFixture::start_with(root, None, &[("MAILYPOPPINS_IMAP_SILENCE_MS", silence_ms)])
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a current-thread runtime")
        .block_on(future)
}

/// A handshaken connection to the daemon over `root`.
async fn client(root: &Path) -> Connection {
    let mut conn = Connection::connect(&socket_path(root))
        .await
        .expect("connecting to a live daemon socket succeeds");
    conn.initialize(
        ClientInfo {
            kind: ClientKind::Tui,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
        },
        Identity {
            data_dir: root.to_path_buf(),
            config_dir: root.to_path_buf(),
        },
        &[],
        &[],
    )
    .await
    .expect("a compatible handshake succeeds");
    conn
}

/// One call, which must answer before `deadline`.
async fn call(conn: &mut Connection, method: &str, params: Value, deadline: Instant) -> Value {
    let left = deadline.saturating_duration_since(Instant::now());
    match tokio::time::timeout(left, conn.call(method, params)).await {
        Ok(Ok(value)) => value,
        Ok(Err(e)) => panic!("{method} was refused: {e:?}"),
        Err(_) => panic!("{method} did not answer within {NEVER:?}: the account is wedged"),
    }
}

/// Quick sync ticks of alpha, one after the other, until one settles the
/// way `wanted` accepts: its terminal `operation.status`, and those of the
/// ticks before it, which settled some other way. A tick that never
/// settles by [`NEVER`] is the wedge, and fails the test.
fn quick_ticks_until(root: &Path, wanted: impl Fn(&Value) -> bool) -> (Value, Vec<Value>) {
    let deadline = Instant::now() + NEVER;
    block_on(async {
        let mut conn = client(root).await;
        let mut seen = Vec::new();
        loop {
            let started = call(
                &mut conn,
                "sync.quick",
                json!({"account": "alpha"}),
                deadline,
            )
            .await;
            let id = started["operation_id"]
                .as_str()
                .unwrap_or_else(|| panic!("sync.quick answers with an operation_id: {started}"))
                .to_string();
            let status = loop {
                let status = call(
                    &mut conn,
                    "operation.status",
                    json!({"operation_id": &id}),
                    deadline,
                )
                .await;
                if matches!(
                    status["state"].as_str(),
                    Some("succeeded" | "failed" | "cancelled")
                ) {
                    break status;
                }
                assert!(
                    Instant::now() < deadline,
                    "a quick tick did not settle within {NEVER:?}, the account is wedged: {status}"
                );
                tokio::time::sleep(TICK).await;
            };
            if wanted(&status) {
                return (status, seen);
            }
            seen.push(status);
            assert!(
                Instant::now() < deadline,
                "no quick tick settled as wanted within {NEVER:?}: {seen:?}"
            );
            tokio::time::sleep(TICK).await;
        }
    })
}

#[test]
fn a_sync_against_a_silent_server_fails_and_the_next_one_goes_through() {
    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    server.set_folders(Vec::new());
    server.set_mail(
        "INBOX",
        7,
        vec![(
            1,
            b"Message-ID: <one@example.com>\r\nFrom: ada@example.org\r\nSubject: one\r\n\r\nbody\r\n"
                .to_vec(),
        )],
    );
    server.fall_silent(Some(Silence::Login));
    let tmp = TempDir::new().unwrap();
    let daemon = daemon_on(&server, tmp.path(), "1500");

    let (failed, _) = quick_ticks_until(tmp.path(), |status| status["state"] == json!("failed"));
    assert!(server.silences() > 0, "the server fell silent");
    assert!(
        failed.to_string().contains("went silent"),
        "the tick's error names the silence: {failed}"
    );

    server.fall_silent(None);
    let fetches_before = fetches(&server);
    let (answered, _) =
        quick_ticks_until(tmp.path(), |status| status["state"] == json!("succeeded"));
    assert!(
        fetches(&server) > fetches_before,
        "the tick after the silence fetched from the server: {answered}"
    );
    daemon.stop();
}

/// A server that falls silent halfway through a message's body fails the
/// tick, not only the mailbox's body pass: the connection is dead, so the
/// mail pass ends there and the daemon hangs it up, and the next tick
/// ingests the message over a live connection. One that reused the dead
/// connection would write into it and fail, so no tick may fail between
/// the silence lifting and the ingest, and no byte may reach a silent
/// connection.
#[test]
fn a_body_fetch_that_goes_silent_fails_the_tick_and_the_next_one_ingests() {
    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    server.set_folders(Vec::new());
    server.set_mail(
        "INBOX",
        7,
        vec![(
            1,
            b"Message-ID: <one@example.com>\r\nFrom: ada@example.org\r\nSubject: one\r\n\r\nbody\r\n"
                .to_vec(),
        )],
    );
    server.fall_silent(Some(Silence::Fetch));
    let tmp = TempDir::new().unwrap();
    let daemon = daemon_on(&server, tmp.path(), "1500");

    let (first, _) = quick_ticks_until(tmp.path(), |status| {
        status["result"]["blocked"] != json!(true)
    });
    assert!(
        server.silences() > 0,
        "the server fell silent mid-FETCH: {first}"
    );
    assert_eq!(
        first["state"],
        json!("failed"),
        "a tick whose body FETCH went silent fails: {first}"
    );
    assert!(
        first.to_string().contains("went silent"),
        "the tick's error names the silence: {first}"
    );

    server.fall_silent(None);
    let (answered, before) = quick_ticks_until(tmp.path(), |status| {
        status["state"] == json!("succeeded") && status["result"]["blocked"] != json!(true)
    });
    let failed: Vec<&Value> = before
        .iter()
        .filter(|status| status["state"] != json!("succeeded"))
        .collect();
    assert!(
        failed.is_empty(),
        "no tick after the silence failed before one ingested: {failed:?}"
    );
    assert_silent_connections_hung_up(&server);
    assert_eq!(
        server.written_after_silence(),
        0,
        "the daemon sent nothing over a connection that went silent"
    );
    assert!(
        answered["result"]["outcome"]["saved"] == json!(1),
        "the tick after the silence ingested the message: {answered}"
    );
    daemon.stop();
}

/// Every connection that fell silent is one the daemon hung up, within
/// [`HANG_UP`]: a dead connection it still holds, idle in the pool or
/// anywhere else, stays open and fails this. That says nothing of whether
/// it used the connection again before hanging up; the ticks and the bytes
/// written after the silence tell that. The login count cannot stand in:
/// the failed turn's drafts and notes mirror dials a fresh session of its
/// own after the silence and pools it, and the next tick may borrow that.
fn assert_silent_connections_hung_up(server: &RejectingImapServer) {
    let deadline = Instant::now() + HANG_UP;
    while server.silent_hang_ups() < server.silences() && Instant::now() < deadline {
        std::thread::sleep(TICK);
    }
    assert_eq!(
        server.silent_hang_ups(),
        server.silences(),
        "the daemon hung up every connection that went silent, rather than keeping it"
    );
}

/// The FETCH commands the server has read so far.
fn fetches(server: &RejectingImapServer) -> usize {
    server
        .commands()
        .iter()
        .filter(|command| command.to_ascii_uppercase().contains("FETCH"))
        .count()
}
