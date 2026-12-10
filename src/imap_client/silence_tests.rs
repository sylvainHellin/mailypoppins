//! A server that falls silent mid-conversation ends the command waiting on
//! it with an error naming the command, and the connection is not lent out
//! again (PERSO-394), against the real-TCP fake of
//! `tests/support/fake_imap.rs`.

use std::time::Duration;

use super::fake_imap::{LoginPolicy, RejectingImapServer, Silence};
use crate::config::ImapConfig;
use crate::outbox::SentMailbox;

/// Long past [`super::silence::SILENCE_LIMIT`]: a command still waiting then
/// never ends.
const NEVER: Duration = Duration::from_secs(600);

/// A server that takes the login and holds `INBOX` with one message, `one`.
pub(crate) fn server() -> RejectingImapServer {
    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    server.set_folders(Vec::new());
    server.set_mail(
        "INBOX",
        7,
        vec![(
            1,
            b"Message-ID: <one@example.com>\r\nFrom: ada@example.org\r\nSubject: one\r\n\r\n\
              the body of one, long enough that half of it is a cut mid-answer\r\n"
                .to_vec(),
        )],
    );
    server.set_mail("Sent", 9, Vec::new());
    server
}

/// An account of its own on `server`, so the pool and the login gate keep
/// it apart from the other tests'.
pub(crate) fn config(server: &RejectingImapServer) -> ImapConfig {
    ImapConfig {
        account: format!("silence-{}", server.port()),
        host: "127.0.0.1".into(),
        port: server.port(),
        username: format!("silence-{}@example.com", server.port()),
        password: "silence".into(),
        accept_invalid_certs: true,
        fetch_concurrency: 4,
        body_fetch_deadline_secs: 30,
    }
}

/// Drive `operation` until `server` has fallen silent, then stop tokio's
/// clock: with nothing more coming from the fake, the runtime idles and the
/// clock jumps to its next timer, the connection's silence limit, which fires
/// at once rather than after minutes of wall-clock time. An operation with no
/// deadline runs on to [`NEVER`] and fails its test all the same. The clock
/// runs again once the operation ended, for whatever the test does next over
/// the network.
///
/// Tokio's clock stops only on a current-thread runtime, `#[tokio::test]`'s
/// default. The pattern of `src/send/deadline_tests.rs`.
async fn at_its_silence<T>(
    server: &RejectingImapServer,
    operation: impl std::future::Future<Output = T>,
) -> Result<T, &'static str> {
    tokio::pin!(operation);
    let silent = async {
        while server.silences() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        ended = &mut operation => return Ok(ended),
        () = silent => {}
    }
    tokio::time::pause();
    let ended = tokio::time::timeout(NEVER, operation).await;
    tokio::time::resume();
    ended.map_err(|_| "the operation was still waiting on the silent server")
}

/// The error of `ended`, failing the test on a success.
fn failure<T>(ended: Result<anyhow::Result<T>, &'static str>, what: &str) -> String {
    match ended.unwrap_or_else(|hung| panic!("{what}: {hung}")) {
        Ok(_) => panic!("{what}: succeeded against a silent server"),
        Err(e) => format!("{e:#}"),
    }
}

/// The error of `ended`, which must be the silence the stream raised,
/// typed, so the sync pass can end on it: the step it names.
fn silence<T>(ended: Result<anyhow::Result<T>, &'static str>, what: &str) -> String {
    match ended.unwrap_or_else(|hung| panic!("{what}: {hung}")) {
        Ok(_) => panic!("{what}: succeeded against a silent server"),
        Err(e) => {
            let silent = super::went_silent(&e)
                .unwrap_or_else(|| panic!("{what}: the error is no typed silence: {e:#}"));
            assert!(format!("{e:#}").contains("went silent"), "{e:#}");
            silent.step.clone()
        }
    }
}

/// A server's refusal that happens to read like a silence is a refusal: the
/// pass goes on to the next mailbox, which syncs, where a silence the
/// client's own watch raised would have ended it. Only the stream's typed
/// error is a silence, never a message's text.
#[test]
fn a_refusal_worded_like_a_silence_skips_only_its_mailbox() {
    use crate::store::{BlobStore, Store};
    use crate::sync::engine::{run_sync, SyncRun};
    use crate::sync::{ObservationSink, SyncTarget};
    use crate::types::MailboxRole;

    let server = server();
    server.set_mail(
        "Archive",
        4,
        vec![(
            1,
            b"Message-ID: <kept@example.com>\r\nFrom: ada@example.org\r\nSubject: kept\r\n\
              Date: Thu, 7 Aug 2025 10:00:00 +0000\r\n\r\nkept\r\n"
                .to_vec(),
        )],
    );
    // The very words of a silence the watch raises on this server.
    let words = format!(
        "NO IMAP server 127.0.0.1:{} went silent: no answer to SELECT in 120s",
        server.port()
    );
    server.refuse_select_of("INBOX", Some(&words));
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path().join("store.sqlite3")).unwrap();
    let blobs = BlobStore::new(tmp.path().join("blobs"));
    let targets = vec![
        SyncTarget::new(MailboxRole::Inbox, "INBOX"),
        SyncTarget::new(MailboxRole::Archive, "Archive"),
    ];
    let result = futures::executor::block_on(run_sync(
        &mut super::ImapBackend::new(&config(&server)),
        &SyncRun {
            store: &store,
            blobs: &blobs,
            account: "acct",
            targets: &targets,
            limit: usize::MAX,
            dry_run: false,
            stop: None,
            observations: &ObservationSink::default(),
        },
        &mut crate::timing::TimingSpan::new("test"),
    ))
    .unwrap_or_else(|e| panic!("the refusal ended the pass: {e:#}"));
    assert_eq!(result.saved, 1, "the healthy Archive is synced");
}

/// A server that falls silent at the SELECT of a pass's listings ends the
/// fan-out at the first mailbox that hears nothing (PERSO-396): every
/// mailbox after it answers with the same silence and waits out none of its
/// own, so a pass over many mailboxes pays one limit, not one per batch.
#[tokio::test]
async fn a_server_silent_at_select_ends_the_listing_fan_out_at_its_first_silence() {
    use crate::sync::{SyncBackend, SyncTarget};
    use crate::types::MailboxRole;

    let server = server();
    let config = config(&server);
    let _limit = super::silence::limit_on_this_thread(Duration::from_millis(300));
    let targets: Vec<SyncTarget> = (0..40)
        .map(|i| SyncTarget::new(MailboxRole::Other(format!("Box{i}")), format!("Box{i}")))
        .collect();
    let knowns = targets.iter().map(|_| Default::default()).collect();
    server.fall_silent(Some(Silence::Select));
    let mut backend = super::ImapBackend::new(&config);
    let listed = tokio::time::timeout(
        Duration::from_secs(60),
        backend.list_targets(&targets, usize::MAX, knowns, None),
    )
    .await
    .expect("the listings ended");
    assert_eq!(listed.len(), targets.len(), "one answer per mailbox");
    for (target, answer) in targets.iter().zip(&listed) {
        let error = answer
            .as_ref()
            .err()
            .unwrap_or_else(|| panic!("{} listed against a silent server", target.server_name));
        assert!(
            super::went_silent(error).is_some(),
            "{} answers with the silence: {error:#}",
            target.server_name
        );
    }
    assert!(
        server.silences() <= config.fetch_concurrency,
        "the fan-out stopped at its first silence: {} mailboxes waited one out",
        server.silences()
    );
}

/// A watch round whose mailbox never changes waits out its IDLE in a
/// silence far past the connection's limit, which is no silence: the IDLE
/// wait is exempt, so the round expires as it always did, with its DONE
/// answered under the limit again.
#[tokio::test]
async fn an_idle_wait_that_hears_nothing_outlasts_the_silence_limit() {
    let server = server();
    let _limit = super::silence::limit_on_this_thread(Duration::from_millis(300));
    let round = tokio::time::timeout(
        Duration::from_secs(20),
        super::watch::watch_mailbox_since(&config(&server), "INBOX", Some(2), None),
    )
    .await
    .expect("the round ended");
    let (code, _) = round.unwrap_or_else(|e| panic!("the quiet round failed: {e:#}"));
    assert_eq!(code, 2, "the round expired with nothing to report");
    assert!(server.idles() >= 1, "the round idled");
}

/// A server that says `* OK Still here` through IDLE, as some keep a NAT
/// entry open, restarts async-imap's wait at every line, yet the round still
/// ends at its own bound: the IDLE wait has an absolute deadline, and the
/// round expires as a quiet one does, its DONE answered.
#[tokio::test]
async fn an_idle_wait_kept_alive_by_the_server_ends_at_its_bound() {
    let server = server();
    server.chatter_in_idle(Duration::from_millis(100));
    let round = tokio::time::timeout(
        Duration::from_secs(10),
        super::watch::watch_mailbox_since(&config(&server), "INBOX", Some(2), None),
    )
    .await
    .expect("the round ended within five times its bound");
    let (code, _) = round.unwrap_or_else(|e| panic!("the chattering round failed: {e:#}"));
    assert_eq!(code, 2, "the round expired with nothing to report");
    assert!(server.idles() >= 1, "the round idled");
}

/// A proxy in front of `server` that passes the client's bytes on as they
/// come and, once `drip` is set, hands on each of the server's writes in
/// four pieces `gap` apart: a slow link, on which a TLS record trickles in.
fn dripping_proxy(
    server: &RejectingImapServer,
    drip: std::sync::Arc<std::sync::atomic::AtomicBool>,
    gap: Duration,
) -> u16 {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a local port");
    let port = listener.local_addr().expect("its address").port();
    let upstream = format!("127.0.0.1:{}", server.port());
    std::thread::spawn(move || {
        let Ok((client, _)) = listener.accept() else {
            return;
        };
        let server = std::net::TcpStream::connect(upstream).expect("the fake");
        let (mut from_client, mut to_server) = (client.try_clone().expect("a clone"), server);
        let (mut from_server, mut to_client) = (to_server.try_clone().expect("a clone"), client);
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut from_client, &mut to_server);
        });
        let mut buf = [0u8; 65536];
        while let Ok(n) = from_server.read(&mut buf) {
            if n == 0 {
                break;
            }
            if !drip.load(std::sync::atomic::Ordering::SeqCst) {
                if to_client.write_all(&buf[..n]).is_err() {
                    break;
                }
                continue;
            }
            for piece in buf[..n].chunks(n.div_ceil(4)) {
                std::thread::sleep(gap);
                if to_client.write_all(piece).is_err() {
                    return;
                }
            }
        }
    });
    port
}

/// A link slow enough that one TLS record of the FETCH's answer trickles
/// in over more than the silence limit, every gap under it, is progress:
/// the bytes arriving beneath TLS keep the command alive though TLS hands
/// the client nothing until the record is whole, and the FETCH completes.
#[tokio::test]
async fn a_record_dripping_in_past_the_limit_is_no_silence() {
    let server = server();
    let drip = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let port = dripping_proxy(&server, drip.clone(), Duration::from_millis(150));
    let _limit = super::silence::limit_on_this_thread(Duration::from_millis(400));
    let config = ImapConfig {
        port,
        ..config(&server)
    };
    let mut session = super::open_imap_session(&config).await.expect("a session");
    session.select("INBOX").await.expect("INBOX");
    drip.store(true, std::sync::atomic::Ordering::SeqCst);
    let fetched = tokio::time::timeout(
        Duration::from_secs(20),
        super::checked::Checked::uid_fetch_checked(&mut session, "1", "(UID BODY.PEEK[])"),
    )
    .await
    .expect("the fetch ended");
    let fetched = fetched
        .map_err(|e| super::words::keeping_silence(&e, anyhow::anyhow!("{e}")))
        .unwrap_or_else(|e| panic!("the dripping fetch failed: {e:#}"));
    assert!(
        fetched.iter().any(|msg| msg.body().is_some()),
        "the message came through"
    );
}

/// The socket an IMAP dial opens probes a quiet link after a minute and
/// every 15 seconds after that, so a link that died under the IDLE wait,
/// which has no silence deadline, ends in a reset.
#[test]
fn an_imap_socket_keeps_its_link_alive() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a local port");
    let addr = listener.local_addr().expect("its address").to_string();
    let tcp = futures::executor::block_on(super::connect_tcp(&addr)).expect("the dial");
    let socket = socket2::SockRef::from(&tcp);
    assert!(socket.keepalive().expect("SO_KEEPALIVE"), "keepalive is on");
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        assert_eq!(
            socket.tcp_keepalive_time().expect("the idle time"),
            Duration::from_secs(60)
        );
        assert_eq!(
            socket.tcp_keepalive_interval().expect("the interval"),
            Duration::from_secs(15)
        );
    }
}

/// A server that accepts the connection and never greets is the dial's
/// own deadline to bound (PERSO-296), which this keeps true.
#[tokio::test]
async fn a_server_silent_from_its_accept_fails_the_dial() {
    let server = server();
    server.fall_silent(Some(Silence::Accept));
    let ended = tokio::time::timeout(
        Duration::from_secs(20),
        super::open_imap_session_within(&config(&server), Duration::from_millis(300)),
    )
    .await
    .map_err(|_| "the dial was still waiting on the silent server");
    let error = failure(ended, "the dial");
    assert!(error.contains("greeting"), "{error}");
}

/// A server that answers the LOGIN and then nothing fails the checkout at
/// its post-LOGIN CAPABILITY, and the next checkout, once the server answers
/// again, logs in afresh and works.
#[tokio::test]
async fn a_server_silent_after_its_login_fails_the_checkout_and_the_next_reconnects() {
    let server = server();
    let config = config(&server);
    server.fall_silent(Some(Silence::Login));
    let ended = at_its_silence(&server, super::pool::checkout(&config)).await;
    assert_eq!(silence(ended, "the checkout"), "CAPABILITY");

    server.fall_silent(None);
    let logins = server.logins();
    let mut pooled = super::pool::checkout(&config)
        .await
        .expect("a session from the answering server");
    assert_eq!(server.logins(), logins + 1, "the checkout logged in afresh");
    pooled
        .session()
        .select("INBOX")
        .await
        .expect("the fresh session answers");
}

/// A server that falls silent halfway through a message's bytes fails the
/// fetch with an error naming the FETCH, and the pooled session it ran on,
/// dropped without the caller poisoning it, is not lent out again.
#[tokio::test]
async fn a_server_silent_mid_fetch_fails_the_fetch_and_drops_the_session() {
    let server = server();
    let config = config(&server);
    let mut pooled = super::pool::checkout(&config).await.expect("a session");
    server.fall_silent(Some(Silence::Fetch));
    let ended = at_its_silence(
        &server,
        super::fetch_raw_by_message_id(pooled.session(), "INBOX", "<one@example.com>"),
    )
    .await;
    assert_eq!(silence(ended, "the fetch"), "UID FETCH");
    drop(pooled);

    server.fall_silent(None);
    let logins = server.logins();
    let mut fresh = super::pool::checkout(&config).await.expect("a session");
    assert_eq!(
        server.logins(),
        logins + 1,
        "the silent session was dropped, not pooled"
    );
    let fetched = super::fetch_raw_by_message_id(fresh.session(), "INBOX", "<one@example.com>")
        .await
        .expect("the fresh session fetches");
    assert!(fetched.is_some(), "the message is there");
}

/// A server that takes an APPEND's message and answers nothing fails the
/// copy to Sent with an error naming the APPEND, which is no refusal, and
/// the next copy reconnects and files it.
#[tokio::test]
async fn a_server_silent_mid_append_fails_the_append_and_the_next_reconnects() {
    let server = server();
    let mut sent = super::sent::ImapSentMailbox::new(config(&server));
    let mail = b"Message-ID: <copy@example.com>\r\nSubject: copy\r\n\r\nbody\r\n";
    server.fall_silent(Some(Silence::Append));
    let ended = at_its_silence(&server, sent.append("Sent", mail)).await;
    let error = match ended.unwrap_or_else(|hung| panic!("the append: {hung}")) {
        Ok(_) => panic!("the append succeeded against a silent server"),
        Err(e) => e,
    };
    assert!(
        error.downcast_ref::<crate::outbox::SentRefused>().is_none(),
        "a silence is no refusal: {error:#}"
    );
    let step = super::went_silent(&error)
        .unwrap_or_else(|| panic!("the error is no typed silence: {error:#}"))
        .step
        .clone();
    assert_eq!(step, "APPEND", "{error:#}");

    server.fall_silent(None);
    sent.append("Sent", mail)
        .await
        .expect("the next append goes through");
    assert_eq!(server.contents("Sent").len(), 1, "one copy filed");
}

/// Drive `operation` until `server` falls silent at `point`, then drop it
/// there, as a timeout around it or a cancelled pass does, and borrow a
/// session for `config` afterwards: the logins that borrow added, 1 when the
/// session cut off mid-command was dropped and 0 when the pool lent it out
/// again with the command's answer still owed (PERSO-415). The session
/// borrowed answers a command of its own either way the count comes out 1.
pub(crate) async fn logins_after_a_cut<T>(
    server: &RejectingImapServer,
    config: &ImapConfig,
    point: Silence,
    operation: impl std::future::Future<Output = T>,
) -> usize {
    use super::checked::Checked;

    let silent = server.silences() + 1;
    server.fall_silent(Some(point));
    tokio::select! {
        _ = operation => panic!("the operation ended against a server silent at {point:?}"),
        () = server.fallen_silent(silent) => {}
    }
    server.fall_silent(None);
    let logins = server.logins();
    let mut next = super::pool::checkout(config).await.expect("a session");
    let added = server.logins() - logins;
    if added == 1 {
        let answered = next.command().noop_checked().await;
        next.check(answered).expect("the fresh session answers");
    }
    added
}

/// A per-message op cut off mid-command, as a timeout around a queued move
/// is, does not hand its session back to the pool (PERSO-415).
#[tokio::test]
async fn an_op_cut_off_mid_command_does_not_pool_its_session() {
    let server = server();
    let config = config(&server);
    let added = logins_after_a_cut(
        &server,
        &config,
        Silence::Select,
        super::ops::add_flag_on_server(&config, "<one@example.com>", "INBOX", None, "\\Flagged"),
    )
    .await;
    assert_eq!(added, 1, "the session cut off mid-SELECT was lent again");
}

/// The post-send flag walked down several mailboxes, cut off mid-command,
/// does not hand its session back to the pool (PERSO-415).
#[tokio::test]
async fn a_flag_walk_cut_off_mid_command_does_not_pool_its_session() {
    let server = server();
    let config = config(&server);
    let mailboxes = ["INBOX".to_string(), "Sent".to_string()];
    let added = logins_after_a_cut(
        &server,
        &config,
        Silence::Select,
        super::add_flag_in_mailboxes(&config, "<one@example.com>", &mailboxes, "\\Answered"),
    )
    .await;
    assert_eq!(added, 1, "the session cut off mid-SELECT was lent again");
}
