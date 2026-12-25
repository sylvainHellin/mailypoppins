//! The server calendar over the daemon (PERSO-200, phase 1).
//!
//! Every row runs a real `mp daemon run` against a sandboxed root with the
//! calendar fake armed through `MAILYPOPPINS_DAEMON_FAKE_CALENDAR`, and talks to
//! it over the socket:
//!
//! - `calendar.list` lists the fake's calendars and each account's virtual
//!   invitation calendar;
//! - `calendar.view` merges the server cache and the invitation mails, keeps
//!   the server copy of an invitation the server also has (the occurrences of
//!   a series invitation included), hides a hidden
//!   calendar, and keeps it hidden across `calendar.rebuild`;
//! - an account without a backend views exactly its iMIP agenda;
//! - `event.respond` reaches the fake with every answer, comment and
//!   send-response choice, refuses a sign-in without the calendar scope with
//!   the re-login prompt before calling it, and answers an invitation mail's
//!   event with an iMIP reply;
//! - a tick syncs the calendar after the mail pass and announces
//!   `calendar.changed`;
//! - `message.invite` names the server event of an invitation mail.
//!
//! The fake's events are dated from today, because the cache holds a window
//! around the real clock (`calendar_model::window_for`).

mod support;

use std::path::Path;
use std::time::{Duration, Instant};

use chrono::Duration as Days;
use serde_json::{json, Value};
use tempfile::TempDir;

use mailypoppins::calendar_backend::fake::{RecordedResponse, RecordedWrite, FAKE_CALENDAR_ENV};
use mailypoppins::calendar_backend::Response;
use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::RpcError;

use support::calendar_fixture::{
    at, day, fake_spec_with, seed, seed_series, series_occurrences, write_log, FAKE_FEATURES, IMIP,
    LOCAL_UID, MEETING_UID, SERIES_UID, SERVER,
};
use support::fake_smtp::{SmtpAnswer, SmtpStep};
use support::parity::{socket_path, DaemonFixture};
use support::read_fixture;
use support::send_fixture;
use support::wire_fixture::WireServers;

const DEADLINE: Duration = Duration::from_secs(20);
const SETTLE_DEADLINE: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------

/// A seeded root, its daemon and the fake's answer log.
struct Slice {
    tmp: TempDir,
    daemon: Option<DaemonFixture>,
    /// The fake servers the account without a backend ([`IMIP`]) submits to
    /// and files its Sent copies in, for a row whose mail has to go out.
    wire: Option<WireServers>,
}

impl Slice {
    fn start() -> Slice {
        Slice::start_with(false, &[])
    }

    fn start_with(missing_scope: bool, extra: &[(&str, String)]) -> Slice {
        Slice::start_seeded(missing_scope, extra, |_| (), Vec::new())
    }

    /// The fixture with the fake armed from `spec`, built over the answer
    /// log at `log` in the root.
    fn start_spec(spec: impl FnOnce(&Path) -> String) -> Slice {
        Slice::start_spec_seeded(spec, |_| ())
    }

    /// [`Slice::start_spec`] plus what `seed_more` writes.
    fn start_spec_seeded(
        spec: impl FnOnce(&Path) -> String,
        seed_more: impl FnOnce(&Path),
    ) -> Slice {
        let tmp = tempfile::tempdir().unwrap();
        seed(tmp.path());
        seed_more(tmp.path());
        let spec = spec(&tmp.path().join("calendar.jsonl"));
        let daemon = DaemonFixture::start_with(tmp.path(), None, &[(FAKE_CALENDAR_ENV, &spec)]);
        Slice {
            tmp,
            daemon: Some(daemon),
            wire: None,
        }
    }

    /// The fixture plus what `seed_more` writes, and `events` on the fake
    /// beside its own.
    fn start_seeded(
        missing_scope: bool,
        extra: &[(&str, String)],
        seed_more: impl FnOnce(&Path),
        events: Vec<mailypoppins::calendar_model::Event>,
    ) -> Slice {
        let tmp = tempfile::tempdir().unwrap();
        seed(tmp.path());
        seed_more(tmp.path());
        let spec = fake_spec_with(&tmp.path().join("calendar.jsonl"), missing_scope, events);
        let mut env: Vec<(&str, &str)> = vec![(FAKE_CALENDAR_ENV, spec.as_str())];
        env.extend(extra.iter().map(|(k, v)| (*k, v.as_str())));
        let daemon = DaemonFixture::start_with(tmp.path(), None, &env);
        Slice {
            tmp,
            daemon: Some(daemon),
            wire: None,
        }
    }

    /// The fixture plus what `seed_more` writes, with [`IMIP`] on the fake
    /// SMTP and IMAP servers (PERSO-331) and `extra` on top of the calendar
    /// fake; `setup` makes what it tests of the servers once the daemon's
    /// first drain has run ([`WireServers::await_startup_drain`]).
    fn start_wired(
        extra: &[(&str, String)],
        seed_more: impl FnOnce(&Path),
        setup: impl FnOnce(&WireServers),
    ) -> Slice {
        Slice::start_wired_with(
            extra,
            seed_more,
            IMIP,
            |log| fake_spec_with(log, false, Vec::new()),
            setup,
        )
    }

    /// [`Slice::start_wired`] with `account` on the servers rather than
    /// [`IMIP`] and the fake armed from `spec`, built over the answer log
    /// it is given.
    fn start_wired_with(
        extra: &[(&str, String)],
        seed_more: impl FnOnce(&Path),
        account: &str,
        spec: impl FnOnce(&Path) -> String,
        setup: impl FnOnce(&WireServers),
    ) -> Slice {
        let tmp = tempfile::tempdir().unwrap();
        seed(tmp.path());
        seed_more(tmp.path());
        let wire = WireServers::start();
        wire.wire(tmp.path(), account);
        let spec = spec(&tmp.path().join("calendar.jsonl"));
        let mut env: Vec<(&str, &str)> = vec![(FAKE_CALENDAR_ENV, spec.as_str())];
        env.extend(extra.iter().map(|(k, v)| (*k, v.as_str())));
        let daemon = DaemonFixture::start_with(tmp.path(), None, &env);
        wire.await_startup_drain(tmp.path(), account);
        setup(&wire);
        Slice {
            tmp,
            daemon: Some(daemon),
            wire: Some(wire),
        }
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    /// The fake servers of a wired slice.
    fn wire(&self) -> &WireServers {
        self.wire
            .as_ref()
            .expect("this row's slice is wired to the fake servers")
    }

    fn answers(&self) -> Vec<RecordedResponse> {
        match std::fs::read_to_string(self.root().join("calendar.jsonl")) {
            Ok(text) => text
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    async fn connect(&self) -> Connection {
        let mut conn = within("connect", Connection::connect(&socket_path(self.root())))
            .await
            .expect("connect");
        within(
            "initialize",
            conn.initialize(
                ClientInfo {
                    kind: ClientKind::Cli,
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                },
                Identity {
                    data_dir: self.root().to_path_buf(),
                    config_dir: self.root().to_path_buf(),
                },
                &[],
                &[],
            ),
        )
        .await
        .expect("initialize");
        conn
    }
}

impl Drop for Slice {
    fn drop(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            daemon.stop();
        }
    }
}

async fn within<F: std::future::Future<Output = T>, T>(what: &str, future: F) -> T {
    tokio::time::timeout(DEADLINE, future)
        .await
        .unwrap_or_else(|_| panic!("{what} did not answer within {DEADLINE:?}"))
}

async fn call(conn: &mut Connection, method: &str, params: Value) -> Value {
    within(method, conn.call(method, params))
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {e:?}"))
}

async fn call_err(conn: &mut Connection, method: &str, params: Value) -> RpcError {
    match within(method, conn.call(method, params)).await {
        Err(ClientError::Rpc(error)) => error,
        other => panic!("{method}: expected a refusal, got {other:?}"),
    }
}

/// Start an operation and wait for its terminal status.
async fn run_operation(conn: &mut Connection, method: &str, params: Value) -> Value {
    let started = call(conn, method, params).await;
    wait_for(conn, method, &started).await
}

/// The terminal status of the operation `started` names.
async fn wait_for(conn: &mut Connection, method: &str, started: &Value) -> Value {
    let id = started["operation_id"].as_str().unwrap().to_string();
    let start = Instant::now();
    loop {
        let status = call(conn, "operation.status", json!({"operation_id": id})).await;
        if matches!(
            status["state"].as_str(),
            Some("succeeded" | "failed" | "cancelled")
        ) {
            return status;
        }
        assert!(start.elapsed() < SETTLE_DEADLINE, "{method} never settled");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn succeeded(status: &Value) -> &Value {
    assert_eq!(status["state"], "succeeded", "{status}");
    &status["result"]
}

/// The lines of the daemon's log under `root` that contain `needle`, for a
/// failure message to say what the daemon did.
fn daemon_log(root: &Path, needle: &str) -> Vec<String> {
    let Ok(files) = std::fs::read_dir(root.join("logs")) else {
        return Vec::new();
    };
    files
        .flatten()
        .filter_map(|file| std::fs::read_to_string(file.path()).ok())
        .flat_map(|text| {
            text.lines()
                .filter(|line| line.contains(needle))
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// `calendar.rebuild`'s resync of the server cache, its `server` member.
async fn rebuild(conn: &mut Connection, account: &str) -> Value {
    let status = run_operation(conn, "calendar.rebuild", json!({"account": account})).await;
    let result = succeeded(&status);
    assert_eq!(result["invites_seen"], 1, "the fold still runs: {result}");
    result["server"].clone()
}

/// A view from yesterday over the next month, in UTC.
fn month() -> Value {
    json!({
        "start": day(-1).to_rfc3339(),
        "end": day(30).to_rfc3339(),
        "zone": "UTC",
    })
}

async fn view(conn: &mut Connection, extra: Value) -> Vec<Value> {
    let mut params = month();
    for (key, value) in extra.as_object().unwrap() {
        params[key] = value.clone();
    }
    let answer = call(conn, "calendar.view", params).await;
    answer["events"].as_array().unwrap().clone()
}

fn ids(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|e| {
            format!(
                "{}/{}",
                e["account"].as_str().unwrap(),
                e["id"].as_str().unwrap()
            )
        })
        .collect()
}

/// The first message `account`'s seed stored, by row id: the one invitation
/// mail of a slice whose seed ingests one.
fn row_of(root: &Path, account: &str) -> i64 {
    read_fixture::store(root, account)
        .conn()
        .query_row("SELECT id FROM messages ORDER BY id LIMIT 1", [], |row| {
            row.get(0)
        })
        .unwrap()
}

// ---------------------------------------------------------------------------
// The rows
// ---------------------------------------------------------------------------

/// `calendar.list` lists the fake's calendars once a rebuild synced them, and
/// each account's invitation calendar.
#[tokio::test]
async fn calendar_list_shows_the_fake_calendars_and_the_invitation_calendars() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let result = rebuild(&mut conn, SERVER).await;
    assert_eq!(result["calendars"], 2, "{result}");
    assert_eq!(result["baselines"], 2, "{result}");
    assert_eq!(result["upserts"], 2, "{result}");

    let listed = call(&mut conn, "calendar.list", json!({})).await;
    let rows: Vec<(String, String, String, bool)> = listed["calendars"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["account"].as_str().unwrap().into(),
                c["id"].as_str().unwrap().into(),
                c["backend"].as_str().unwrap().into(),
                c["visible"].as_bool().unwrap(),
            )
        })
        .collect();
    let row = |a: &str, i: &str, b: &str| (a.to_string(), i.to_string(), b.to_string(), true);
    assert_eq!(
        rows,
        [
            row(SERVER, "cal-main", "graph"),
            row(SERVER, "cal-second", "graph"),
            row(SERVER, "imip", "none"),
            row(IMIP, "imip", "none"),
        ]
    );
    assert_eq!(listed["calendars"][0]["name"], "Calendar");
    assert_eq!(listed["calendars"][0]["is_default"], true);
    assert_eq!(listed["calendars"][3]["name"], "Invitations");
    // The backend's features on its calendars, less the online meeting on
    // one that offers no Teams, and none on an invitation one.
    assert_eq!(listed["calendars"][0]["features"], json!(FAKE_FEATURES));
    assert_eq!(
        listed["calendars"][1]["features"],
        json!(["write", "propose-time"])
    );
    assert_eq!(listed["calendars"][2]["features"], json!([]));
    assert_eq!(listed["calendars"][3]["features"], json!([]));

    let one = call(&mut conn, "calendar.list", json!({"account": IMIP})).await;
    assert_eq!(one["calendars"].as_array().unwrap().len(), 1);
}

/// The view merges both accounts, keeps the server copy of the meeting the
/// server account was also invited to by mail, and hides a hidden calendar,
/// across a rebuild too.
#[tokio::test]
async fn calendar_view_merges_dedups_and_hides() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let local = format!("{IMIP}/imip:{}", row_of(slice.root(), IMIP));

    let events = view(&mut conn, json!({})).await;
    assert_eq!(
        ids(&events),
        [
            format!("{SERVER}/ev-meeting"),
            local.clone(),
            format!("{SERVER}/ev-holiday"),
        ]
    );
    let meeting = &events[0];
    assert_eq!(meeting["uid"], MEETING_UID);
    assert_eq!(meeting["calendar"], "cal-main");
    assert!(meeting.get("source").is_none(), "{meeting}");
    assert_eq!(meeting["time"]["kind"], "timed");
    assert_eq!(events[2]["time"]["kind"], "all-day");
    assert_eq!(events[1]["source"]["kind"], "imip");
    assert_eq!(events[1]["uid"], LOCAL_UID);

    // Hidden: gone from the view, back with include_hidden.
    let hidden = call(
        &mut conn,
        "calendar.set_visibility",
        json!({"account": SERVER, "calendar": "cal-second", "visible": false}),
    )
    .await;
    assert_eq!(hidden["visible"], false);
    let events = view(&mut conn, json!({})).await;
    assert_eq!(
        ids(&events),
        [format!("{SERVER}/ev-meeting"), local.clone()]
    );
    let all = view(&mut conn, json!({"include_hidden": true})).await;
    assert_eq!(all.len(), 3);
    let only = view(
        &mut conn,
        json!({"include_hidden": true, "calendars": ["cal-second"]}),
    )
    .await;
    assert_eq!(ids(&only), [format!("{SERVER}/ev-holiday")]);

    // A rebuild drops the cache and keeps the preference.
    rebuild(&mut conn, SERVER).await;
    let events = view(&mut conn, json!({})).await;
    assert_eq!(
        ids(&events),
        [format!("{SERVER}/ev-meeting"), local.clone()]
    );
    let listed = call(&mut conn, "calendar.list", json!({"account": SERVER})).await;
    assert_eq!(listed["calendars"][1]["id"], "cal-second");
    assert_eq!(listed["calendars"][1]["visible"], false);

    // The invitation calendar hides an account's mails the same way.
    call(
        &mut conn,
        "calendar.set_visibility",
        json!({"account": IMIP, "calendar": "imip", "visible": false}),
    )
    .await;
    let events = view(&mut conn, json!({})).await;
    assert_eq!(ids(&events), [format!("{SERVER}/ev-meeting")]);

    let unknown = call_err(
        &mut conn,
        "calendar.set_visibility",
        json!({"account": SERVER, "calendar": "nope", "visible": false}),
    )
    .await;
    assert_eq!(unknown.code, -32602);
    let zone = call_err(
        &mut conn,
        "calendar.view",
        json!({"start": day(0).to_rfc3339(), "end": day(1).to_rfc3339(), "zone": "Mars/Base"}),
    )
    .await;
    assert_eq!(zone.code, -32602);
}

/// The slice whose fake holds the meeting at `sequence`, a server that
/// leaves scheduling to mp when `leaves`, and whose [`SERVER`] account
/// keeps its junk mail in `Junk`.
fn versioned_slice(sequence: Option<u32>, leaves: bool) -> Slice {
    let junk = |root: &Path| {
        let path = root.join("config.toml");
        let config = std::fs::read_to_string(&path).unwrap().replacen(
            "calendar_backend = \"graph\"\n",
            "calendar_backend = \"graph\"\n\n[[accounts.mailboxes.extra]]\nserver = \"Junk\"\n",
            1,
        );
        std::fs::write(path, config).unwrap();
    };
    Slice::start_spec_seeded(
        move |log| {
            let mut spec: Value = serde_json::from_str(&fake_spec_with(log, false, Vec::new()))
                .expect("the fake's spec is JSON");
            for event in spec["events"].as_array_mut().unwrap() {
                if event["id"] == "ev-meeting" {
                    event["sequence"] = json!(sequence);
                }
            }
            spec["owes_itip"] = json!(leaves);
            spec.to_string()
        },
        junk,
    )
}

/// File an invitation mail about the meeting at `sequence`, titled
/// `summary`, in `mailbox` under the IMAP uid `uid`, from its organizer,
/// Ada, as the fake's copy names her.
fn file_meeting_mail(slice: &Slice, mailbox: &str, uid: i64, sequence: u32, summary: &str) {
    file_meeting_mail_from(
        slice,
        (mailbox, uid),
        sequence,
        summary,
        "Ada <ada@example.com>",
        "ada@example.com",
    );
}

/// [`file_meeting_mail`] from `from`, naming `organizer` as its ORGANIZER.
fn file_meeting_mail_from(
    slice: &Slice,
    (mailbox, uid): (&str, i64),
    sequence: u32,
    summary: &str,
    from: &str,
    organizer: &str,
) {
    let mut mail = read_fixture::email(
        from,
        "sylvain@example.com",
        &format!("Updated invitation: {summary}"),
        "Tue, 7 Jul 2026 10:00:00 +0200",
        "moved\n",
    );
    mail.message_id = Some(format!("<meeting-{mailbox}-{uid}@example.com>"));
    let ics = String::from_utf8(support::calendar_fixture::request_ics(
        MEETING_UID,
        summary,
        at(4, 9),
        "sylvain@example.com",
    ))
    .unwrap()
    .replace("SEQUENCE:0", &format!("SEQUENCE:{sequence}"))
    .replace(
        "ORGANIZER:mailto:chair@tum.de",
        &format!("ORGANIZER:mailto:{organizer}"),
    );
    mail.calendar_ics = Some(ics.into_bytes());
    read_fixture::ingest(slice.root(), SERVER, mailbox, uid, &mail);
}

/// The view's events of the meeting.
async fn meeting_shown(conn: &mut Connection) -> Vec<Value> {
    view(conn, json!({"accounts": [SERVER]}))
        .await
        .into_iter()
        .filter(|event| event["uid"] == MEETING_UID)
        .collect()
}

/// On a server that leaves scheduling to mp, an invitation mail newer than
/// the server's copy of its event (a higher SEQUENCE, as an organizer's
/// update mp has not brought into the calendar yet) shows in place of the
/// copy; a mail no newer gives way to the copy; a copy in a hidden
/// calendar keeps its key, so the mail does not bring the event back; and
/// a copy the account sent never stands in for the server's (PERSO-348,
/// review).
#[tokio::test]
async fn an_invitation_newer_than_the_server_copy_wins_the_view() {
    let slice = versioned_slice(Some(0), true);
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let server_copy = [format!("{SERVER}/ev-meeting")];
    assert_eq!(ids(&meeting_shown(&mut conn).await), server_copy);

    file_meeting_mail(&slice, "inbox", 2, 0, "Project review, again");
    assert_eq!(ids(&meeting_shown(&mut conn).await), server_copy);

    file_meeting_mail(&slice, "inbox", 3, 1, "Project review, moved");
    let shown = meeting_shown(&mut conn).await;
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0]["source"]["kind"], "imip", "{shown:?}");
    assert_eq!(shown[0]["summary"], "Project review, moved");

    let visibility =
        |visible: bool| json!({"account": SERVER, "calendar": "cal-main", "visible": visible});
    call(&mut conn, "calendar.set_visibility", visibility(false)).await;
    let shown = meeting_shown(&mut conn).await;
    assert!(shown.is_empty(), "{shown:?}");
    call(&mut conn, "calendar.set_visibility", visibility(true)).await;

    file_meeting_mail(&slice, "sent", 4, 5, "Project review, as sent");
    assert_eq!(ids(&meeting_shown(&mut conn).await), server_copy);
}

/// A newer invitation mail stands in for the server's copy only when the
/// mail passes what the pass that brings it into the calendar checks: its
/// From names one address alone, that of the organizer the copy names (or
/// of the copy's SENT-BY), its ORGANIZER is the copy's, and it is not in
/// the Junk or the Trash folder. A forged sender, a From naming a second
/// address, another organizer and a mail in Junk leave the copy in place;
/// the organizer's own mail then stands in for it (PERSO-348, review).
#[tokio::test]
async fn a_newer_invitation_stands_in_only_when_the_copys_organizer_sent_it() {
    let slice = versioned_slice(Some(0), true);
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let server_copy = [format!("{SERVER}/ev-meeting")];
    let ada = "ada@example.com";
    let eve = "Eve <eve@example.com>";
    for (at, sequence, from, organizer) in [
        (("inbox", 2), 1, eve, ada),
        (
            ("inbox", 3),
            2,
            "Eve <eve@example.com>, Ada <ada@example.com>",
            ada,
        ),
        (("inbox", 4), 3, eve, "eve@example.com"),
        (("Junk", 5), 4, "Ada <ada@example.com>", ada),
    ] {
        file_meeting_mail_from(
            &slice,
            at,
            sequence,
            "Project review, moved",
            from,
            organizer,
        );
        assert_eq!(
            ids(&meeting_shown(&mut conn).await),
            server_copy,
            "the mail at SEQUENCE {sequence} from {from} in {at:?}"
        );
    }
    file_meeting_mail(&slice, "inbox", 6, 5, "Project review, moved");
    let shown = meeting_shown(&mut conn).await;
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0]["source"]["kind"], "imip", "{shown:?}");
}

/// An invitation mail newer than the copy gives way to it on a server that
/// schedules, which brings the organizer's update into the calendar itself,
/// and on one whose copy names no SEQUENCE to compare (PERSO-348, review).
#[tokio::test]
async fn a_newer_invitation_gives_way_where_the_server_schedules_or_names_no_sequence() {
    for (sequence, leaves) in [(Some(0), false), (None, true)] {
        let slice = versioned_slice(sequence, leaves);
        let mut conn = slice.connect().await;
        rebuild(&mut conn, SERVER).await;
        file_meeting_mail(&slice, "inbox", 2, 3, "Project review, moved");
        assert_eq!(
            ids(&meeting_shown(&mut conn).await),
            [format!("{SERVER}/ev-meeting")],
            "sequence {sequence:?}, leaves scheduling {leaves}"
        );
    }
}

/// A series invitation, which carries no RECURRENCE-ID, gives way to the
/// server's occurrences of its UID: the view shows the two occurrences and
/// no copy of the mail beside them.
#[tokio::test]
async fn a_series_invitation_gives_way_to_the_servers_occurrences() {
    let slice = Slice::start_seeded(false, &[], seed_series, series_occurrences());
    let mut conn = slice.connect().await;
    let status = run_operation(&mut conn, "calendar.rebuild", json!({"account": SERVER})).await;
    let server = &succeeded(&status)["server"];
    assert_eq!(server["upserts"], 4, "{server}");

    let events = view(&mut conn, json!({"accounts": [SERVER]})).await;
    assert_eq!(
        ids(&events),
        [
            format!("{SERVER}/ev-meeting"),
            format!("{SERVER}/ev-holiday"),
            format!("{SERVER}/ev-series-1"),
            format!("{SERVER}/ev-series-2"),
        ]
    );
    let series: Vec<&Value> = events.iter().filter(|e| e["uid"] == SERIES_UID).collect();
    assert_eq!(series.len(), 2);
    assert!(series.iter().all(|e| e.get("source").is_none()));
    let first = series[0];
    assert_eq!(first["kind"], "occurrence");
    assert_eq!(first["recurrence"], "Weekly (2 times)");
    assert_eq!(first["is_online_meeting"], true);
    assert_eq!(first["online_meeting_provider"], "teams-for-business");
    assert_eq!(first["allow_new_time_proposals"], true);
    assert_eq!(events[0]["kind"], "single", "{}", events[0]);

    // event.get answers an occurrence with its series from the cache.
    let got = call(
        &mut conn,
        "event.get",
        json!({"account": SERVER, "event": "ev-series-1"}),
    )
    .await;
    assert_eq!(got["series"]["master_id"], "ev-series");
    assert_eq!(got["series"]["summary"], "Weekly sync");
    let rule = &got["series"]["recurrence"];
    assert_eq!(rule["frequency"], "weekly");
    assert_eq!(rule["count"], 2);
    let single = call(
        &mut conn,
        "event.get",
        json!({"account": SERVER, "event": "ev-meeting"}),
    )
    .await;
    assert!(single.get("series").is_none(), "{single}");
}

/// An account without a backend views exactly its agenda: the one invitation
/// it holds, at its own instant, addressed `imip:<row_id>`.
#[tokio::test]
async fn a_none_accounts_view_is_its_imip_agenda() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let row_id = row_of(slice.root(), IMIP);
    let events = view(&mut conn, json!({"accounts": [IMIP]})).await;
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event["id"], format!("imip:{row_id}"));
    assert_eq!(event["calendar"], "imip");
    assert_eq!(event["uid"], LOCAL_UID);
    assert_eq!(event["summary"], "LOC Day planning");
    assert_eq!(event["location"], "Room 4.12");
    assert_eq!(
        event["time"]["start"],
        at(4, 12).format("%Y-%m-%dT%H:%M:%SZ").to_string()
    );
    assert_eq!(event["own_response"], "needs-action");
    assert_eq!(event["source"]["row_id"], row_id);
    assert_eq!(event["source"]["subject"], "Invitation: LOC Day planning");
    assert_eq!(
        event["source"]["selector"],
        "mp://perso/inbox/loc-day@example.com"
    );

    let id = events[0]["id"].as_str().unwrap();
    let got = call(
        &mut conn,
        "event.get",
        json!({"account": IMIP, "event": id}),
    )
    .await;
    assert_eq!(got["event"]["uid"], LOCAL_UID);
}

/// PERSO-340: an invitation mail whose mailbox holds a second copy of its
/// Message-ID sources its event by that copy's selector, UID included, so a
/// client that opens the mail from the event reaches it; the bare selector
/// names both copies and is refused as ambiguous.
#[tokio::test]
async fn an_invitation_with_a_twin_sources_its_event_by_its_own_copy() {
    let slice = Slice::start_seeded(
        false,
        &[],
        |root| read_fixture::ingest_copy_of(root, IMIP, "inbox", 2, "<loc-day@example.com>"),
        Vec::new(),
    );
    let mut conn = slice.connect().await;
    let row_id = row_of(slice.root(), IMIP);
    let events = view(&mut conn, json!({"accounts": [IMIP]})).await;
    let event = events
        .iter()
        .find(|event| event["source"]["row_id"] == row_id)
        .unwrap_or_else(|| panic!("the invitation's event: {events:?}"));
    assert_eq!(
        event["source"]["selector"],
        "mp://perso/inbox/loc-day@example.com/1"
    );
}

/// Every answer reaches the fake with its comment and its send choice, the
/// operation settles with what it did, and the immediate sync leaves the
/// event readable; a comment on an answer not sent is refused before the
/// server is called, since Graph refuses it, and a blank one is none.
#[tokio::test]
async fn event_respond_records_every_answer_on_the_fake() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let mut expected = Vec::new();
    for (word, response) in [
        ("accept", Response::Accept),
        ("tentative", Response::Tentative),
        ("decline", Response::Decline),
    ] {
        for comment in [None, Some("running late")] {
            for send_response in [true, false] {
                let mut params = json!({
                    "account": SERVER,
                    "event": "ev-meeting",
                    "response": word,
                    "send_response": send_response,
                });
                if let Some(comment) = comment {
                    params["comment"] = json!(comment);
                }
                if comment.is_some() && !send_response {
                    let refused = call_err(&mut conn, "event.respond", params.clone()).await;
                    assert_eq!(refused.code, -32602, "{params}");
                    assert_eq!(
                        refused.message,
                        "A comment goes to the organizer, so it needs send_response; drop the \
                         comment to answer without telling them"
                    );
                    continue;
                }
                let status = run_operation(&mut conn, "event.respond", params).await;
                let result = succeeded(&status);
                assert_eq!(result["via"], "server", "{result}");
                assert_eq!(result["response"], word);
                assert_eq!(result["send_response"], send_response);
                assert_eq!(result["delivered"], send_response);
                expected.push(RecordedResponse {
                    event: "ev-meeting".into(),
                    response,
                    comment: comment.map(str::to_string),
                    send_response,
                    proposed_time: None,
                });
            }
        }
    }
    // send_response defaults to true, and a blank comment is none.
    let status = run_operation(
        &mut conn,
        "event.respond",
        json!({"account": SERVER, "event": "ev-meeting", "response": "accept", "comment": "  "}),
    )
    .await;
    succeeded(&status);
    expected.push(RecordedResponse {
        event: "ev-meeting".into(),
        response: Response::Accept,
        comment: None,
        send_response: true,
        proposed_time: None,
    });
    let status = run_operation(
        &mut conn,
        "event.respond",
        json!({
            "account": SERVER, "event": "ev-meeting", "response": "decline",
            "comment": " ", "send_response": false,
        }),
    )
    .await;
    succeeded(&status);
    expected.push(RecordedResponse {
        event: "ev-meeting".into(),
        response: Response::Decline,
        comment: None,
        send_response: false,
        proposed_time: None,
    });
    assert_eq!(slice.answers(), expected);

    let got = call(
        &mut conn,
        "event.get",
        json!({"account": SERVER, "event": "ev-meeting"}),
    )
    .await;
    assert_eq!(got["event"]["summary"], "Project review");
}

/// A sign-in without the calendar scope is refused with the re-login prompt
/// before the server is called, and a rebuild's resync reports the same
/// prompt.
#[tokio::test]
async fn event_respond_without_the_scope_is_the_relogin_prompt() {
    let slice = Slice::start_with(true, &[]);
    let mut conn = slice.connect().await;
    let refused = call_err(
        &mut conn,
        "event.respond",
        json!({"account": SERVER, "event": "ev-meeting", "response": "accept"}),
    )
    .await;
    assert_eq!(refused.code, -32603);
    assert_eq!(
        refused.message,
        format!("calendar needs a re-login (mp config oauth2-login -A {SERVER})")
    );
    assert_eq!(
        refused.data.unwrap()["missing_scopes"],
        json!(["Calendars.ReadWrite"])
    );
    assert!(slice.answers().is_empty());

    // The fold still settles the rebuild; the resync reports the prompt.
    let server = rebuild(&mut conn, SERVER).await;
    assert_eq!(
        server["error"]["message"],
        format!("calendar needs a re-login (mp config oauth2-login -A {SERVER})"),
        "{server}"
    );
}

/// An invitation mail's event is answered with an iMIP reply, which cannot
/// leave the organizer uninformed.
#[tokio::test]
async fn event_respond_on_an_invitation_mail_sends_the_imip_reply() {
    let slice = Slice::start_wired(&[], |_| (), |_| ());
    let mut conn = slice.connect().await;
    let event = format!("imip:{}", row_of(slice.root(), IMIP));

    let silent = call_err(
        &mut conn,
        "event.respond",
        json!({"account": IMIP, "event": event, "response": "accept", "send_response": false}),
    )
    .await;
    assert_eq!(silent.code, -32602);
    assert!(
        silent.message.contains("send_response: false"),
        "{silent:?}"
    );

    let no_server = call_err(
        &mut conn,
        "event.respond",
        json!({"account": IMIP, "event": "ev-meeting", "response": "accept"}),
    )
    .await;
    assert_eq!(no_server.code, -32602);

    let status = run_operation(
        &mut conn,
        "event.respond",
        json!({"account": IMIP, "event": event, "response": "tentative", "comment": "maybe"}),
    )
    .await;
    let result = succeeded(&status);
    assert_eq!(result["via"], "imip", "{result}");
    assert_eq!(result["delivered"], true, "{result}");
    let submitted = slice
        .wire()
        .submissions()
        .into_iter()
        .any(|(_, address, acknowledged)| address == "chair@tum.de" && acknowledged);
    assert!(submitted, "the reply reached the organizer");
    assert!(slice.answers().is_empty(), "no server call for a mail");
}

/// A tick syncs the calendar after the mail pass, whatever the mail pass did,
/// and tells the clients.
#[tokio::test]
async fn a_tick_syncs_the_calendar_and_announces_it() {
    let slice = Slice::start();
    let mut watcher = slice.connect().await;
    call(&mut watcher, "state.bootstrap", json!({})).await;
    let mut conn = slice.connect().await;

    let listed = call(&mut conn, "calendar.list", json!({"account": SERVER})).await;
    assert_eq!(listed["calendars"].as_array().unwrap().len(), 1, "{listed}");
    let status = run_operation(&mut conn, "sync.quick", json!({"account": SERVER})).await;

    // The tick publishes `calendar.changed` before its operation settles, so
    // the event is on its way by now. One deadline covers the whole wait,
    // whatever else the watcher is sent first, rather than one per frame.
    let deadline = tokio::time::Instant::now() + SETTLE_DEADLINE;
    let mut seen = Vec::new();
    let announced = loop {
        match tokio::time::timeout_at(deadline, watcher.next_notification()).await {
            Ok(Some(notification)) if notification.params["kind"] == "calendar.changed" => {
                assert_eq!(notification.params["payload"]["account"], SERVER);
                break true;
            }
            Ok(Some(notification)) => seen.push(notification.params["kind"].clone()),
            Ok(None) | Err(_) => break false,
        }
    };
    assert!(
        announced,
        "no client was told the calendar changed within {SETTLE_DEADLINE:?}: sync.quick \
         settled as {status}, the watcher was sent {seen:?}, and the daemon logged {:#?}",
        daemon_log(slice.root(), "[calendar]")
    );
    let listed = call(&mut conn, "calendar.list", json!({"account": SERVER})).await;
    assert_eq!(listed["calendars"].as_array().unwrap().len(), 3, "{listed}");
}

/// A whole-account sync with a bound of its own (`mp sync -n 2`) is a tick
/// like any other, so it syncs the calendar after the mail pass too.
#[tokio::test]
async fn a_bounded_sync_syncs_the_calendar_too() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let listed = call(&mut conn, "calendar.list", json!({"account": SERVER})).await;
    assert_eq!(listed["calendars"].as_array().unwrap().len(), 1, "{listed}");
    let status = run_operation(
        &mut conn,
        "sync.quick",
        json!({"account": SERVER, "limit": 2}),
    )
    .await;
    let listed = call(&mut conn, "calendar.list", json!({"account": SERVER})).await;
    assert_eq!(
        listed["calendars"].as_array().unwrap().len(),
        3,
        "sync.quick settled as {status}, and the daemon logged {:#?}",
        daemon_log(slice.root(), "[calendar]")
    );
}

/// The calendar-only EWS account of [`calendar_only`]: a calendar backend and
/// no IMAP, SMTP or Graph mail, ticked every second.
const CALENDAR_ONLY: &str = "tum-calendar";

/// Append [`CALENDAR_ONLY`] to the configuration [`seed`] wrote.
fn calendar_only(root: &Path) {
    let path = root.join("config.toml");
    let mut config = std::fs::read_to_string(&path).unwrap();
    config.push_str(&format!(
        "\n[[accounts]]\nname = \"{CALENDAR_ONLY}\"\ndefault_from = \"ab12cde@tum.de\"\n\
         calendar_backend = \"ews\"\n\n[accounts.ews]\n\
         endpoint = \"https://mail.example.com/ews/exchange.asmx\"\nusername = \"ab12cde\"\n\
         password_from = \"imap\"\n\n[accounts.imap]\nsync_interval_secs = 1\n"
    ));
    std::fs::write(path, config).unwrap();
}

/// A calendar-only EWS account (no IMAP, SMTP or Graph mail) syncs its
/// calendar on its own (PERSO-318): the daemon creates its store with no
/// mail pass, the account turns ready instead of waiting for a `mp sync`
/// that refuses it, and its scheduled tick syncs the calendar and announces
/// it, all without a client asking.
#[tokio::test]
async fn a_calendar_only_account_syncs_its_calendar_on_its_own() {
    let slice = Slice::start_seeded(false, &[], calendar_only, Vec::new());
    let mut watcher = slice.connect().await;
    call(&mut watcher, "state.bootstrap", json!({})).await;
    let mut conn = slice.connect().await;

    let deadline = tokio::time::Instant::now() + SETTLE_DEADLINE;
    let announced = loop {
        match tokio::time::timeout_at(deadline, watcher.next_notification()).await {
            Ok(Some(notification))
                if notification.params["kind"] == "calendar.changed"
                    && notification.params["payload"]["account"] == CALENDAR_ONLY =>
            {
                break true;
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break false,
        }
    };
    let status = call(&mut conn, "daemon.status", json!({})).await;
    let state = status["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|account| account["name"] == CALENDAR_ONLY)
        .cloned();
    assert!(
        announced,
        "{CALENDAR_ONLY}'s calendar never synced on its own within {SETTLE_DEADLINE:?}: \
         daemon.status says {state:?}, and the daemon logged {:#?}",
        daemon_log(slice.root(), CALENDAR_ONLY)
    );
    assert_eq!(state.expect("the account is listed")["state"], "ready");
    let listed = call(
        &mut conn,
        "calendar.list",
        json!({"account": CALENDAR_ONLY}),
    )
    .await;
    let ids: Vec<&str> = listed["calendars"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    // No invitation calendar: the account receives no mail to fold one from.
    assert_eq!(ids, ["cal-main", "cal-second"], "{listed}");
    // A mail pass would have failed for want of an IMAP host.
    let failed = daemon_log(slice.root(), &format!("tick of {CALENDAR_ONLY} failed"));
    assert!(failed.is_empty(), "no mail pass ran for it: {failed:#?}");
    // `account.list` says which account is calendar-only, so the desktop can
    // word its cancel as `mp sync` and the TUI do (PERSO-339).
    let accounts = call(&mut conn, "account.list", json!({})).await;
    let calendar_only: Vec<(&str, bool)> = accounts["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["name"].as_str().unwrap(),
                a["calendar_only"].as_bool().unwrap(),
            )
        })
        .collect();
    assert!(
        calendar_only.contains(&(CALENDAR_ONLY, true))
            && calendar_only.iter().filter(|(_, only)| *only).count() == 1,
        "only {CALENDAR_ONLY} is calendar-only: {accounts}"
    );
}

/// Wait until `account` is ready, as `daemon.status` lists it.
async fn until_ready(conn: &mut Connection, account: &str) {
    let start = Instant::now();
    loop {
        let status = call(conn, "daemon.status", json!({})).await;
        let ready = status["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == account && a["state"] == "ready");
        if ready {
            return;
        }
        assert!(
            start.elapsed() < SETTLE_DEADLINE,
            "{account} never turned ready: {status}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// `mp sync` of a calendar-only account (PERSO-318) runs its runtime's tick,
/// which is its calendar sync alone, and says the calendar synced, instead of
/// skipping it as an account with no server; `--all-accounts` does the same
/// beside a truly local-only account, which keeps its skip line.
#[tokio::test]
async fn mp_sync_of_a_calendar_only_account_syncs_its_calendar() {
    let slice = Slice::start_seeded(false, &[], calendar_only, Vec::new());
    let mut conn = slice.connect().await;
    until_ready(&mut conn, CALENDAR_ONLY).await;

    let status = run_operation(&mut conn, "sync.quick", json!({"account": CALENDAR_ONLY})).await;
    let result = succeeded(&status);
    assert_eq!(result["blocked"], false, "{result}");
    assert_eq!(result["outcome"], Value::Null, "no mail pass ran: {result}");
    assert_eq!(result["calendar"]["calendars"], 2, "{result}");
    assert_eq!(result["calendar"]["failed"], json!([]), "{result}");

    let daemon = slice.daemon.as_ref().unwrap();
    let one = daemon.mp(&["sync", "-A", CALENDAR_ONLY]);
    let stdout = String::from_utf8_lossy(&one.stdout);
    assert!(
        one.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&one.stderr)
    );
    assert!(
        stdout.contains("\u{2713} Calendar synced: 2 calendars"),
        "{stdout}"
    );
    assert!(!stdout.contains("local-only"), "{stdout}");

    let all = daemon.mp(&["sync", "--all-accounts"]);
    let stdout = String::from_utf8_lossy(&all.stdout);
    assert!(
        stdout.contains(&format!("- {IMIP}: local-only, skipped")),
        "{stdout}"
    );
    assert!(
        !stdout.contains(&format!("- {CALENDAR_ONLY}: local-only")),
        "{stdout}"
    );
    let section = stdout
        .split(&format!(
            "\u{2500}\u{2500} {CALENDAR_ONLY} \u{2500}\u{2500}"
        ))
        .nth(1)
        .unwrap_or_default();
    assert!(
        section.contains("\u{2713} Calendar synced: 2 calendars"),
        "{stdout}"
    );

    // A dry run or a mailbox has no mail to act on: skipped, saying why.
    let dry = daemon.mp(&["sync", "-A", CALENDAR_ONLY, "--dry-run"]);
    let stdout = String::from_utf8_lossy(&dry.stdout);
    assert!(dry.status.success(), "{stdout}");
    assert!(
        stdout.contains(&format!(
            "- {CALENDAR_ONLY}: syncs only its calendar, which a dry run or a mailbox does not \
             reach; skipped"
        )),
        "{stdout}"
    );
}

/// A calendar-only account with no runtime up (its store still being
/// created; here a daemon that starts none) has its calendar synced by the
/// pass itself, the report the same.
#[tokio::test]
async fn a_calendar_only_pass_with_no_runtime_syncs_the_calendar_itself() {
    let slice = Slice::start_seeded(
        false,
        &[("MAILYPOPPINS_DAEMON_FAKE_READY_AFTER_MS", "0".to_string())],
        calendar_only,
        Vec::new(),
    );
    let mut conn = slice.connect().await;
    let status = run_operation(&mut conn, "sync.quick", json!({"account": CALENDAR_ONLY})).await;
    let result = succeeded(&status);
    assert_eq!(result["calendar"]["calendars"], 2, "{result}");
    assert_eq!(result["calendar"]["upserts"], 2, "{result}");
    let listed = call(
        &mut conn,
        "calendar.list",
        json!({"account": CALENDAR_ONLY}),
    )
    .await;
    assert_eq!(listed["calendars"].as_array().unwrap().len(), 2, "{listed}");
}

/// A calendar-only account's `mp sync` whose calendar sync fails fails with
/// the calendar's own error, never as a success or a skip.
#[tokio::test]
async fn mp_sync_of_a_calendar_only_account_says_why_its_calendar_failed() {
    let slice = Slice::start_seeded(true, &[], calendar_only, Vec::new());
    let mut conn = slice.connect().await;
    until_ready(&mut conn, CALENDAR_ONLY).await;

    let status = run_operation(&mut conn, "sync.quick", json!({"account": CALENDAR_ONLY})).await;
    assert_eq!(status["state"], "failed", "{status}");
    let error = status["error"]["message"].as_str().unwrap_or_default();
    assert!(error.contains("sign-in lacks the"), "{status}");

    let out = slice
        .daemon
        .as_ref()
        .unwrap()
        .mp(&["sync", "-A", CALENDAR_ONLY]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains(&format!("\u{2717} {CALENDAR_ONLY}: "))
            && stderr.contains("sign-in lacks the"),
        "{stderr}"
    );
}

/// `message.invite` names the server event of an invitation mail on an
/// account with a backend, and adds nothing on one without.
#[tokio::test]
async fn message_invite_names_the_server_event() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let row = row_of(slice.root(), SERVER);
    let answer = call(
        &mut conn,
        "message.invite",
        json!({"account": SERVER, "row_id": row}),
    )
    .await;
    assert_eq!(answer["event_id"], "ev-meeting", "{answer}");
    // Remembered: the second answer is the same.
    let again = call(
        &mut conn,
        "message.invite",
        json!({"account": SERVER, "row_id": row}),
    )
    .await;
    assert_eq!(again["event_id"], "ev-meeting");

    let local = call(
        &mut conn,
        "message.invite",
        json!({"account": IMIP, "row_id": row_of(slice.root(), IMIP)}),
    )
    .await;
    assert!(local.get("event_id").is_none(), "{local}");
    assert_eq!(local["event"]["uid"], LOCAL_UID);
}

/// The zone a view is asked in places the all-day events: the holiday ends
/// at midnight seven days out, which in Los Angeles is seven or eight hours
/// into that day in UTC.
#[tokio::test]
async fn an_all_day_event_is_placed_in_the_viewers_zone() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let mut seen = Vec::new();
    for zone in ["UTC", "America/Los_Angeles"] {
        let answer = call(
            &mut conn,
            "calendar.view",
            json!({
                "start": day(7).to_rfc3339(),
                "end": (day(7) + Days::hours(6)).to_rfc3339(),
                "zone": zone,
                "accounts": [SERVER],
            }),
        )
        .await;
        assert_eq!(answer["zone"], zone);
        seen.push(ids(answer["events"].as_array().unwrap()));
    }
    assert_eq!(seen, [Vec::new(), vec![format!("{SERVER}/ev-holiday")]]);
}

// ---------------------------------------------------------------------------
// event.create (PERSO-255)
// ---------------------------------------------------------------------------

/// The writes the fake recorded, in order.
fn writes(slice: &Slice) -> Vec<RecordedWrite> {
    match std::fs::read_to_string(write_log(&slice.root().join("calendar.jsonl"))) {
        Ok(text) => text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// A Teams meeting with one attendee and a room, ten days out at 14:00 in
/// Berlin.
fn meeting_input() -> Value {
    json!({
        "summary": "Planning",
        "start": format!("{}T14:00", day(10).date_naive()),
        "duration": "1h",
        "zone": "Europe/Berlin",
        "location": "Room 1",
        "attendees": [
            {"email": "ada@example.com", "name": "Ada Lovelace"},
            {"email": "room-1@example.com", "role": "resource"},
        ],
        "online_meeting": true,
        "reminder": 10,
    })
}

/// A create answers its transaction id at once, reaches the fake with the
/// event resolved, settles with the server's event, which is in the cache
/// before the operation settles and stays there across a resync; a retry
/// with the same transaction id settles with the same event and calls the
/// server no more.
#[tokio::test]
async fn event_create_writes_through_and_a_retry_creates_nothing() {
    let slice = Slice::start();
    let mut watcher = slice.connect().await;
    call(&mut watcher, "state.bootstrap", json!({})).await;
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;

    let started = call(
        &mut conn,
        "event.create",
        json!({"account": SERVER, "event": meeting_input()}),
    )
    .await;
    let transaction_id = started["transaction_id"].as_str().unwrap().to_string();
    assert!(transaction_id.starts_with("mp-"), "{started}");
    let status = wait_for(&mut conn, "event.create", &started).await;
    let result = succeeded(&status).clone();
    assert_eq!(result["account"], SERVER);
    assert_eq!(result["transaction_id"], transaction_id.as_str());
    assert_eq!(
        result["invited"],
        json!(["ada@example.com", "room-1@example.com"])
    );
    let event = &result["event"];
    let id = event["id"].as_str().unwrap().to_string();
    assert_eq!(event["calendar"], "cal-main");
    assert_eq!(event["summary"], "Planning");
    assert_eq!(event["is_organizer"], true);
    assert_eq!(event["is_online_meeting"], true);
    assert_eq!(event["reminder"], 10);
    assert_eq!(event["time"]["zone"], "Europe/Berlin");
    assert_eq!(event["attendees"][1]["role"], "resource");

    let created = writes(&slice);
    assert!(
        matches!(created.as_slice(), [RecordedWrite::Create { transaction_id: t, .. }] if *t == transaction_id),
        "{created:?}"
    );
    let got = call(
        &mut conn,
        "event.get",
        json!({"account": SERVER, "event": id}),
    )
    .await;
    assert_eq!(got["event"]["summary"], "Planning");

    // A resync reads the server again, which still holds the event.
    rebuild(&mut conn, SERVER).await;
    let events = view(&mut conn, json!({"accounts": [SERVER]})).await;
    assert!(
        ids(&events).contains(&format!("{SERVER}/{id}")),
        "{events:?}"
    );

    // A retry settles with the cached event and calls the server no more.
    let before = writes(&slice).len();
    let retry = run_operation(
        &mut conn,
        "event.create",
        json!({"account": SERVER, "event": meeting_input(), "transaction_id": transaction_id}),
    )
    .await;
    assert_eq!(succeeded(&retry)["event"]["id"], id.as_str());
    assert_eq!(writes(&slice).len(), before);

    let start = Instant::now();
    let mut announced = false;
    while start.elapsed() < SETTLE_DEADLINE {
        let Some(notification) = within("state.event", watcher.next_notification()).await else {
            break;
        };
        if notification.params["kind"] == "calendar.changed" {
            announced = true;
            break;
        }
    }
    assert!(announced, "a client was told the calendar changed");
}

/// A retry whose fields changed since the first try made the event (its
/// settle lost, the event synced into the cache) patches that event with
/// the retry's fields instead of settling with the old ones: the summary
/// changes, and the location and the room the retry dropped are cleared.
#[tokio::test]
async fn event_create_retried_with_changes_patches_the_event_it_made() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let first = run_operation(
        &mut conn,
        "event.create",
        json!({"account": SERVER, "event": meeting_input(), "transaction_id": "tx-edited"}),
    )
    .await;
    let id = succeeded(&first)["event"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut edited = meeting_input();
    edited["summary"] = json!("Planning, moved");
    edited.as_object_mut().unwrap().remove("location");
    edited["attendees"] = json!([{"email": "ada@example.com", "name": "Ada Lovelace"}]);
    let retry = run_operation(
        &mut conn,
        "event.create",
        json!({"account": SERVER, "event": edited, "transaction_id": "tx-edited"}),
    )
    .await;
    let event = &succeeded(&retry)["event"];
    assert_eq!(event["id"], id.as_str());
    assert_eq!(event["summary"], "Planning, moved");
    assert!(event.get("location").is_none(), "{event}");
    assert_eq!(event["attendees"].as_array().unwrap().len(), 1, "{event}");

    let recorded = writes(&slice);
    let [RecordedWrite::Create { .. }, RecordedWrite::Update { event, patch, .. }] =
        recorded.as_slice()
    else {
        panic!("a create then a patch: {recorded:?}");
    };
    assert_eq!(event, &id);
    assert_eq!(patch.summary.as_deref(), Some("Planning, moved"));
    assert_eq!(patch.location, Some(None));

    let got = call(
        &mut conn,
        "event.get",
        json!({"account": SERVER, "event": id}),
    )
    .await;
    assert_eq!(got["event"]["summary"], "Planning, moved");
}

/// A retry that names another calendar is refused with the calendar that
/// holds the event, whose attendees are invited already: no server moves an
/// event for a create, and a second event would invite them twice. Two tries
/// that overlap, as when the first one's answer came late, are told apart
/// the same way.
#[tokio::test]
async fn event_create_retried_into_another_calendar_makes_no_second_event() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let mut input = meeting_input();
    input["online_meeting"] = json!(false);
    let create = |calendar: &str| {
        json!({"account": SERVER, "calendar": calendar, "event": input,
               "transaction_id": "tx-moved"})
    };
    let first = call(&mut conn, "event.create", create("cal-main")).await;
    let second = call(&mut conn, "event.create", create("cal-second")).await;
    let first = wait_for(&mut conn, "event.create", &first).await;
    let second = wait_for(&mut conn, "event.create", &second).await;

    assert_eq!(succeeded(&first)["event"]["calendar"], "cal-main");
    assert_eq!(second["state"], "failed", "{second}");
    let why = second["error"]["message"].as_str().unwrap_or_default();
    assert!(why.contains("is already in the calendar"), "{second}");
    assert_eq!(writes(&slice).len(), 1);
}

/// An all-day create of two days is the model's all-day range, the end the
/// day after the last, and lands in the calendar it names.
#[tokio::test]
async fn event_create_takes_an_all_day_range_and_a_calendar() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let first = day(12).date_naive();
    let last = day(13).date_naive();
    let status = run_operation(
        &mut conn,
        "event.create",
        json!({
            "account": SERVER,
            "calendar": "cal-second",
            "event": {"summary": "Away", "start": first.to_string(), "end": last.to_string(),
                      "zone": "Europe/Berlin", "show_as": "oof", "reminder": null},
        }),
    )
    .await;
    let event = &succeeded(&status)["event"];
    assert_eq!(event["calendar"], "cal-second");
    assert_eq!(
        event["time"],
        json!({"kind": "all-day", "start": first.to_string(), "end": day(14).date_naive().to_string()})
    );
    assert_eq!(event["show_as"], "oof");
    assert!(event.get("reminder").is_none(), "{event}");
    let recorded = writes(&slice);
    let RecordedWrite::Create { input, .. } = &recorded[0] else {
        panic!("{recorded:?}");
    };
    assert_eq!(input.zone.as_deref(), Some("Europe/Berlin"));
    assert_eq!(input.reminder, Some(None));
}

/// Every refusal comes before an operation: an account without a backend,
/// an event typed wrong, a calendar the account does not list, and a Teams
/// meeting on a calendar that offers none; nothing reaches the server.
#[tokio::test]
async fn event_create_refuses_before_an_operation_starts() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let refusal = |account: &str, event: Value, calendar: Option<&str>| {
        let mut params = json!({"account": account, "event": event});
        if let Some(calendar) = calendar {
            params["calendar"] = calendar.into();
        }
        params
    };
    let no_backend = call_err(
        &mut conn,
        "event.create",
        refusal(IMIP, meeting_input(), None),
    )
    .await;
    assert_eq!(no_backend.code, -32602);
    assert!(
        no_backend.message.contains("no calendar backend"),
        "{}",
        no_backend.message
    );

    let mut no_summary = meeting_input();
    no_summary["summary"] = " ".into();
    let bad = call_err(&mut conn, "event.create", refusal(SERVER, no_summary, None)).await;
    assert_eq!(
        (bad.code, bad.message.as_str()),
        (-32602, "An event needs a summary")
    );

    let mut no_end = meeting_input();
    no_end.as_object_mut().unwrap().remove("duration");
    let bad = call_err(&mut conn, "event.create", refusal(SERVER, no_end, None)).await;
    assert_eq!(bad.code, -32602, "{}", bad.message);

    let unknown = call_err(
        &mut conn,
        "event.create",
        refusal(SERVER, meeting_input(), Some("cal-nope")),
    )
    .await;
    assert!(
        unknown.message.contains("has no calendar cal-nope"),
        "{}",
        unknown.message
    );

    let no_teams = call_err(
        &mut conn,
        "event.create",
        refusal(SERVER, meeting_input(), Some("cal-second")),
    )
    .await;
    assert_eq!(
        (no_teams.code, no_teams.message.as_str()),
        (
            -32602,
            "The calendar Holidays of evoqs offers no Teams meetings (the mailbox has no Teams \
             licence)"
        )
    );
    assert!(writes(&slice).is_empty());
}

/// A sign-in without the calendar scope is the re-login prompt, before an
/// operation starts.
#[tokio::test]
async fn event_create_without_the_scope_is_the_relogin_prompt() {
    let slice = Slice::start_with(true, &[]);
    let mut conn = slice.connect().await;
    let refused = call_err(
        &mut conn,
        "event.create",
        json!({"account": SERVER, "event": meeting_input()}),
    )
    .await;
    assert_eq!(refused.code, -32603);
    assert_eq!(
        refused.message,
        format!("calendar needs a re-login (mp config oauth2-login -A {SERVER})")
    );
    assert!(writes(&slice).is_empty());
}

// ---------------------------------------------------------------------------
// event.update, event.cancel and event.delete (PERSO-255)
// ---------------------------------------------------------------------------

/// The events the change rows work on, beside the fixture's meeting (where
/// the user is an attendee) and holiday: a Teams meeting the user organizes
/// with one attendee, an event of the user's own with nobody invited, the
/// user's copy of a meeting its organizer cancelled, and the two occurrences
/// of the weekly series.
fn change_events() -> Vec<mailypoppins::calendar_model::Event> {
    use mailypoppins::calendar_model::{
        Attendee, AttendeeRole, EventTime, OnlineMeetingProvider, OwnResponse, Person,
        ResponseStatus,
    };
    use support::calendar_fixture::event;
    let berlin = |days, hour| EventTime::timed(at(days, hour), at(days, hour + 1), "Europe/Berlin");
    let mut own = event(
        "ev-own",
        "cal-main",
        "own@example.com",
        "Budget",
        berlin(8, 9).unwrap(),
    );
    own.is_organizer = true;
    own.own_response = OwnResponse::Organizer;
    own.location = Some("Room 1".into());
    own.reminder = Some(15);
    own.is_online_meeting = true;
    own.online_meeting_provider = Some(OnlineMeetingProvider::TeamsForBusiness);
    own.attendees = vec![Attendee {
        name: Some("Ada Lovelace".into()),
        email: "ada@example.com".into(),
        role: AttendeeRole::Required,
        status: ResponseStatus::Accepted,
        proposed_time: None,
    }];
    let mut solo = event(
        "ev-solo",
        "cal-second",
        "solo@example.com",
        "Dentist",
        berlin(9, 7).unwrap(),
    );
    solo.is_organizer = true;
    solo.own_response = OwnResponse::Organizer;
    let mut called_off = event(
        "ev-called-off",
        "cal-main",
        "called-off@example.com",
        "Canceled: Offsite",
        berlin(11, 9).unwrap(),
    );
    called_off.cancelled = true;
    called_off.organizer = Some(Person {
        name: None,
        email: "chair@tum.de".into(),
        sent_by: None,
    });
    called_off.own_response = OwnResponse::Accepted;
    [vec![own, solo, called_off], series_occurrences()].concat()
}

fn change_slice() -> Slice {
    Slice::start_seeded(false, &[], |_| (), change_events())
}

/// An update by the organizer answers an operation id, reaches the fake with
/// the fields it names only (the new start keeping the meeting's hour, the
/// location cleared), settles with the server's event, which the cache holds
/// before the operation settles, and is announced.
#[tokio::test]
async fn event_update_patches_the_fields_it_names_and_writes_through() {
    let slice = change_slice();
    let mut watcher = slice.connect().await;
    call(&mut watcher, "state.bootstrap", json!({})).await;
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;

    let start = format!("{}T15:00", day(8).date_naive());
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": SERVER, "event": "ev-own",
               "fields": {"start": start, "location": null, "reminder": 5}}),
    )
    .await;
    let result = succeeded(&status);
    assert_eq!(result["account"], SERVER);
    let event = &result["event"];
    assert_eq!(event["id"], "ev-own");
    assert_eq!(event["summary"], "Budget");
    assert!(event.get("location").is_none(), "{event}");
    assert_eq!(event["reminder"], 5);
    let wall = day(8).date_naive().and_hms_opt(15, 0, 0).unwrap();
    let expected = chrono::TimeZone::from_local_datetime(&chrono_tz::Europe::Berlin, &wall)
        .unwrap()
        .to_utc();
    let instant = |key: &str| {
        chrono::DateTime::parse_from_rfc3339(event["time"][key].as_str().unwrap())
            .unwrap()
            .to_utc()
    };
    assert_eq!(event["time"]["zone"], "Europe/Berlin");
    assert_eq!(instant("start"), expected);
    assert_eq!(instant("end"), expected + Days::hours(1));

    let recorded = writes(&slice);
    let [RecordedWrite::Update {
        calendar,
        event: id,
        patch,
    }] = recorded.as_slice()
    else {
        panic!("one update: {recorded:?}");
    };
    assert_eq!((calendar.as_str(), id.as_str()), ("cal-main", "ev-own"));
    assert!(patch.time.is_some());
    assert_eq!(patch.zone.as_deref(), Some("Europe/Berlin"));
    assert_eq!(patch.location, Some(None));
    assert_eq!(patch.reminder, Some(Some(5)));
    assert_eq!(patch.summary, None);
    assert_eq!(patch.body, None);
    assert_eq!(patch.attendees, None);

    let got = call(
        &mut conn,
        "event.get",
        json!({"account": SERVER, "event": "ev-own"}),
    )
    .await;
    assert_eq!(got["event"]["reminder"], 5);
    assert_eq!(got["event"]["time"], event["time"]);

    let start = Instant::now();
    let mut announced = false;
    while start.elapsed() < SETTLE_DEADLINE {
        let Some(notification) = within("state.event", watcher.next_notification()).await else {
            break;
        };
        if notification.params["kind"] == "calendar.changed" {
            announced = true;
            break;
        }
    }
    assert!(announced, "a client was told the calendar changed");
}

/// An attendee changes their own copy's reminder and show-as and nothing
/// else; every other refusal of an update comes before an operation, and
/// nothing refused reaches the server.
#[tokio::test]
async fn event_update_refuses_before_an_operation_starts() {
    let slice = change_slice();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let update = |account: &str, event: &str, fields: Value| json!({"account": account, "event": event, "fields": fields});
    let refused = |error: RpcError| {
        assert_eq!(error.code, -32602, "{}", error.message);
        error.message
    };

    let attendee = call_err(
        &mut conn,
        "event.update",
        update(SERVER, "ev-meeting", json!({"summary": "Mine now"})),
    )
    .await;
    assert_eq!(
        refused(attendee),
        "Only the organizer can change this event"
    );
    let own_copy = run_operation(
        &mut conn,
        "event.update",
        update(
            SERVER,
            "ev-meeting",
            json!({"reminder": null, "show_as": "free"}),
        ),
    )
    .await;
    assert_eq!(succeeded(&own_copy)["event"]["show_as"], "free");
    let before = writes(&slice).len();
    assert_eq!(before, 1);

    let cases = [
        (update(SERVER, "ev-own", json!({})), "Nothing to change"),
        (
            update(SERVER, "ev-own", json!({"online_meeting": false})),
            "stays a Teams meeting",
        ),
        (
            update(SERVER, "ev-own", json!({"body": "New agenda"})),
            "cannot be changed from mp yet",
        ),
        (
            update(SERVER, "ev-solo", json!({"online_meeting": true})),
            "offers no Teams meetings",
        ),
        (
            update(SERVER, "ev-series-1", json!({"summary": "Renamed"})),
            "is one occurrence of a series: name the scope",
        ),
        (
            update(SERVER, "ev-nope", json!({"summary": "Renamed"})),
            "has no event ev-nope",
        ),
        (
            update(SERVER, "imip:1", json!({"summary": "Renamed"})),
            "can only be answered",
        ),
        (
            update(IMIP, "ev-own", json!({"summary": "Renamed"})),
            "has no calendar backend",
        ),
        (
            update(SERVER, "ev-own", json!({"summary": " "})),
            "An event needs a summary",
        ),
    ];
    for (params, words) in cases {
        let message = refused(call_err(&mut conn, "event.update", params.clone()).await);
        assert!(message.contains(words), "{params}: {message}");
    }
    assert_eq!(writes(&slice).len(), before);
}

/// A cancel by the organizer tells the attendees with the comment, takes
/// the meeting out of the cache before it settles and names who was told;
/// an attendee's cancel and a cancel of an event that invites nobody are
/// refused before an operation starts.
#[tokio::test]
async fn event_cancel_tells_the_attendees_and_removes_the_meeting() {
    let slice = change_slice();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;

    for (event, words) in [
        ("ev-meeting", "Only the organizer can cancel Project review"),
        ("ev-solo", "Dentist invites nobody"),
        (
            "ev-series-2",
            "is one occurrence of a series: name the scope",
        ),
    ] {
        let error = call_err(
            &mut conn,
            "event.cancel",
            json!({"account": SERVER, "event": event}),
        )
        .await;
        assert_eq!(error.code, -32602);
        assert!(error.message.contains(words), "{}", error.message);
    }
    assert!(writes(&slice).is_empty());

    let status = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": SERVER, "event": "ev-own", "comment": "Postponed"}),
    )
    .await;
    assert_eq!(
        succeeded(&status),
        &json!({"account": SERVER, "event": "ev-own", "notified": ["ada@example.com"]})
    );
    assert_eq!(
        writes(&slice),
        [RecordedWrite::Cancel {
            event: "ev-own".into(),
            comment: Some("Postponed".into()),
        }]
    );
    let events = view(&mut conn, json!({"accounts": [SERVER]})).await;
    assert!(
        !ids(&events).contains(&format!("{SERVER}/ev-own")),
        "{events:?}"
    );

    // A retry, as a client whose operation vanished sends it, counts as done
    // with the first call's answer and reaches the server no more; a delete
    // of the cancelled meeting and a cancel of an id the cache never held
    // are still refused.
    let retry = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": SERVER, "event": "ev-own", "comment": "Postponed"}),
    )
    .await;
    assert_eq!(succeeded(&retry), succeeded(&status));
    assert_eq!(writes(&slice).len(), 1);
    for (method, event) in [("event.delete", "ev-own"), ("event.cancel", "ev-nope")] {
        let unknown = call_err(
            &mut conn,
            method,
            json!({"account": SERVER, "event": event}),
        )
        .await;
        assert_eq!(unknown.code, -32602);
        assert!(
            unknown.message.contains(&format!(
                "has no event {event} (cancelled or deleted already"
            )),
            "{method}: {}",
            unknown.message
        );
    }
    assert_eq!(writes(&slice).len(), 1);
}

/// A cancel or a delete of an event the cache still holds but the server
/// lost already (the daemon died after the server answered and before the
/// cache heard of it) reaches the server, whose "gone" counts as done, and
/// leaves the cache.
#[tokio::test]
async fn a_cancel_or_delete_the_server_lost_already_counts_as_done() {
    use mailypoppins::calendar_model::{
        Attendee, AttendeeRole, EventTime, OwnResponse, ResponseStatus,
    };
    let slice = change_slice();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let time = || EventTime::timed(at(12, 9), at(12, 10), "Europe/Berlin").unwrap();
    let mut meeting = support::calendar_fixture::event(
        "ev-lost-meeting",
        "cal-main",
        "lost-meeting@example.com",
        "Lost meeting",
        time(),
    );
    meeting.is_organizer = true;
    meeting.own_response = OwnResponse::Organizer;
    meeting.attendees = vec![Attendee {
        name: None,
        email: "ada@example.com".into(),
        role: AttendeeRole::Required,
        status: ResponseStatus::Accepted,
        proposed_time: None,
    }];
    let mut solo = support::calendar_fixture::event(
        "ev-lost-solo",
        "cal-main",
        "lost-solo@example.com",
        "Lost dentist",
        time(),
    );
    solo.is_organizer = true;
    solo.own_response = OwnResponse::Organizer;
    let store = read_fixture::store(slice.root(), SERVER);
    for event in [&meeting, &solo] {
        mailypoppins::store::calendar::upsert_event(&store, SERVER, event).unwrap();
    }

    let cancelled = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": SERVER, "event": "ev-lost-meeting"}),
    )
    .await;
    assert_eq!(
        succeeded(&cancelled),
        &json!({"account": SERVER, "event": "ev-lost-meeting", "notified": ["ada@example.com"]})
    );
    let deleted = run_operation(
        &mut conn,
        "event.delete",
        json!({"account": SERVER, "event": "ev-lost-solo"}),
    )
    .await;
    assert_eq!(
        succeeded(&deleted),
        &json!({"account": SERVER, "event": "ev-lost-solo"})
    );
    for id in ["ev-lost-meeting", "ev-lost-solo"] {
        assert_eq!(
            mailypoppins::store::calendar::get_event(&store, SERVER, id).unwrap(),
            None,
            "{id}"
        );
    }
}

/// A delete tells nobody: an event without attendees and the user's copy of
/// a cancelled meeting go, from the server and the cache; a live meeting is
/// refused, the organizer's with "cancel it" and an attendee's with
/// "decline it".
#[tokio::test]
async fn event_delete_removes_an_event_that_tells_nobody() {
    let slice = change_slice();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;

    for (event, words) in [
        ("ev-own", "Budget is a meeting with attendees; cancel it"),
        (
            "ev-meeting",
            "Project review is a meeting you were invited to; decline it",
        ),
    ] {
        let error = call_err(
            &mut conn,
            "event.delete",
            json!({"account": SERVER, "event": event}),
        )
        .await;
        assert_eq!(error.code, -32602);
        assert!(error.message.contains(words), "{}", error.message);
    }
    assert!(writes(&slice).is_empty());

    for event in ["ev-solo", "ev-called-off"] {
        let status = run_operation(
            &mut conn,
            "event.delete",
            json!({"account": SERVER, "event": event}),
        )
        .await;
        assert_eq!(
            succeeded(&status),
            &json!({"account": SERVER, "event": event})
        );
    }
    assert_eq!(
        writes(&slice),
        [
            RecordedWrite::Delete {
                event: "ev-solo".into()
            },
            RecordedWrite::Delete {
                event: "ev-called-off".into()
            },
        ]
    );
    let events = view(
        &mut conn,
        json!({"accounts": [SERVER], "include_hidden": true}),
    )
    .await;
    let listed = ids(&events);
    assert!(!listed.contains(&format!("{SERVER}/ev-solo")), "{listed:?}");
    assert!(
        !listed.contains(&format!("{SERVER}/ev-called-off")),
        "{listed:?}"
    );

    // A retry counts as done and reaches the server no more; a cancel of the
    // deleted event is still refused.
    let retry = run_operation(
        &mut conn,
        "event.delete",
        json!({"account": SERVER, "event": "ev-solo"}),
    )
    .await;
    assert_eq!(
        succeeded(&retry),
        &json!({"account": SERVER, "event": "ev-solo"})
    );
    assert_eq!(writes(&slice).len(), 2);
    let unknown = call_err(
        &mut conn,
        "event.cancel",
        json!({"account": SERVER, "event": "ev-solo"}),
    )
    .await;
    assert!(
        unknown.message.contains("has no event ev-solo"),
        "{}",
        unknown.message
    );
}

/// An update, a cancel or a delete of an event on a calendar that takes no
/// writes is refused before an operation starts, and nothing reaches the
/// server.
#[tokio::test]
async fn event_changes_on_a_read_only_calendar_are_refused() {
    let slice = change_slice();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let store = read_fixture::store(slice.root(), SERVER);
    let calendars: Vec<_> = mailypoppins::store::calendar::list_calendars(&store, SERVER)
        .unwrap()
        .into_iter()
        .map(|mut calendar| {
            calendar.can_edit = false;
            calendar
        })
        .collect();
    mailypoppins::store::calendar::upsert_calendars(&store, SERVER, &calendars).unwrap();

    for (method, params, name) in [
        (
            "event.update",
            json!({"account": SERVER, "event": "ev-own", "fields": {"reminder": 5}}),
            "Calendar",
        ),
        (
            "event.cancel",
            json!({"account": SERVER, "event": "ev-own", "comment": "Postponed"}),
            "Calendar",
        ),
        (
            "event.delete",
            json!({"account": SERVER, "event": "ev-solo"}),
            "Holidays",
        ),
    ] {
        let refused = call_err(&mut conn, method, params).await;
        assert_eq!(
            (refused.code, refused.message.as_str()),
            (
                -32602,
                format!("The calendar {name} of {SERVER} is read-only").as_str()
            ),
            "{method}"
        );
    }
    assert!(writes(&slice).is_empty());
    for id in ["ev-own", "ev-solo"] {
        assert!(
            mailypoppins::store::calendar::get_event(&store, SERVER, id)
                .unwrap()
                .is_some(),
            "{id} stays in the cache"
        );
    }
}

/// An update the server refuses fails the operation with the server's
/// error, and the cache keeps the event as it was.
#[tokio::test]
async fn an_update_the_server_refuses_leaves_the_cache_as_it_was() {
    use mailypoppins::calendar_model::{EventTime, OwnResponse};
    let slice = change_slice();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    // An event the cache holds and the server does not, which the fake
    // refuses to update as Graph answers 404.
    let mut lost = support::calendar_fixture::event(
        "ev-lost",
        "cal-main",
        "lost@example.com",
        "Lost review",
        EventTime::timed(at(12, 9), at(12, 10), "Europe/Berlin").unwrap(),
    );
    lost.is_organizer = true;
    lost.own_response = OwnResponse::Organizer;
    lost.reminder = Some(15);
    let store = read_fixture::store(slice.root(), SERVER);
    mailypoppins::store::calendar::upsert_event(&store, SERVER, &lost).unwrap();
    let before = call(
        &mut conn,
        "event.get",
        json!({"account": SERVER, "event": "ev-lost"}),
    )
    .await;

    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": SERVER, "event": "ev-lost",
               "fields": {"summary": "Found review", "reminder": 5}}),
    )
    .await;
    assert_eq!(status["state"], "failed", "{status}");
    let error = status["error"]["message"].as_str().unwrap_or_default();
    assert!(error.contains("no event with id ev-lost"), "{status}");
    assert!(writes(&slice).is_empty());

    let after = call(
        &mut conn,
        "event.get",
        json!({"account": SERVER, "event": "ev-lost"}),
    )
    .await;
    assert_eq!(after, before);
    assert_eq!(after["event"]["summary"], "Lost review");
    assert_eq!(after["event"]["reminder"], 15);
}

/// A sign-in without the calendar scope is the re-login prompt for every
/// change, before an operation starts.
#[tokio::test]
async fn event_changes_without_the_scope_are_the_relogin_prompt() {
    let slice = Slice::start_seeded(true, &[], |_| (), change_events());
    let mut conn = slice.connect().await;
    for (method, params) in [
        (
            "event.update",
            json!({"account": SERVER, "event": "ev-own", "fields": {"reminder": 5}}),
        ),
        (
            "event.cancel",
            json!({"account": SERVER, "event": "ev-own"}),
        ),
        (
            "event.delete",
            json!({"account": SERVER, "event": "ev-solo"}),
        ),
    ] {
        let refused = call_err(&mut conn, method, params).await;
        assert_eq!(refused.code, -32603, "{method}");
        assert_eq!(
            refused.message,
            format!("calendar needs a re-login (mp config oauth2-login -A {SERVER})")
        );
    }
    assert!(writes(&slice).is_empty());
}

// ---------------------------------------------------------------------------
// Recurrence and scopes (PERSO-255, slice 5)
// ---------------------------------------------------------------------------

/// An organizer's series of `count` weekly occurrences from `first` days
/// out at 08:00 UTC, inviting `attendees`, with its occurrences named as the
/// fake names the ones it expands: the master's id and their date.
fn own_series(
    id: &str,
    first: i64,
    count: u32,
    attendees: &[&str],
) -> (
    mailypoppins::calendar_backend::SeriesInfo,
    Vec<mailypoppins::calendar_model::Event>,
) {
    use mailypoppins::calendar_model::{
        Attendee, AttendeeRole, EventKind, EventTime, Frequency, OwnResponse, Recurrence,
        ResponseStatus,
    };
    let time = |days: i64| EventTime::timed(at(days, 8), at(days, 9), "Europe/Berlin").unwrap();
    let mut master = support::calendar_fixture::event(
        id,
        "cal-main",
        &format!("{id}@example.com"),
        "Standup",
        time(first),
    );
    master.kind = EventKind::SeriesMaster;
    master.is_organizer = true;
    master.own_response = OwnResponse::Organizer;
    master.attendees = attendees
        .iter()
        .map(|email| Attendee {
            name: None,
            email: email.to_string(),
            role: AttendeeRole::Required,
            status: ResponseStatus::Accepted,
            proposed_time: None,
        })
        .collect();
    let rule = Recurrence {
        frequency: Frequency::Weekly,
        interval: 1,
        weekdays: vec![mailypoppins::calendar_model::Weekday::of_date(
            day(first).date_naive(),
        )],
        day_of_month: None,
        week_index: None,
        month: None,
        first_day_of_week: None,
        start: Some(day(first).date_naive()),
        until: None,
        count: Some(count),
    };
    master.recurrence = Some(rule.describe());
    let occurrences = (0..i64::from(count))
        .map(|n| {
            let days = first + 7 * n;
            let mut occurrence = master.clone();
            occurrence.id = occurrence_id(id, days);
            occurrence.kind = EventKind::Occurrence;
            occurrence.series_master_id = Some(id.to_string());
            occurrence.time = time(days);
            occurrence.recurrence_id = Some(at(days, 8).to_rfc3339());
            occurrence
        })
        .collect();
    let series = mailypoppins::calendar_backend::SeriesInfo {
        master_id: id.into(),
        uid: format!("{id}@example.com"),
        recurrence: Some(rule),
        master: Some(Box::new(master)),
        zone: Some("Europe/Berlin".into()),
    };
    (series, occurrences)
}

/// The id of the occurrence of series `master` `days` out.
fn occurrence_id(master: &str, days: i64) -> String {
    format!("{master}-{}", day(days).date_naive().format("%Y%m%d"))
}

/// The change rows' fake plus two series the user organizes: a standup of
/// three weekly occurrences from ten days out inviting Ada, and a focus
/// block of two from twelve days out inviting nobody.
fn series_slice() -> Slice {
    let (standup, standups) = own_series("ev-standup", 10, 3, &["ada@example.com"]);
    let (focus, focuses) = own_series("ev-focus", 12, 2, &[]);
    Slice::start_spec(|log| {
        let events = [change_events(), standups, focuses].concat();
        let mut spec: Value = serde_json::from_str(&fake_spec_with(log, false, events)).unwrap();
        spec["series"].as_array_mut().unwrap().extend([
            serde_json::to_value(standup).unwrap(),
            serde_json::to_value(focus).unwrap(),
        ]);
        spec.to_string()
    })
}

/// The summary of each cached occurrence of `master`, by id.
async fn occurrences_of(conn: &mut Connection, master: &str) -> Vec<(String, String)> {
    let events = view(conn, json!({"accounts": [SERVER]})).await;
    let mut listed: Vec<(String, String)> = events
        .iter()
        .filter(|e| e["series_master_id"] == master)
        .map(|e| {
            (
                e["id"].as_str().unwrap().to_string(),
                e["summary"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    listed.sort();
    listed
}

/// A create with a rule reaches the fake with the rule read against the
/// start's day, settles with the series master, whose occurrences the sync
/// after it brings into the view; `event.get` answers the master with its
/// rule, and a retry of the transaction settles with the same series.
#[tokio::test]
async fn a_recurring_create_makes_a_series_the_sync_fills() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let mut input = meeting_input();
    input["recurrence"] = json!({"frequency": "weekly", "interval": 1, "count": 3});
    let status = run_operation(
        &mut conn,
        "event.create",
        json!({"account": SERVER, "event": input, "transaction_id": "tx-series"}),
    )
    .await;
    let event = succeeded(&status)["event"].clone();
    let weekday = mailypoppins::calendar_model::Weekday::of_date(day(10).date_naive());
    assert_eq!(event["kind"], "series-master", "{event}");
    assert_eq!(
        event["recurrence"],
        format!("Weekly on {} (3 times)", weekday.name())
    );
    let id = event["id"].as_str().unwrap().to_string();
    let recorded = writes(&slice);
    let [RecordedWrite::Create { input, .. }] = recorded.as_slice() else {
        panic!("one create: {recorded:?}");
    };
    let rule = input.recurrence.as_ref().unwrap();
    assert_eq!(rule.weekdays, [weekday]);
    assert_eq!(rule.start, Some(day(10).date_naive()));

    let listed = occurrences_of(&mut conn, &id).await;
    assert_eq!(listed.len(), 3, "{listed:?}");
    let got = call(
        &mut conn,
        "event.get",
        json!({"account": SERVER, "event": id}),
    )
    .await;
    assert_eq!(got["event"]["kind"], "series-master");
    assert_eq!(got["series"]["master_id"], id.as_str());
    assert_eq!(got["series"]["recurrence"]["count"], 3);

    let retry = run_operation(
        &mut conn,
        "event.create",
        json!({"account": SERVER, "event": meeting_input_with_rule(), "transaction_id": "tx-series"}),
    )
    .await;
    assert_eq!(succeeded(&retry)["event"]["id"], id.as_str());
    assert_eq!(writes(&slice).len(), 1);

    // A retry with a shorter rule patches the series, and the occurrence it
    // no longer places leaves the view.
    let mut shorter = meeting_input_with_rule();
    shorter["recurrence"]["count"] = 2.into();
    let patched = run_operation(
        &mut conn,
        "event.create",
        json!({"account": SERVER, "event": shorter, "transaction_id": "tx-series"}),
    )
    .await;
    assert_eq!(succeeded(&patched)["event"]["id"], id.as_str());
    assert_eq!(writes(&slice).len(), 2);
    let listed = occurrences_of(&mut conn, &id).await;
    assert_eq!(listed.len(), 2, "{listed:?}");
}

/// A retry that turned the repetition or the online meeting off is refused
/// and says so: nothing takes either back from the event the first try made,
/// and an answer of success would hide that it still repeats.
#[tokio::test]
async fn a_retry_that_drops_the_repetition_or_the_online_meeting_is_refused() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let mut offline = meeting_input();
    offline["online_meeting"] = false.into();
    for (tx, first, retry, why) in [
        (
            "tx-rule",
            meeting_input_with_rule(),
            meeting_input(),
            "repeating event",
        ),
        ("tx-teams", meeting_input(), offline, "online meeting"),
    ] {
        let made = run_operation(
            &mut conn,
            "event.create",
            json!({"account": SERVER, "event": first, "transaction_id": tx}),
        )
        .await;
        succeeded(&made);
        let before = writes(&slice).len();
        let status = run_operation(
            &mut conn,
            "event.create",
            json!({"account": SERVER, "event": retry, "transaction_id": tx}),
        )
        .await;
        assert_eq!(status["state"], "failed", "{tx}: {status}");
        let message = status["error"]["message"].as_str().unwrap_or_default();
        assert!(message.contains(why), "{tx}: {status}");
        assert_eq!(writes(&slice).len(), before, "{tx}: nothing was written");
    }
}

fn meeting_input_with_rule() -> Value {
    let mut input = meeting_input();
    input["recurrence"] = json!({"frequency": "weekly", "interval": 1, "count": 3});
    input
}

/// An occurrence's id needs its scope, and a scope that does not fit the
/// event is refused before an operation starts, as a rule outside the
/// series scope is; nothing refused reaches the server.
#[tokio::test]
async fn a_scope_that_does_not_fit_is_refused() {
    let slice = series_slice();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let first = occurrence_id("ev-standup", 10);
    let rule = json!({"frequency": "daily", "interval": 1});
    let cases = [
        (
            "event.update",
            json!({"event": first, "fields": {"summary": "Renamed"}}),
            "Standup is one occurrence of a series: name the scope, occurrence or series",
        ),
        ("event.cancel", json!({"event": first}), "name the scope"),
        (
            "event.delete",
            json!({"event": occurrence_id("ev-focus", 12)}),
            "name the scope",
        ),
        (
            "event.update",
            json!({"event": "ev-solo", "scope": "occurrence", "fields": {"summary": "x"}}),
            "Dentist is not an occurrence of a series",
        ),
        (
            "event.delete",
            json!({"event": "ev-solo", "scope": "series"}),
            "Dentist is not part of a series",
        ),
        (
            "event.update",
            json!({"event": "ev-standup", "scope": "occurrence", "fields": {"summary": "x"}}),
            "is a whole series",
        ),
        (
            "event.update",
            json!({"event": first, "scope": "occurrence", "fields": {"recurrence": rule}}),
            "An occurrence repeats by its series' rule",
        ),
        (
            "event.update",
            json!({"event": "ev-solo", "fields": {"recurrence": rule}}),
            "Dentist does not repeat",
        ),
        (
            "event.update",
            json!({"event": first, "scope": "following", "fields": {"summary": "x"}}),
            "use one of occurrence, series",
        ),
        (
            "event.update",
            json!({"event": first, "scope": "series",
                   "fields": {"recurrence": {"frequency": "weekly", "interval": 1, "count": 0}}}),
            "A series has 1 to 999 occurrences",
        ),
    ];
    for (method, mut params, words) in cases {
        params["account"] = SERVER.into();
        let error = call_err(&mut conn, method, params.clone()).await;
        assert_eq!(error.code, -32602, "{params}");
        assert!(error.message.contains(words), "{params}: {}", error.message);
    }
    assert!(writes(&slice).is_empty());
}

/// A change to one occurrence patches that occurrence, which becomes an
/// exception; a change to the series patches its master, reaches every
/// occurrence not changed apart and settles with the master; a new rule
/// resets the exception and ends the occurrences it no longer places, which
/// the server's delta never names and the baseline after the change drops.
#[tokio::test]
async fn an_occurrence_and_the_series_change_in_their_scope() {
    let slice = series_slice();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let [first, second, third] = [10, 17, 24].map(|days| occurrence_id("ev-standup", days));

    let moved = run_operation(
        &mut conn,
        "event.update",
        json!({"account": SERVER, "event": second, "scope": "occurrence",
               "fields": {"summary": "Standup, moved"}}),
    )
    .await;
    let result = succeeded(&moved);
    assert_eq!(result["scope"], "occurrence");
    assert_eq!(result["event"]["id"], second.as_str());
    assert_eq!(result["event"]["kind"], "exception");

    let renamed = run_operation(
        &mut conn,
        "event.update",
        json!({"account": SERVER, "event": first, "scope": "series",
               "fields": {"summary": "Daily standup"}}),
    )
    .await;
    let result = succeeded(&renamed);
    assert_eq!(result["scope"], "series");
    assert_eq!(result["event"]["id"], "ev-standup");
    assert_eq!(result["event"]["kind"], "series-master");
    assert_eq!(result["event"]["summary"], "Daily standup");
    assert_eq!(
        occurrences_of(&mut conn, "ev-standup").await,
        [
            (first.clone(), "Daily standup".to_string()),
            (second.clone(), "Standup, moved".to_string()),
            (third.clone(), "Daily standup".to_string()),
        ]
    );

    let reruled = run_operation(
        &mut conn,
        "event.update",
        json!({"account": SERVER, "event": "ev-standup", "scope": "series",
               "fields": {"recurrence": {"frequency": "weekly", "interval": 1, "count": 2}}}),
    )
    .await;
    assert_eq!(succeeded(&reruled)["event"]["recurrence"], {
        let weekday = mailypoppins::calendar_model::Weekday::of_date(day(10).date_naive());
        format!("Weekly on {} (2 times)", weekday.name())
    });
    assert_eq!(
        occurrences_of(&mut conn, "ev-standup").await,
        [
            (first.clone(), "Daily standup".to_string()),
            (second.clone(), "Daily standup".to_string()),
        ]
    );
    let got = call(
        &mut conn,
        "event.get",
        json!({"account": SERVER, "event": first}),
    )
    .await;
    assert_eq!(got["series"]["recurrence"]["count"], 2);

    let recorded = writes(&slice);
    let updated: Vec<&str> = recorded
        .iter()
        .map(|write| match write {
            RecordedWrite::Update { event, .. } => event.as_str(),
            other => panic!("only updates: {other:?}"),
        })
        .collect();
    assert_eq!(updated, [second.as_str(), "ev-standup", "ev-standup"]);
}

/// A cancel of one occurrence tells the attendees of it and takes it out of
/// the cache, the others staying; a cancel of the series cancels its master
/// and takes every occurrence and the series out; a retry in the same scope
/// counts as done, and one in another scope is refused.
#[tokio::test]
async fn an_occurrence_or_the_series_is_cancelled_in_its_scope() {
    let slice = series_slice();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let [first, second, third] = [10, 17, 24].map(|days| occurrence_id("ev-standup", days));

    let one = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": SERVER, "event": first, "scope": "occurrence", "comment": "Off"}),
    )
    .await;
    assert_eq!(
        succeeded(&one),
        &json!({"account": SERVER, "event": first, "notified": ["ada@example.com"],
                "scope": "occurrence"})
    );
    let listed: Vec<String> = occurrences_of(&mut conn, "ev-standup")
        .await
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(listed, [second.clone(), third.clone()]);

    let all = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": SERVER, "event": second, "scope": "series"}),
    )
    .await;
    let settled = json!({"account": SERVER, "event": second, "notified": ["ada@example.com"],
                         "scope": "series"});
    assert_eq!(succeeded(&all), &settled);
    assert!(occurrences_of(&mut conn, "ev-standup").await.is_empty());
    let gone = call_err(
        &mut conn,
        "event.get",
        json!({"account": SERVER, "event": "ev-standup"}),
    )
    .await;
    assert_eq!(gone.code, -32602);
    assert_eq!(
        writes(&slice),
        [
            RecordedWrite::Cancel {
                event: first.clone(),
                comment: Some("Off".into()),
            },
            RecordedWrite::Cancel {
                event: "ev-standup".into(),
                comment: None,
            },
        ]
    );

    let retry = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": SERVER, "event": second, "scope": "series"}),
    )
    .await;
    assert_eq!(succeeded(&retry), &settled);
    let other = call_err(
        &mut conn,
        "event.cancel",
        json!({"account": SERVER, "event": second, "scope": "occurrence"}),
    )
    .await;
    assert!(other.message.contains("has no event"), "{}", other.message);
    assert_eq!(writes(&slice).len(), 2);
}

/// A delete of one occurrence of a series that tells nobody takes it alone,
/// a delete of the series takes them all, and a series with attendees is
/// cancelled rather than deleted.
#[tokio::test]
async fn an_occurrence_or_the_series_is_deleted_in_its_scope() {
    let slice = series_slice();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let [first, second] = [12, 19].map(|days| occurrence_id("ev-focus", days));

    let refused = call_err(
        &mut conn,
        "event.delete",
        json!({"account": SERVER, "event": occurrence_id("ev-standup", 10), "scope": "series"}),
    )
    .await;
    assert!(refused.message.contains("cancel it"), "{}", refused.message);

    let one = run_operation(
        &mut conn,
        "event.delete",
        json!({"account": SERVER, "event": first, "scope": "occurrence"}),
    )
    .await;
    assert_eq!(
        succeeded(&one),
        &json!({"account": SERVER, "event": first, "scope": "occurrence"})
    );
    let listed: Vec<String> = occurrences_of(&mut conn, "ev-focus")
        .await
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(listed, std::slice::from_ref(&second));
    let all = run_operation(
        &mut conn,
        "event.delete",
        json!({"account": SERVER, "event": "ev-focus", "scope": "series"}),
    )
    .await;
    assert_eq!(
        succeeded(&all),
        &json!({"account": SERVER, "event": "ev-focus", "scope": "series"})
    );
    assert!(occurrences_of(&mut conn, "ev-focus").await.is_empty());
    assert_eq!(
        writes(&slice),
        [
            RecordedWrite::Delete { event: first },
            RecordedWrite::Delete {
                event: "ev-focus".into()
            },
        ]
    );
}

// ---------------------------------------------------------------------------
// Proposing a new time (PERSO-255)
// ---------------------------------------------------------------------------

/// The fixture's meeting, the change rows' events, and a meeting whose
/// organizer accepts no new times.
fn proposal_slice() -> Slice {
    use mailypoppins::calendar_model::{EventTime, OwnResponse, Person};
    let mut fixed = support::calendar_fixture::event(
        "ev-fixed",
        "cal-main",
        "fixed@example.com",
        "Board meeting",
        EventTime::timed(at(4, 9), at(4, 10), "Europe/Berlin").unwrap(),
    );
    fixed.organizer = Some(Person {
        name: None,
        email: "chair@tum.de".into(),
        sent_by: None,
    });
    fixed.own_response = OwnResponse::NeedsAction;
    fixed.allow_new_time_proposals = false;
    let mut events = change_events();
    events.push(fixed);
    Slice::start_seeded(false, &[], |_| (), events)
}

/// A tentative or a decline proposes a new time read in the zone it names,
/// keeping the meeting's length unless it names an end; the fake receives
/// the slot with the zone, the operation settles with the slot as UTC
/// instants, and a retry of the same answer sends the same proposal again,
/// since an answer sets the attendee's state to a value.
#[tokio::test]
async fn event_respond_proposes_a_new_time_with_a_tentative_or_a_decline() {
    let slice = proposal_slice();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let wall = |hour| format!("{}T{hour}:00", day(3).date_naive());
    let berlin = |hour: u32| {
        let wall = day(3).date_naive().and_hms_opt(hour, 0, 0).unwrap();
        chrono::TimeZone::from_local_datetime(&chrono_tz::Europe::Berlin, &wall)
            .unwrap()
            .to_utc()
    };
    let tentative = json!({
        "account": SERVER, "event": "ev-meeting", "response": "tentative",
        "comment": "Could we move it?",
        "proposed_time": {"start": wall(14), "zone": "Europe/Berlin"},
    });
    let first =
        succeeded(&run_operation(&mut conn, "event.respond", tentative.clone()).await).clone();
    assert_eq!(first["response"], "tentative");
    assert_eq!(first["delivered"], true);
    let rfc =
        |at: chrono::DateTime<chrono::Utc>| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    assert_eq!(
        first["proposed_time"],
        json!({"start": rfc(berlin(14)), "end": rfc(berlin(15))})
    );
    let again = succeeded(&run_operation(&mut conn, "event.respond", tentative).await).clone();
    assert_eq!(again, first, "a retry settles as the first answer did");

    let declined = run_operation(
        &mut conn,
        "event.respond",
        json!({
            "account": SERVER, "event": "ev-meeting", "response": "decline",
            "proposed_time": {"start": wall(16), "end": wall(18), "zone": "Europe/Berlin"},
        }),
    )
    .await;
    assert_eq!(
        succeeded(&declined)["proposed_time"]["end"],
        json!(rfc(berlin(18)))
    );

    let answers = slice.answers();
    assert_eq!(answers.len(), 3);
    let proposed = answers[0].proposed_time.as_ref().expect("a proposal");
    assert_eq!(proposed.zone, "Europe/Berlin");
    assert_eq!(proposed.slot.start, berlin(14));
    assert_eq!(proposed.slot.end, berlin(15));
    assert_eq!(answers[1], answers[0]);
    assert_eq!(answers[2].response, Response::Decline);
    assert_eq!(
        answers[2].proposed_time.as_ref().map(|p| p.slot.end),
        Some(berlin(18))
    );
}

/// A proposal is refused before an operation starts, and the server is
/// never called: with an accept, with the response not sent, on an
/// invitation mail's event, on a meeting the user organizes, on one whose
/// organizer accepts no new times, on a cancelled one, on an event the cache
/// does not hold, at the meeting's own time and at a time that does not
/// read.
#[tokio::test]
async fn a_proposed_time_is_refused_before_any_server_call() {
    let slice = proposal_slice();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let imip = format!("imip:{}", row_of(slice.root(), IMIP));
    let later = json!({"start": format!("{}T15:00", day(3).date_naive()), "zone": "UTC"});
    let refusal = |account: &str, event: &str, response: &str, extra: Value| {
        let mut params = json!({
            "account": account, "event": event, "response": response,
            "proposed_time": later,
        });
        if let (Some(params), Some(extra)) = (params.as_object_mut(), extra.as_object()) {
            params.extend(extra.clone());
        }
        params
    };
    let own_time = json!({"proposed_time": {
        "start": at(3, 9).to_rfc3339(), "end": at(3, 10).to_rfc3339(),
    }});
    for (params, sentence) in [
        (
            refusal(SERVER, "ev-meeting", "accept", json!({})),
            "with tentative or decline, not with accept",
        ),
        (
            refusal(
                SERVER,
                "ev-meeting",
                "tentative",
                json!({"send_response": false}),
            ),
            "needs send_response",
        ),
        (
            refusal(IMIP, &imip, "tentative", json!({})),
            "no iCalendar COUNTER",
        ),
        (
            refusal(SERVER, "ev-own", "decline", json!({})),
            "You organize Budget; change its time with event.update",
        ),
        (
            refusal(SERVER, "ev-fixed", "tentative", json!({})),
            "The organizer of Board meeting does not accept new time proposals",
        ),
        (
            refusal(SERVER, "ev-called-off", "decline", json!({})),
            "was cancelled by its organizer",
        ),
        (
            refusal(SERVER, "ev-nope", "tentative", json!({})),
            "has no event ev-nope to propose a new time for",
        ),
        (
            refusal(SERVER, "ev-meeting", "tentative", own_time),
            "Project review already takes place then",
        ),
        (
            refusal(
                SERVER,
                "ev-meeting",
                "tentative",
                json!({"proposed_time": {"start": "next week"}}),
            ),
            "next week",
        ),
    ] {
        let refused = call_err(&mut conn, "event.respond", params.clone()).await;
        assert_eq!(refused.code, -32602, "{params}");
        assert!(
            refused.message.contains(sentence),
            "{params}: {}",
            refused.message
        );
    }
    assert!(slice.answers().is_empty(), "no answer reached the server");
}

// ---------------------------------------------------------------------------
// The organizer's changes to an invitation mail (PERSO-204)
// ---------------------------------------------------------------------------

/// The slice with the account without a backend holding the sent copies of
/// two invitations it organised, on the fake SMTP and IMAP servers.
fn organised_slice() -> Slice {
    organised_slice_with(|_| ())
}

/// The same, the SMTP server answering the `RCPT` of each of `refused` with
/// its reply, for good: a `5xx` refuses the recipient, a `4xx` defers it.
fn organised_slice_refusing(refused: &[(&str, &str)]) -> Slice {
    organised_slice_with(|wire| {
        for (address, reply) in refused {
            refuse(wire, address, reply);
        }
    })
}

/// The same, with what `setup` makes of the servers.
fn organised_slice_with(setup: impl FnOnce(&WireServers)) -> Slice {
    Slice::start_wired(&[], support::calendar_fixture::seed_organised, setup)
}

/// The same, the SMTP server refusing every login with [`LOGIN_REFUSED`]:
/// the whole submission fails before any recipient takes the message, so
/// `send_durably` returns an error rather than a verdict per recipient, and
/// the outbox keeps the row queued with no attempt spent (PERSO-296). That
/// is the path `Reach::after`, `Reached::after` and `still_pending` read.
///
/// The refusal enters the account's login gate, so a later submission in
/// the same row (the cancellation of a dropped attendee) fails at once
/// without dialling, with the same error.
fn organised_slice_login_refused() -> Slice {
    organised_slice_with(|wire| {
        wire.smtp
            .answer(SmtpStep::Auth, Some(SmtpAnswer::reply(LOGIN_REFUSED)))
    })
}

/// The server's answer to a password it does not take.
const LOGIN_REFUSED: &str = "535 5.7.8 authentication failed";

/// The SMTP server answers `address`'s `RCPT` with `reply` for good: a `5xx`
/// refuses the recipient, a `4xx` defers it.
fn refuse(wire: &WireServers, address: &str, reply: &str) {
    wire.smtp
        .answer_for(address, SmtpStep::Rcpt, Some(SmtpAnswer::reply(reply)));
}

/// The SMTP server takes the message for `address` and hangs up before its
/// verdict, for the next `times` messages or, with `None`, for good: the
/// sender cannot know whether it arrived.
fn unconfirm(wire: &WireServers, address: &str, times: Option<usize>) {
    match times {
        Some(times) => {
            wire.smtp
                .answer_for_next(address, SmtpStep::Message, SmtpAnswer::HangUp, times)
        }
        None => wire
            .smtp
            .answer_for(address, SmtpStep::Message, Some(SmtpAnswer::HangUp)),
    }
}

/// The IMAP server refuses every APPEND, so no Sent copy is filed.
fn refuse_appends(wire: &WireServers) {
    wire.imap
        .refuse("APPEND", Some("NO [SERVERBUG] the Sent folder refused it"));
}

/// Every address the SMTP server was asked to deliver to, taken or not, in
/// order.
fn asked(wire: &WireServers) -> Vec<String> {
    wire.smtp
        .rcpts()
        .into_iter()
        .map(|rcpt| rcpt.address)
        .collect()
}

/// The `imip:` event of the invitation `uid` on `account`'s agenda.
async fn imip_event(conn: &mut Connection, account: &str, uid: &str) -> Value {
    view(conn, json!({"accounts": [account]}))
        .await
        .into_iter()
        .find(|event| event["uid"] == uid)
        .unwrap_or_else(|| panic!("{account} lists no event {uid}"))
}

/// The addresses the SMTP server took a message for and acknowledged, in
/// order.
fn told(wire: &WireServers) -> Vec<String> {
    wire.submissions()
        .into_iter()
        .filter(|(_, _, acknowledged)| *acknowledged)
        .map(|(_, address, _)| address)
        .collect()
}

/// An update of an invitation the account organised goes out as a new
/// version to the attendees it keeps and as a cancellation to the one it
/// drops, and the agenda shows the new version as soon as it settles.
#[tokio::test]
async fn event_update_resends_an_invitation_the_account_organised() {
    let slice = organised_slice();
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let id = own["id"].as_str().unwrap().to_string();
    assert_eq!(own["is_organizer"], true, "{own}");
    let update =
        |event: &str, fields: Value| json!({"account": IMIP, "event": event, "fields": fields});

    let received = imip_event(&mut conn, IMIP, LOCAL_UID).await["id"].clone();
    let received = received.as_str().unwrap();
    let forged = imip_event(&mut conn, IMIP, support::calendar_fixture::FORGED_UID).await;
    let cases = [
        (
            update(forged["id"].as_str().unwrap(), json!({"summary": "Moved"})),
            "was received in inbox",
        ),
        (
            update(received, json!({"summary": "Mine now"})),
            "can only be answered",
        ),
        (
            update(&id, json!({"reminder": 15})),
            "an invitation mail carries",
        ),
        (update(&id, json!({})), "Nothing to change"),
        (
            json!({"account": IMIP, "event": id, "scope": "series", "fields": {"summary": "x"}}),
            "is not part of a series",
        ),
        (
            update(&id, json!({"attendees": []})),
            "at least one attendee",
        ),
        (
            json!({"account": IMIP, "event": id, "scope": "", "fields": {"summary": "x"}}),
            "The scope is blank",
        ),
        (
            json!({"account": SERVER, "event": "ev-own", "scope": " ", "fields": {"summary": "x"}}),
            "The scope is blank",
        ),
    ];
    for (params, words) in cases {
        let error = call_err(&mut conn, "event.update", params.clone()).await;
        assert_eq!(error.code, -32602, "{params}: {}", error.message);
        assert!(error.message.contains(words), "{params}: {}", error.message);
    }
    assert!(told(slice.wire()).is_empty(), "a refusal sends nothing");

    let status = run_operation(
        &mut conn,
        "event.update",
        update(
            &id,
            json!({"location": "Room 1.01", "attendees": [{"email": "ada@example.com"}]}),
        ),
    )
    .await;
    let result = succeeded(&status);
    assert_eq!(result["account"], IMIP, "{result}");
    assert_eq!(result["event"]["location"], "Room 1.01", "{result}");
    assert_eq!(result["event"]["uid"], support::calendar_fixture::OWN_UID);
    assert!(result.get("scope").is_none(), "{result}");
    // The update first, then the cancellation of the attendee it drops.
    assert_eq!(told(slice.wire()), ["ada@example.com", "bob@example.com"]);
    assert!(result.get("refused").is_none(), "{result}");

    let now = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(now["location"], "Room 1.01", "{now}");
    assert_eq!(now["cancelled"], false, "{now}");
    assert_eq!(now["is_organizer"], true, "{now}");
    let emails: Vec<&str> = now["attendees"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["email"].as_str().unwrap())
        .collect();
    assert_eq!(emails, ["ada@example.com"]);
    assert_eq!(
        result["event"]["id"], now["id"],
        "the result names the new version"
    );
}

/// A cancellation of an invitation the account organised tells every
/// attendee and tombstones it on the agenda; one occurrence of a series is
/// cancelled on its own, the series staying live.
#[tokio::test]
async fn event_cancel_tells_the_attendees_of_an_invitation_the_account_organised() {
    let slice = organised_slice();
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let id = own["id"].as_str().unwrap().to_string();
    let series = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_SERIES_UID).await;
    let series_id = series["id"].as_str().unwrap().to_string();
    let received = imip_event(&mut conn, IMIP, LOCAL_UID).await["id"].clone();
    let forged = imip_event(&mut conn, IMIP, support::calendar_fixture::FORGED_UID).await;
    assert_eq!(forged["is_organizer"], false, "{forged}");
    let occurrence = (at(13, 8)).format("%Y-%m-%dT%H:%M:%SZ").to_string();

    let cases = [
        (
            json!({"account": IMIP, "event": forged["id"]}),
            "was received in inbox",
        ),
        (
            json!({"account": IMIP, "event": received}),
            "can only be answered",
        ),
        (
            json!({"account": IMIP, "event": id, "occurrence": occurrence}),
            "does not repeat",
        ),
        (
            json!({"account": IMIP, "event": series_id, "scope": "occurrence"}),
            "name the occurrence",
        ),
        (
            json!({"account": IMIP, "event": series_id, "occurrence": at(13, 9).to_rfc3339()}),
            "is not an occurrence of Weekly planning",
        ),
        // The next day at the series' time of day, and a week past its
        // four occurrences.
        (
            json!({"account": IMIP, "event": series_id, "occurrence": at(14, 8).to_rfc3339()}),
            "is not an occurrence of Weekly planning",
        ),
        (
            json!({"account": IMIP, "event": series_id, "occurrence": at(34, 8).to_rfc3339()}),
            "is not an occurrence of Weekly planning",
        ),
        // A blank occurrence or scope names nothing, and is never read as
        // the whole series.
        (
            json!({"account": IMIP, "event": series_id, "occurrence": ""}),
            "name the occurrence",
        ),
        (
            json!({"account": IMIP, "event": series_id, "occurrence": "  "}),
            "name the occurrence",
        ),
        (
            json!({"account": IMIP, "event": id, "occurrence": " "}),
            "name the occurrence",
        ),
        (
            json!({"account": IMIP, "event": series_id, "scope": " "}),
            "The scope is blank",
        ),
        (
            json!({"account": SERVER, "event": "ev-own", "scope": ""}),
            "The scope is blank",
        ),
        (
            json!({"account": SERVER, "event": "ev-own", "occurrence": occurrence}),
            "an invitation mail's series",
        ),
    ];
    for (params, words) in cases {
        let error = call_err(&mut conn, "event.cancel", params.clone()).await;
        assert_eq!(error.code, -32602, "{params}: {}", error.message);
        assert!(error.message.contains(words), "{params}: {}", error.message);
    }
    let delete = call_err(
        &mut conn,
        "event.delete",
        json!({"account": IMIP, "event": id}),
    )
    .await;
    assert!(
        delete
            .message
            .contains("its organizer cancels it (event.cancel)"),
        "{}",
        delete.message
    );
    assert!(told(slice.wire()).is_empty(), "a refusal sends nothing");

    let status = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": id, "comment": "Numbers not in yet"}),
    )
    .await;
    assert_eq!(
        succeeded(&status),
        &json!({"account": IMIP, "event": id, "notified": ["ada@example.com", "bob@example.com"]})
    );
    let now = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(
        now["cancelled"], true,
        "the organizer's own copy is tombstoned: {now}"
    );
    let again = call_err(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": now["id"]}),
    )
    .await;
    assert!(
        again.message.contains("cancelled already"),
        "{}",
        again.message
    );

    let status = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": series_id, "occurrence": occurrence}),
    )
    .await;
    assert_eq!(
        succeeded(&status),
        &json!({"account": IMIP, "event": series_id, "notified": ["ada@example.com"],
                "scope": "occurrence"})
    );
    let after = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_SERIES_UID).await;
    assert_eq!(after["cancelled"], false, "the series lives on: {after}");
    // The occurrence cancelled is no longer one to cancel.
    let twice = call_err(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": series_id, "occurrence": occurrence}),
    )
    .await;
    assert!(
        twice.message.contains("is cancelled already"),
        "{}",
        twice.message
    );
    let store = read_fixture::store(slice.root(), IMIP);
    let blobs = mailypoppins::store::BlobStore::new(
        send_fixture::account_dir(slice.root(), IMIP).join("blobs"),
    );
    let cancels: Vec<(String, Option<String>)> =
        mailypoppins::reconcile::load_invites(&store, &blobs, IMIP)
            .into_iter()
            .filter(|invite| invite.method() == "CANCEL")
            .map(|invite| {
                (
                    invite.uid().unwrap().to_string(),
                    invite.recurrence_id().map(str::to_string),
                )
            })
            .collect();
    assert!(
        cancels.contains(&(
            support::calendar_fixture::OWN_SERIES_UID.to_string(),
            Some(occurrence.clone())
        )),
        "{cancels:?}"
    );
}

/// The `UID` of an invitation the account organised with no attendee but
/// its own address (PERSO-389).
const SOLO_UID: &str = "focus-time@example.com";

/// The sent copy of [`SOLO_UID`], as the server's Sent folder holds it: a
/// `REQUEST` whose only attendee is the organizer, the account itself.
fn solo_invitation() -> Vec<u8> {
    let start = support::calendar_fixture::ics_time(at(8, 9));
    let end = support::calendar_fixture::ics_time(at(8, 10));
    format!(
        "From: Perso <perso@example.com>\r\nTo: perso@example.com\r\nSubject: Focus time\r\n\
         Date: Mon, 6 Jul 2026 10:00:00 +0200\r\nMessage-ID: <focus-time@example.com>\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/calendar; method=REQUEST; charset=UTF-8\r\n\r\n\
         BEGIN:VCALENDAR\r\nPRODID:-//mailypoppins//calendar slice//EN\r\nVERSION:2.0\r\n\
         METHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:{SOLO_UID}\r\nSEQUENCE:0\r\n\
         DTSTAMP:20260101T000000Z\r\nSUMMARY:Focus time\r\nDTSTART:{start}\r\nDTEND:{end}\r\n\
         ORGANIZER:mailto:perso@example.com\r\n\
         ATTENDEE;PARTSTAT=ACCEPTED:mailto:perso@example.com\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
    .into_bytes()
}

/// A sync pass of `IMIP`, which has to succeed.
async fn sync_imip(conn: &mut Connection) {
    let status = run_operation(conn, "sync.full", json!({"account": IMIP})).await;
    succeeded(&status);
}

/// A cancellation of an invitation whose only attendee is the account
/// itself tells nobody, so it sends no mail, says so, and tombstones the
/// event on the agenda through the cancellation's own Sent copy, which a
/// later sync pass and a restart of the daemon keep (PERSO-389).
#[tokio::test]
async fn event_cancel_of_an_invitation_only_to_its_organizer_sends_nothing() {
    // Above the UIDs the fixture seeded the store's Sent copies under, so
    // the sync pass fetches it rather than taking it for one held already.
    let mut slice = organised_slice_with(|wire| {
        wire.imap.set_mail(
            support::wire_fixture::SENT,
            12,
            vec![(3, solo_invitation())],
        );
    });
    let mut conn = slice.connect().await;
    sync_imip(&mut conn).await;
    let solo = imip_event(&mut conn, IMIP, SOLO_UID).await;
    assert_eq!(solo["is_organizer"], true, "{solo}");
    assert_eq!(solo["cancelled"], false, "{solo}");
    let id = solo["id"].as_str().unwrap().to_string();

    let status = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": id}),
    )
    .await;
    assert_eq!(
        succeeded(&status),
        &json!({"account": IMIP, "event": id, "notified": [], "nobody_invited": true})
    );
    assert!(asked(slice.wire()).is_empty(), "{:?}", asked(slice.wire()));
    assert!(outbox_rows(&mut conn, "pending_send").await.is_empty());
    assert!(outbox_rows(&mut conn, "failed").await.is_empty());
    let now = imip_event(&mut conn, IMIP, SOLO_UID).await;
    assert_eq!(now["cancelled"], true, "{now}");

    sync_imip(&mut conn).await;
    let synced = imip_event(&mut conn, IMIP, SOLO_UID).await;
    assert_eq!(synced["cancelled"], true, "after a sync pass: {synced}");
    // The cancellation's copy reached the server's Sent folder, beside the
    // invitation, and nothing was submitted.
    let cancels = slice
        .wire()
        .imap
        .contents(support::wire_fixture::SENT)
        .into_iter()
        .filter(|held| held.message_id != "<focus-time@example.com>")
        .count();
    assert_eq!(cancels, 1, "the cancellation is filed in Sent once");
    assert!(slice.wire().submissions().is_empty());

    drop(conn);
    slice.daemon.take().expect("the daemon runs").stop();
    slice.daemon = Some(DaemonFixture::start_with(slice.root(), None, &[]));
    let mut conn = slice.connect().await;
    sync_imip(&mut conn).await;
    let restarted = imip_event(&mut conn, IMIP, SOLO_UID).await;
    assert_eq!(restarted["cancelled"], true, "after a restart: {restarted}");
    let again = call_err(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": restarted["id"]}),
    )
    .await;
    assert!(
        again.message.contains("cancelled already"),
        "{}",
        again.message
    );
}

/// [`organised_slice_with`] holding [`solo_invitation`] in the server's
/// Sent folder, with what `tweak` makes of [`IMIP`]'s configuration once it
/// is wired to the fake servers and before the daemon reads it.
fn solo_slice(tweak: impl FnOnce(&mut toml::Table)) -> Slice {
    let tmp = tempfile::tempdir().unwrap();
    seed(tmp.path());
    support::calendar_fixture::seed_organised(tmp.path());
    let wire = WireServers::start();
    wire.wire(tmp.path(), IMIP);
    let path = tmp.path().join("config.toml");
    let mut config: toml::Table = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    let account = config["accounts"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .filter_map(toml::Value::as_table_mut)
        .find(|table| table["name"].as_str() == Some(IMIP))
        .unwrap();
    tweak(account);
    std::fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let spec = fake_spec_with(&tmp.path().join("calendar.jsonl"), false, Vec::new());
    let daemon = DaemonFixture::start_with(tmp.path(), None, &[(FAKE_CALENDAR_ENV, &spec)]);
    wire.await_startup_drain(tmp.path(), IMIP);
    // Above the UIDs the fixture seeded the store's Sent copies under, as in
    // `event_cancel_of_an_invitation_only_to_its_organizer_sends_nothing`.
    wire.imap.set_mail(
        support::wire_fixture::SENT,
        12,
        vec![(3, solo_invitation())],
    );
    Slice {
        tmp,
        daemon: Some(daemon),
        wire: Some(wire),
    }
}

/// Cancel [`SOLO_UID`] on `slice`, then check that it reads cancelled after
/// a sync pass, after a restart of the daemon and after a store rebuild,
/// that nothing was submitted, and that the server's Sent folder holds
/// `server_copies` copies of the cancellation (PERSO-389).
async fn solo_cancel_holds(mut slice: Slice, server_copies: usize) {
    let mut conn = slice.connect().await;
    sync_imip(&mut conn).await;
    let solo = imip_event(&mut conn, IMIP, SOLO_UID).await;
    assert_eq!(solo["cancelled"], false, "{solo}");
    let status = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": solo["id"]}),
    )
    .await;
    assert_eq!(succeeded(&status)["nobody_invited"], true, "{status}");
    sync_imip(&mut conn).await;
    let synced = imip_event(&mut conn, IMIP, SOLO_UID).await;
    assert_eq!(synced["cancelled"], true, "after a sync pass: {synced}");

    drop(conn);
    slice.daemon.take().expect("the daemon runs").stop();
    slice.daemon = Some(DaemonFixture::start_with(slice.root(), None, &[]));
    let mut conn = slice.connect().await;
    sync_imip(&mut conn).await;
    let restarted = imip_event(&mut conn, IMIP, SOLO_UID).await;
    assert_eq!(restarted["cancelled"], true, "after a restart: {restarted}");

    drop(conn);
    slice.daemon.take().expect("the daemon runs").stop();
    {
        let store = read_fixture::store(slice.root(), IMIP);
        mailypoppins::store::schema::set_meta(
            store.conn(),
            mailypoppins::store::schema::META_SCHEMA_VERSION,
            "99",
        )
        .unwrap();
    }
    slice.daemon = Some(DaemonFixture::start_with(slice.root(), None, &[]));
    let mut conn = slice.connect().await;
    sync_imip(&mut conn).await;
    let rebuilt = imip_event(&mut conn, IMIP, SOLO_UID).await;
    assert_eq!(
        rebuilt["cancelled"], true,
        "after a store rebuild: {rebuilt}"
    );
    sync_imip(&mut conn).await;
    let resynced = imip_event(&mut conn, IMIP, SOLO_UID).await;
    assert_eq!(resynced["cancelled"], true, "after a sync pass: {resynced}");

    assert!(asked(slice.wire()).is_empty(), "{:?}", asked(slice.wire()));
    assert!(slice.wire().submissions().is_empty());
    let cancels = slice
        .wire()
        .imap
        .contents(support::wire_fixture::SENT)
        .into_iter()
        .filter(|held| held.message_id != "<focus-time@example.com>")
        .count();
    assert_eq!(cancels, server_copies, "copies of the cancellation in Sent");
}

/// On an account whose server files its own copy of what it submits
/// (Gmail, here told by its SMTP host), the cancellation of an invitation
/// nobody else was invited to is APPENDed to the server's Sent folder all
/// the same, since nothing was submitted: it stays cancelled through a sync
/// pass, a restart and a store rebuild (PERSO-389).
#[tokio::test]
async fn a_solo_cancel_on_a_server_that_files_its_own_sent_copy_survives_a_rebuild() {
    let slice = solo_slice(|account| {
        account["smtp"]
            .as_table_mut()
            .unwrap()
            .insert("host".into(), "smtp.gmail.com".into());
    });
    solo_cancel_holds(slice, 1).await;
}

/// On an account set to `save_to_sent = "never"`, the cancellation of an
/// invitation nobody else was invited to never reaches the server's Sent
/// folder, yet it stays cancelled through a sync pass, a restart and a
/// store rebuild (PERSO-389).
#[tokio::test]
async fn a_solo_cancel_on_an_account_that_never_files_in_sent_survives_a_rebuild() {
    let slice = solo_slice(|account| {
        account.insert("save_to_sent".into(), "never".into());
    });
    solo_cancel_holds(slice, 0).await;
}

/// An update that leaves the account as the invitation's only attendee
/// makes it one to cancel without mail, as one sent to nobody else is
/// (PERSO-389).
#[tokio::test]
async fn event_cancel_after_an_update_dropped_every_other_attendee_sends_nothing() {
    let slice = organised_slice();
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let update = json!({"account": IMIP, "event": own["id"],
                        "fields": {"attendees": [{"email": "perso@example.com"}]}});
    let status = run_operation(&mut conn, "event.update", update).await;
    succeeded(&status);
    let updated = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(updated["cancelled"], false, "{updated}");
    let before = asked(slice.wire()).len();

    let status = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": updated["id"]}),
    )
    .await;
    assert_eq!(
        succeeded(&status),
        &json!({"account": IMIP, "event": updated["id"], "notified": [], "nobody_invited": true})
    );
    assert_eq!(
        asked(slice.wire()).len(),
        before,
        "the cancel sends nothing"
    );
    let now = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(now["cancelled"], true, "{now}");
}

/// An update that drops an attendee and reaches none of the attendees it
/// keeps fails, sends the dropped one no cancellation, and leaves the
/// organizer's meeting live and changeable.
#[tokio::test]
async fn an_update_nobody_received_cancels_nobody() {
    let slice = organised_slice_refusing(&[("ada@example.com", "550 no such user")]);
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let id = own["id"].as_str().unwrap().to_string();
    let update = json!({"account": IMIP, "event": id,
                        "fields": {"attendees": [{"email": "ada@example.com"}]}});

    for _ in 0..2 {
        let status = run_operation(&mut conn, "event.update", update.clone()).await;
        assert_eq!(status["state"], "failed", "{status}");
        let error = status["error"]["message"].as_str().unwrap_or_default();
        assert!(
            error.contains("No attendee accepted")
                && error.contains("ada@example.com (550 no such user)"),
            "{status}"
        );
        assert_eq!(
            asked(slice.wire())
                .iter()
                .filter(|a| *a == "bob@example.com")
                .count(),
            0,
            "the dropped attendee is told nothing"
        );
        let now = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
        assert_eq!(now["cancelled"], false, "{now}");
        assert_eq!(now["id"], own["id"], "the old version stands: {now}");
    }
}

/// An update the server defers for every attendee it keeps waits in the
/// outbox and goes out on a later pass, so the attendee it drops is told
/// now: the operation fails saying the update is still queued, and the
/// organizer's meeting stays live, the cancellation of Bob naming only
/// some of its attendees.
#[tokio::test]
async fn an_update_the_server_defers_still_cancels_the_attendee_it_drops() {
    let slice = organised_slice_refusing(&[("ada@example.com", "451 4.7.1 try again later")]);
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"],
               "fields": {"attendees": [{"email": "ada@example.com"}]}}),
    )
    .await;
    assert_eq!(status["state"], "failed", "{status}");
    let error = status["error"]["message"].as_str().unwrap_or_default();
    assert!(
        error.contains("ada@example.com (451 4.7.1 try again later)")
            && error.contains("waits in the outbox")
            && error.contains("told bob@example.com")
            && !error.contains("nothing else was sent"),
        "{status}"
    );
    assert_eq!(
        told(slice.wire()),
        ["bob@example.com"],
        "the dropped attendee is told"
    );

    let outbox = call(&mut conn, "send.outbox_list", json!({"account": IMIP})).await;
    let queued: Vec<&Value> = outbox["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["state"] == "pending_send")
        .collect();
    assert_eq!(
        queued.len(),
        1,
        "the update waits for a later pass: {outbox}"
    );

    let now = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(now["cancelled"], false, "{now}");
    assert_eq!(now["id"], own["id"], "the old version stands: {now}");
}

/// An update the transport fails before any attendee could take it (the
/// server refuses the login) stays queued for a later pass, so the
/// cancellation of the attendee it drops is queued beside it rather than
/// never sent: both read their row after the error (`Reach::after`,
/// `Reached::after`), never a verdict per recipient.
#[tokio::test]
async fn an_update_the_transport_fails_queues_the_cancellation_beside_it() {
    let slice = organised_slice_login_refused();
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"],
               "fields": {"attendees": [{"email": "ada@example.com"}]}}),
    )
    .await;
    let error = queued_whole(&status);
    // The cancellation's error is the one its submission failed with, the
    // refused login and the gate's hold, not a reply to a recipient.
    assert!(
        error.contains(
            "the cancellation to the attendees it drops waits in the outbox for \
             bob@example.com (not sent, the message waits in the outbox: the server rejected the \
             SMTP password"
        ) && error.contains("(the server refused this password earlier")
            && !error.contains("was not taken")
            && !error.contains("is parked"),
        "{status}"
    );

    let outbox = call(&mut conn, "send.outbox_list", json!({"account": IMIP})).await;
    let queued = outbox["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["state"] == "pending_send")
        .count();
    assert_eq!(queued, 2, "the update and the cancellation wait: {outbox}");
    let now = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(now["cancelled"], false, "{now}");
}

/// An update the server defers for one attendee it keeps and refuses for
/// good for the other waits in the outbox for the first alone: the failure
/// names the second as refused for good, never as waiting.
#[tokio::test]
async fn an_update_deferred_for_one_and_refused_for_another_says_which_waits() {
    let slice = organised_slice_refusing(&[
        ("ada@example.com", "451 4.7.1 try again later"),
        ("cy@example.com", "550 no such user"),
    ]);
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"], "fields": {"attendees": [
            {"email": "ada@example.com"}, {"email": "cy@example.com"}]}}),
    )
    .await;
    assert_eq!(status["state"], "failed", "{status}");
    let error = status["error"]["message"].as_str().unwrap_or_default();
    assert!(
        error.contains(
            "No attendee has the message yet: the server did not take it for ada@example.com \
             (451 4.7.1 try again later); it waits in the outbox"
        ) && error.contains(
            "the server refused it for good for cy@example.com (550 no such user), who will \
             not get it"
        ) && error.contains("told bob@example.com"),
        "{status}"
    );
}

/// The failure of a change whose whole submission failed before any
/// recipient took it (the login refused, [`organised_slice_login_refused`]),
/// which the outbox keeps queued: the reason is the submission's error,
/// read through the change's row (`Reach::after`), and names no recipient,
/// as a reply to each recipient (`Reach::of`) would. Answers the message.
fn queued_whole(status: &Value) -> &str {
    assert_eq!(status["state"], "failed", "{status}");
    let error = status["error"]["message"].as_str().unwrap_or_default();
    assert!(
        error.starts_with(
            "No attendee has the message yet: not sent, the message waits in the outbox: the \
             server rejected the SMTP password; set it with mp config set-password -A perso \
             smtp: SMTP login failed: 535 5.7.8 authentication failed; it \
             waits in the outbox and goes out on its own, so do not send the change again"
        ) && !error.contains("the server did not take it for"),
        "{status}"
    );
    error
}

/// The outbox rows of `IMIP` in `state`, as `send.outbox_list` lists them.
async fn outbox_rows(conn: &mut Connection, state: &str) -> Vec<Value> {
    let outbox = call(conn, "send.outbox_list", json!({"account": IMIP})).await;
    outbox["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["state"] == state)
        .cloned()
        .collect()
}

/// The refusal of `method` with `params`, which must name the change that
/// waits in the outbox and never read the meeting as cancelled.
async fn refused_while_queued(conn: &mut Connection, method: &str, params: Value) -> String {
    let refused = call_err(conn, method, params.clone()).await;
    assert_eq!(refused.code, -32602, "{params}: {}", refused.message);
    assert!(
        refused
            .message
            .contains("has an earlier change waiting in the outbox")
            && !refused.message.contains("cancelled already"),
        "{params}: {}",
        refused.message
    );
    refused.message
}

/// An update the server defers, whose cancellation of the attendee it
/// drops it defers too, says both wait in the outbox: the cancellation's
/// row stays pending for a later pass, so it was not refused.
#[tokio::test]
async fn a_deferred_cancellation_of_a_dropped_attendee_waits_in_the_outbox() {
    let slice = organised_slice_refusing(&[
        ("ada@example.com", "451 4.7.1 try again later"),
        ("bob@example.com", "451 4.7.1 try again later"),
    ]);
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"],
               "fields": {"attendees": [{"email": "ada@example.com"}]}}),
    )
    .await;
    assert_eq!(status["state"], "failed", "{status}");
    let error = status["error"]["message"].as_str().unwrap_or_default();
    assert!(
        error.contains(
            "the cancellation to the attendees it drops waits in the outbox for \
             bob@example.com (451 4.7.1 try again later)"
        ) && !error.contains("was not taken"),
        "{status}"
    );
    assert_eq!(outbox_rows(&mut conn, "pending_send").await.len(), 2);
}

/// An update that replaces every attendee and the server defers cancels
/// the old ones at once and leaves the organizer's meeting live; a change
/// made before the update goes out would be built on the old version (a
/// cancellation of Ada and Bob alone, while Carol later gets a meeting
/// nothing cancels), so both changes are refused until it has, naming the
/// row and the way out.
#[tokio::test]
async fn a_change_waits_for_a_deferred_update_that_replaced_every_attendee() {
    let slice = organised_slice_refusing(&[("carol@example.com", "451 4.7.1 try again later")]);
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let replace = json!({"account": IMIP, "event": own["id"],
                         "fields": {"attendees": [{"email": "carol@example.com"}]}});
    let status = run_operation(&mut conn, "event.update", replace).await;
    assert_eq!(status["state"], "failed", "{status}");
    let error = status["error"]["message"].as_str().unwrap_or_default();
    assert!(error.contains("waits in the outbox"), "{status}");
    assert_eq!(told(slice.wire()), ["ada@example.com", "bob@example.com"]);

    let now = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(now["cancelled"], false, "{now}");
    assert_eq!(now["id"], own["id"], "the old version stands: {now}");
    let queued = outbox_rows(&mut conn, "pending_send").await;
    assert_eq!(queued.len(), 1, "{queued:?}");
    let row = queued[0]["id"].as_i64().unwrap();
    let message = refused_while_queued(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": own["id"]}),
    )
    .await;
    assert!(
        message.contains(&format!("(row {row})"))
            && message.contains(&format!("mp outbox discard -A {IMIP} {row}")),
        "{message}"
    );
    refused_while_queued(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"], "fields": {"summary": "Budget, moved"}}),
    )
    .await;
    assert_eq!(
        told(slice.wire()),
        ["ada@example.com", "bob@example.com"],
        "nothing more was mailed"
    );
}

/// The same update, the server giving no verdict for the new attendee:
/// the outbox parks it for a human, the meeting stays live, and a change
/// is refused until the row is settled; once `mp outbox retry` delivered
/// and filed it, the agenda holds the new version and a whole cancellation
/// is taken again, telling its attendee and ending the meeting.
#[tokio::test]
async fn a_change_is_taken_again_once_the_parked_update_went_out() {
    let slice = organised_slice_with(|wire| unconfirm(wire, "carol@example.com", Some(1)));
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"],
               "fields": {"attendees": [{"email": "carol@example.com"}]}}),
    )
    .await;
    assert_eq!(status["state"], "failed", "{status}");
    let error = status["error"]["message"].as_str().unwrap_or_default();
    assert!(
        error.contains("gave no verdict") && error.contains("told ada@example.com"),
        "{status}"
    );
    assert_eq!(told(slice.wire()), ["ada@example.com", "bob@example.com"]);

    let now = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(now["cancelled"], false, "{now}");
    let parked = outbox_rows(&mut conn, "failed").await;
    assert_eq!(parked.len(), 1, "{parked:?}");
    let row = parked[0]["id"].as_i64().unwrap();
    let message = refused_while_queued(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": own["id"]}),
    )
    .await;
    assert!(
        message.contains(&format!("mp outbox retry -A {IMIP} {row}")),
        "{message}"
    );

    let retried = run_operation(
        &mut conn,
        "send.outbox_retry",
        json!({"account": IMIP, "row_id": row}),
    )
    .await;
    assert_eq!(retried["state"], "succeeded", "{retried}");
    assert!(outbox_rows(&mut conn, "failed").await.is_empty());
    let filed = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_ne!(filed["id"], own["id"], "the new version is filed: {filed}");
    let cancel = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": filed["id"]}),
    )
    .await;
    assert_eq!(
        succeeded(&cancel)["notified"],
        json!(["carol@example.com"]),
        "{cancel}"
    );
    let after = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(
        after["cancelled"], true,
        "a whole cancellation still ends the meeting: {after}"
    );
}

/// An update that only adds an attendee, queued after the SMTP server refused
/// the login,
/// refuses a cancellation made before it goes out: built on the old
/// version, it would name Ada and Bob alone at the queued update's
/// sequence, which the organizer's agenda would then read as their
/// uninvitation, and Carol would never be told.
#[tokio::test]
async fn a_cancel_waits_for_a_queued_update_that_adds_an_attendee() {
    let slice = organised_slice_login_refused();
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"], "fields": {"attendees": [
            {"email": "ada@example.com"}, {"email": "bob@example.com"},
            {"email": "carol@example.com"}]}}),
    )
    .await;
    queued_whole(&status);
    assert_eq!(outbox_rows(&mut conn, "pending_send").await.len(), 1);
    refused_while_queued(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": own["id"]}),
    )
    .await;
    assert_eq!(
        outbox_rows(&mut conn, "pending_send").await.len(),
        1,
        "no cancellation was queued"
    );
}

/// An update that drops an attendee, queued after the SMTP server refused the
/// login,
/// holds the uninvitation and the new version in the outbox; a
/// cancellation made then would take the uninvitation's sequence, below
/// the update's, and be lost on every attendee that update reaches, so it
/// is refused.
#[tokio::test]
async fn a_cancel_waits_for_a_queued_update_and_its_uninvitation() {
    let slice = organised_slice_login_refused();
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"],
               "fields": {"attendees": [{"email": "ada@example.com"}]}}),
    )
    .await;
    let error = queued_whole(&status);
    assert!(
        error.contains(
            "the cancellation to the attendees it drops waits in the outbox for \
             bob@example.com (not sent, the message waits in the outbox:"
        ),
        "{status}"
    );
    assert_eq!(outbox_rows(&mut conn, "pending_send").await.len(), 2);
    refused_while_queued(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": own["id"]}),
    )
    .await;
    assert_eq!(
        outbox_rows(&mut conn, "pending_send").await.len(),
        2,
        "no third message was queued"
    );
}

/// An update the server took whose copy Sent did not file yet leaves the
/// agenda on the version before it, so a change is refused until the copy
/// is filed; an update every attendee refused for good went nowhere and
/// holds nothing back (`an_update_nobody_received_cancels_nobody`).
#[tokio::test]
async fn a_change_waits_for_the_copy_of_the_one_before_it() {
    let slice = organised_slice_with(refuse_appends);
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"], "fields": {"summary": "Budget, moved"}}),
    )
    .await;
    assert_eq!(told(slice.wire()), ["ada@example.com", "bob@example.com"]);
    assert_eq!(outbox_rows(&mut conn, "sent_pending_append").await.len(), 1);
    let message = refused_while_queued(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"], "fields": {"summary": "Budget, again"}}),
    )
    .await;
    assert!(message.contains("not filed in Sent yet"), "{message}");
    assert_eq!(told(slice.wire()), ["ada@example.com", "bob@example.com"]);
}

/// A cancellation of one occurrence the server defers is refused a second
/// time while it waits, which would mail the attendee the same
/// cancellation twice, and so is any other change of the series.
#[tokio::test]
async fn an_occurrence_cancel_waits_for_the_one_queued_before_it() {
    let slice = organised_slice_refusing(&[("ada@example.com", "451 4.7.1 try again later")]);
    let mut conn = slice.connect().await;
    let series = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_SERIES_UID).await;
    let occurrence = (at(13, 8)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let cancel = json!({"account": IMIP, "event": series["id"], "occurrence": occurrence});
    let status = run_operation(&mut conn, "event.cancel", cancel.clone()).await;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(outbox_rows(&mut conn, "pending_send").await.len(), 1);
    refused_while_queued(&mut conn, "event.cancel", cancel).await;
    refused_while_queued(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": series["id"], "scope": "series"}),
    )
    .await;
    assert_eq!(outbox_rows(&mut conn, "pending_send").await.len(), 1);
}

/// An update some of whose attendees the server refuses settles, naming
/// them with the server's reason, and the dropped attendee is told after
/// the update went out.
#[tokio::test]
async fn an_update_names_the_attendees_the_server_refused() {
    let slice = organised_slice_refusing(&[("cy@example.com", "550 no such user")]);
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"], "fields": {"attendees": [
            {"email": "ada@example.com"}, {"email": "cy@example.com"}]}}),
    )
    .await;
    let result = succeeded(&status);
    assert_eq!(
        result["refused"],
        json!([{"address": "cy@example.com", "role": "To", "delivered": false,
                "error": "550 no such user"}]),
        "{result}"
    );
    assert_eq!(
        asked(slice.wire()),
        ["ada@example.com", "cy@example.com", "bob@example.com"]
    );
    let now = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(now["cancelled"], false, "{now}");
}

/// An update that reached the attendees it keeps settles with each
/// recipient it did not reach yet under what became of them: the server
/// refused Cy for good (`refused`), deferred the cancellation of Bob, which
/// waits in the outbox for a later pass (`queued`), and nothing else.
#[tokio::test]
async fn a_settled_update_names_who_waits_in_the_outbox_apart_from_who_was_refused() {
    let slice = organised_slice_refusing(&[
        ("cy@example.com", "550 no such user"),
        ("bob@example.com", "451 4.7.1 try again later"),
    ]);
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"], "fields": {"attendees": [
            {"email": "ada@example.com"}, {"email": "cy@example.com"}]}}),
    )
    .await;
    let result = succeeded(&status);
    assert_eq!(
        result["refused"],
        json!([{"address": "cy@example.com", "role": "To", "delivered": false,
                "error": "550 no such user"}]),
        "{result}"
    );
    assert_eq!(
        result["queued"],
        json!([{"address": "bob@example.com", "role": "To", "delivered": false,
                "error": "451 4.7.1 try again later"}]),
        "{result}"
    );
    assert!(result.get("parked").is_none(), "{result}");
    assert_eq!(outbox_rows(&mut conn, "pending_send").await.len(), 1);
}

/// A cancellation the server gave no verdict for is parked in the outbox
/// for a human, who may find it arrived: the settled update names Bob under
/// `parked`, never as refused for good nor as going out on its own.
#[tokio::test]
async fn a_settled_update_names_who_is_parked_in_the_outbox() {
    let slice = organised_slice_with(|wire| unconfirm(wire, "bob@example.com", None));
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"],
               "fields": {"attendees": [{"email": "ada@example.com"}]}}),
    )
    .await;
    let result = succeeded(&status);
    assert_eq!(
        result["parked"],
        json!([{"address": "bob@example.com", "role": "To", "delivered": false,
                "error": "the connection closed before the server answered"}]),
        "{result}"
    );
    assert!(result.get("refused").is_none(), "{result}");
    assert!(result.get("queued").is_none(), "{result}");
}

/// A cancellation some attendees' server deferred settles with them under
/// `queued` and the others under `notified`.
#[tokio::test]
async fn a_settled_cancel_names_who_waits_in_the_outbox() {
    let slice = organised_slice_refusing(&[("bob@example.com", "451 4.7.1 try again later")]);
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": own["id"]}),
    )
    .await;
    let result = succeeded(&status);
    assert_eq!(result["notified"], json!(["ada@example.com"]), "{result}");
    assert_eq!(
        result["queued"],
        json!([{"address": "bob@example.com", "role": "To", "delivered": false,
                "error": "451 4.7.1 try again later"}]),
        "{result}"
    );
    assert!(result.get("refused").is_none(), "{result}");
}

/// The `SEQUENCE` of every `method` copy of the invitation `uid` the store
/// holds, sent or received.
fn held_sequences(root: &Path, uid: &str, method: &str) -> Vec<u32> {
    let store = read_fixture::store(root, IMIP);
    let blobs =
        mailypoppins::store::BlobStore::new(send_fixture::account_dir(root, IMIP).join("blobs"));
    mailypoppins::reconcile::load_invites(&store, &blobs, IMIP)
        .into_iter()
        .filter(|invite| invite.uid() == Some(uid) && invite.method() == method)
        .map(|invite| invite.parsed.sequence)
        .collect()
}

/// The addresses of the attendees of the organizer's meeting as its agenda
/// shows it.
fn attendees_of(event: &Value) -> Vec<String> {
    event["attendees"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["email"].as_str().unwrap().to_string())
        .collect()
}

/// An update that adds Carol and that her server gives no verdict for is
/// parked; discarding that row keeps its version on the agenda, since Carol
/// may hold it, so the cancellation made after it is built on it: it tells
/// Carol too, above the `SEQUENCE` she may hold.
#[tokio::test]
async fn a_discarded_update_someone_may_hold_is_the_version_a_later_change_builds_on() {
    let slice = organised_slice_with(|wire| unconfirm(wire, "carol@example.com", Some(1)));
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"], "fields": {"attendees": [
            {"email": "ada@example.com"}, {"email": "bob@example.com"},
            {"email": "carol@example.com"}]}}),
    )
    .await;
    assert_eq!(
        succeeded(&status)["parked"][0]["address"],
        "carol@example.com"
    );
    let parked = outbox_rows(&mut conn, "failed").await;
    assert_eq!(parked.len(), 1, "{parked:?}");
    let held = held_sequences(slice.root(), support::calendar_fixture::OWN_UID, "REQUEST");

    call(
        &mut conn,
        "send.outbox_discard",
        json!({"account": IMIP, "row_id": parked[0]["id"]}),
    )
    .await;
    // The row stays only to file its copy in Sent (PERSO-304): no outbox
    // view lists it, and it is neither discarded nor sent a second time.
    let listing = call(&mut conn, "send.outbox_list", json!({"account": IMIP})).await;
    assert_eq!(listing["rows"], json!([]), "{listing}");
    assert_eq!(listing["counts"]["open"], 0, "{listing}");
    for method in ["send.outbox_discard", "send.outbox_retry"] {
        let refused = call_err(
            &mut conn,
            method,
            json!({"account": IMIP, "row_id": parked[0]["id"]}),
        )
        .await;
        assert_eq!(refused.code, -32602, "{method}: {}", refused.message);
        assert!(
            refused.message.contains("was discarded already"),
            "{method}: {}",
            refused.message
        );
    }
    let now = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(
        attendees_of(&now),
        ["ada@example.com", "bob@example.com", "carol@example.com"],
        "the agenda holds the version Carol may have: {now}"
    );
    let sent = held_sequences(slice.root(), support::calendar_fixture::OWN_UID, "REQUEST");
    let carols = *sent.iter().max().unwrap();
    assert!(
        carols > *held.iter().max().unwrap(),
        "{held:?} then {sent:?}"
    );

    let cancel = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": now["id"]}),
    )
    .await;
    assert_eq!(
        succeeded(&cancel)["notified"],
        json!(["ada@example.com", "bob@example.com", "carol@example.com"]),
        "{cancel}"
    );
    let cancels = held_sequences(slice.root(), support::calendar_fixture::OWN_UID, "CANCEL");
    assert!(
        cancels.iter().all(|&seq| seq > carols),
        "{cancels:?} over {carols}"
    );
}

/// A discard that keeps an invitation version on the agenda tells the
/// clients the calendar changed, so an open agenda shows the version kept
/// rather than the one before it; the discard of a plain mail, which
/// changes no agenda, tells them nothing.
#[tokio::test]
async fn a_discard_that_keeps_a_version_announces_the_calendar_change() {
    const PLAIN: &str = "<plain-parked@example.com>";
    let slice = Slice::start_wired(
        &[],
        |root| {
            support::calendar_fixture::seed_organised(root);
            let store = send_fixture::store(root, IMIP);
            let blobs = send_fixture::blobs(root, IMIP);
            send_fixture::park_mail(&store, &blobs, IMIP, PLAIN);
        },
        |wire| unconfirm(wire, "carol@example.com", Some(1)),
    );
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"], "fields": {"attendees": [
            {"email": "ada@example.com"}, {"email": "bob@example.com"},
            {"email": "carol@example.com"}]}}),
    )
    .await;
    succeeded(&status);
    let parked = outbox_rows(&mut conn, "failed").await;
    let row_of = |plain: bool| {
        parked
            .iter()
            .find(|row| (row["message_id"] == PLAIN) == plain)
            .unwrap_or_else(|| panic!("no parked row (plain: {plain}): {parked:?}"))["id"]
            .clone()
    };
    let (mail, update) = (row_of(true), row_of(false));

    // Subscribed after the update settled, so its own announcement is not
    // among what the watcher is sent.
    let mut watcher = slice.connect().await;
    call(&mut watcher, "state.bootstrap", json!({})).await;
    let plain = call(
        &mut conn,
        "send.outbox_discard",
        json!({"account": IMIP, "row_id": mail}),
    )
    .await;
    let after_plain = plain["revision"].as_u64().unwrap();
    call(
        &mut conn,
        "send.outbox_discard",
        json!({"account": IMIP, "row_id": update}),
    )
    .await;

    // Events reach a subscriber in revision order, so the first one past the
    // plain discard's revision comes after anything that discard published.
    let deadline = tokio::time::Instant::now() + DEADLINE;
    let mut before = Vec::new();
    let announced = loop {
        match tokio::time::timeout_at(deadline, watcher.next_notification()).await {
            Ok(Some(notification)) if notification.params["kind"] == "calendar.changed" => {
                let revision = notification.params["revision"].as_u64().unwrap();
                if revision > after_plain {
                    break Some(notification.params);
                }
                before.push(notification.params);
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break None,
        }
    };
    assert!(
        before.is_empty(),
        "the plain mail's discard announced a calendar change: {before:?}"
    );
    let announced = announced.expect("the kept version's discard announced no calendar change");
    assert_eq!(announced["payload"]["account"], IMIP, "{announced}");
}

/// The same for an update every attendee took whose copy Sent never filed:
/// discarding its `sent_pending_append` row keeps its version, so the
/// cancellation tells Carol.
#[tokio::test]
async fn a_discarded_update_whose_copy_was_not_filed_is_the_version_a_later_change_builds_on() {
    let slice = organised_slice_with(refuse_appends);
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"], "fields": {"attendees": [
            {"email": "ada@example.com"}, {"email": "bob@example.com"},
            {"email": "carol@example.com"}]}}),
    )
    .await;
    succeeded(&status);
    let appending = outbox_rows(&mut conn, "sent_pending_append").await;
    assert_eq!(appending.len(), 1, "{appending:?}");
    call(
        &mut conn,
        "send.outbox_discard",
        json!({"account": IMIP, "row_id": appending[0]["id"]}),
    )
    .await;
    let now = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(attendees_of(&now).len(), 3, "{now}");
    let carols = *held_sequences(slice.root(), support::calendar_fixture::OWN_UID, "REQUEST")
        .iter()
        .max()
        .unwrap();
    let cancel = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": IMIP, "event": now["id"]}),
    )
    .await;
    assert_eq!(
        succeeded(&cancel)["notified"],
        json!(["ada@example.com", "bob@example.com", "carol@example.com"]),
        "{cancel}"
    );
    let cancels = held_sequences(slice.root(), support::calendar_fixture::OWN_UID, "CANCEL");
    assert!(
        cancels.iter().all(|&seq| seq > carols),
        "{cancels:?} over {carols}"
    );
}

/// An update nobody can hold, refused at the SMTP login before any attendee
/// could take it and so queued with no attempt spent, is dropped whole by a
/// discard: the agenda keeps the version before it.
#[tokio::test]
async fn a_discarded_update_nobody_can_hold_leaves_the_version_before_it() {
    let slice = organised_slice_login_refused();
    let mut conn = slice.connect().await;
    let own = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    let held = held_sequences(slice.root(), support::calendar_fixture::OWN_UID, "REQUEST");
    let status = run_operation(
        &mut conn,
        "event.update",
        json!({"account": IMIP, "event": own["id"],
               "fields": {"location": "Room 9"}}),
    )
    .await;
    queued_whole(&status);
    let queued = outbox_rows(&mut conn, "pending_send").await;
    assert_eq!(queued.len(), 1, "{queued:?}");
    call(
        &mut conn,
        "send.outbox_discard",
        json!({"account": IMIP, "row_id": queued[0]["id"]}),
    )
    .await;
    let now = imip_event(&mut conn, IMIP, support::calendar_fixture::OWN_UID).await;
    assert_eq!(now["id"], own["id"], "{now}");
    assert_eq!(
        held_sequences(slice.root(), support::calendar_fixture::OWN_UID, "REQUEST"),
        held
    );
}

/// Two updates of one invitation planned before either is enqueued, from
/// two connections, with what `setup` makes of the fake servers: the refusal of
/// the second, after asserting that the first went out alone, as one row in
/// the outbox.
///
/// The commit-hold hook keeps the first at its commit point, under the
/// account's lock and before its row is enqueued, until the second has been
/// planned and holds its operation id; only then is the first released. The
/// plan-time guard has nothing to see, so the second can be refused only by
/// the check under the lock (`still_as_planned`), once the first has gone
/// out.
async fn race_two_updates(setup: impl FnOnce(&WireServers)) -> String {
    let markers = tempfile::tempdir().unwrap();
    let hold = send_fixture::commit_hold_dir(markers.path());
    let slice = Slice::start_wired(
        &[(
            mailypoppins::daemon::state::FAKE_COMMIT_HOLD_ENV,
            hold.to_string_lossy().into_owned(),
        )],
        support::calendar_fixture::seed_organised,
        setup,
    );
    let mut first = slice.connect().await;
    let mut second = slice.connect().await;
    let own = imip_event(&mut first, IMIP, support::calendar_fixture::OWN_UID).await;
    let update = |summary: &str| json!({"account": IMIP, "event": own["id"], "fields": {"summary": summary}});
    let a = call(&mut first, "event.update", update("Budget, A")).await;
    send_fixture::await_commit_marker(&hold, "event.update", "held", DEADLINE).await;
    let b = match within(
        "event.update",
        second.call("event.update", update("Budget, B")),
    )
    .await
    {
        Ok(started) => started,
        Err(other) => panic!("the second update was refused at its plan: {other:?}"),
    };
    send_fixture::release_commit_hold(&hold, "event.update");
    let a = wait_for(&mut first, "event.update", &a).await;
    succeeded(&a);
    let b = wait_for(&mut second, "event.update", &b).await;
    assert_eq!(b["state"], "failed", "both went out: {b}");
    let rows: i64 = read_fixture::store(slice.root(), IMIP)
        .conn()
        .query_row("SELECT COUNT(*) FROM outbox", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1, "one row for the one update taken");
    let messages = slice.wire().submitted_message_ids(&[]);
    assert_eq!(messages.len(), 1, "one message submitted: {messages:?}");
    b["error"]["message"].as_str().unwrap_or("").to_string()
}

/// Two updates of one invitation sent at once, from two connections (the
/// desktop and the TUI, or a double submit), both planned on the same
/// version before either is enqueued: the first goes out and the second is
/// refused under the account's lock, saying nothing was sent, never sent at
/// the same `SEQUENCE` on the version the first replaces. While the first
/// waits in the outbox (Ada's server defers it) the refusal is the guard's;
/// once it went out and was filed, the second says the meeting changed
/// while it waited. Only the check under the lock says "nothing was sent".
#[tokio::test]
async fn two_updates_at_once_send_one() {
    let waiting = race_two_updates(|wire| refuse(wire, "ada@example.com", "451 later")).await;
    assert!(
        waiting.contains("has an earlier change waiting in the outbox")
            && waiting.contains("nothing was sent"),
        "{waiting}"
    );
    let filed = race_two_updates(|_| ()).await;
    assert!(
        filed.contains("changed while this change waited to go out")
            && filed.contains("nothing was sent"),
        "{filed}"
    );
}

/// A daemon that goes away while `mp event respond` waits may have sent the
/// answer already: the server took it before the daemon could say so, and a
/// second run would mail the organizer a second answer. So the command does
/// not say to run it again; it says the answer may have gone out and how to
/// check before answering again.
///
/// The commit-hold hook holds the answer at its commit point, and the
/// daemon is killed there.
#[test]
fn an_answer_cut_off_by_the_daemon_going_away_says_how_to_check_it() {
    let markers = tempfile::tempdir().unwrap();
    let hold = send_fixture::commit_hold_dir(markers.path());
    let mut slice = Slice::start_with(
        false,
        &[(
            mailypoppins::daemon::state::FAKE_COMMIT_HOLD_ENV,
            hold.to_string_lossy().into_owned(),
        )],
    );
    let respond = support::parity::mp_command(slice.root())
        .env(support::parity::REQUIRE_ENV, "1")
        .args(["event", "respond", "ev-meeting", "accept", "-A", SERVER])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn mp event respond");
    let start = Instant::now();
    while !hold.join("event.respond.held").exists() {
        assert!(start.elapsed() < DEADLINE, "the answer was never held");
        std::thread::sleep(Duration::from_millis(20));
    }
    slice.daemon.take().expect("the daemon runs").stop();
    let out = respond
        .wait_with_output()
        .expect("mp event respond's output");

    assert_eq!(out.status.code(), Some(4), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("the mailypoppins daemon went away while this command ran"),
        "{err}"
    );
    assert!(!err.contains("run the command again"), "{err}");
    assert!(
        err.contains(&format!(
            "next:       the answer may already have reached the organizer: run `mp sync -A \
             {SERVER}`, then check your answer with `mp event show ev-meeting -A {SERVER}` \
             before answering again"
        )),
        "{err}"
    );
}

// ---------------------------------------------------------------------------
// A server that does not schedule (PERSO-348)
// ---------------------------------------------------------------------------

/// The slice with the fake a server that does not schedule, whose writes
/// owe the iTIP the daemon mails, and [`SERVER`] on the fake SMTP and IMAP
/// servers; `setup` makes what it tests of them.
fn unscheduled_slice(setup: impl FnOnce(&WireServers)) -> Slice {
    unscheduled_slice_with(|_| (), setup)
}

/// [`unscheduled_slice`] with the fake's spec changed by `spec`.
fn unscheduled_slice_with(
    spec: impl FnOnce(&mut Value),
    setup: impl FnOnce(&WireServers),
) -> Slice {
    Slice::start_wired_with(
        &[],
        |_| (),
        SERVER,
        |log| {
            let mut armed: Value = serde_json::from_str(&fake_spec_with(log, false, Vec::new()))
                .expect("the fake's spec is JSON");
            armed["owes_itip"] = json!(true);
            spec(&mut armed);
            armed.to_string()
        },
        setup,
    )
}

/// Each message the SMTP server took and acknowledged, as its subject and
/// the recipient it took it for, in order: the fake names the iTIP method
/// in the subject.
fn mailed(wire: &WireServers) -> Vec<(String, String)> {
    wire.smtp
        .deliveries()
        .into_iter()
        .filter(|delivery| delivery.acknowledged)
        .flat_map(|delivery| {
            let subject = support::wire_fixture::header_of(&delivery.data, "Subject");
            delivery
                .recipients
                .into_iter()
                .map(move |to| (subject.clone(), to))
        })
        .collect()
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// On a server that does not schedule, the daemon mails what each write
/// owes from the account's SMTP once the server holds it, and settles each
/// write with who took it: a create's invitation, an update's new version
/// and the cancellation of the attendees it drops, a cancel's cancellation
/// and an answer's reply. A retry of the create whose first try's cache
/// write was lost reaches the server again and mails its invitation no
/// second time.
#[tokio::test]
async fn a_server_that_does_not_schedule_has_the_daemon_mail_what_its_writes_owe() {
    let slice = unscheduled_slice(|_| ());
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;

    let create =
        json!({"account": SERVER, "event": meeting_input(), "transaction_id": "tx-mailed"});
    let created = run_operation(&mut conn, "event.create", create.clone()).await;
    let result = succeeded(&created).clone();
    assert_eq!(
        result["invited"],
        json!(["ada@example.com", "room-1@example.com"])
    );
    assert!(result.get("refused").is_none(), "{result}");
    assert_eq!(
        mailed(slice.wire()),
        pairs(&[
            ("REQUEST: Planning", "ada@example.com"),
            ("REQUEST: Planning", "room-1@example.com"),
        ])
    );
    let id = result["event"]["id"].as_str().unwrap().to_string();

    // The first try's cache write lost: the retry reaches the server,
    // which answers the event it made and owes its invitation again, and
    // the outbox row the first try left keeps it from going out twice.
    read_fixture::store(slice.root(), SERVER)
        .conn()
        .execute(
            "DELETE FROM calendar_events WHERE account = ?1 AND event_id = ?2",
            [SERVER, id.as_str()],
        )
        .unwrap();
    let retried = run_operation(&mut conn, "event.create", create).await;
    let result = succeeded(&retried).clone();
    assert_eq!(result["event"]["id"], id.as_str());
    assert_eq!(
        result["invited"],
        json!(["ada@example.com", "room-1@example.com"])
    );
    assert_eq!(writes(&slice).len(), 2, "the retry reached the server");
    assert_eq!(mailed(slice.wire()).len(), 2, "{:?}", mailed(slice.wire()));

    let updated = run_operation(
        &mut conn,
        "event.update",
        json!({"account": SERVER, "event": id, "fields": {
            "attendees": [{"email": "bob@example.com"}],
        }}),
    )
    .await;
    let result = succeeded(&updated).clone();
    assert!(result.get("refused").is_none(), "{result}");
    assert_eq!(
        mailed(slice.wire())[2..],
        pairs(&[
            ("REQUEST: Planning", "bob@example.com"),
            ("CANCEL: Planning", "ada@example.com"),
            ("CANCEL: Planning", "room-1@example.com"),
        ])
    );

    let cancelled = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": SERVER, "event": id}),
    )
    .await;
    assert_eq!(
        succeeded(&cancelled)["notified"],
        json!(["bob@example.com"])
    );
    assert_eq!(
        mailed(slice.wire())[5..],
        pairs(&[("CANCEL: Planning", "bob@example.com")])
    );

    let answered = run_operation(
        &mut conn,
        "event.respond",
        json!({"account": SERVER, "event": "ev-meeting", "response": "accept"}),
    )
    .await;
    let result = succeeded(&answered).clone();
    assert_eq!(result["via"], "imip", "{result}");
    assert_eq!(result["delivered"], true, "{result}");
    assert_eq!(
        mailed(slice.wire())[6..],
        pairs(&[("REPLY: Project review", "ada@example.com")])
    );
}

/// A recipient the SMTP server refuses does not fail the write the server
/// holds: the create settles with the attendees the invitation reached
/// and the refused one under `refused`, with the server's reason.
#[tokio::test]
async fn a_refused_invitation_on_a_server_that_does_not_schedule_still_settles_the_create() {
    let slice = unscheduled_slice(|wire| refuse(wire, "ada@example.com", "550 5.1.1 no such user"));
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let created = run_operation(
        &mut conn,
        "event.create",
        json!({"account": SERVER, "event": meeting_input()}),
    )
    .await;
    let result = succeeded(&created).clone();
    assert_eq!(result["invited"], json!(["room-1@example.com"]), "{result}");
    let refused = result["refused"].as_array().expect("a refused recipient");
    assert_eq!(refused.len(), 1, "{result}");
    assert_eq!(refused[0]["address"], "ada@example.com");
    assert!(
        refused[0]["error"]
            .as_str()
            .unwrap()
            .contains("no such user"),
        "{result}"
    );
}

/// A write the server took owes its message even when the backend fails
/// after it, as a CalDAV read-back GET can after a PUT that went through:
/// the daemon mails what the write owes before it fails the operation, for
/// a create, an update, a cancel and an answer (PERSO-348, review).
#[tokio::test]
async fn a_write_that_fails_after_the_server_took_it_still_mails_what_it_owes() {
    let slice = unscheduled_slice_with(|spec| spec["fails_after_write"] = json!(true), |_| ());
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;

    let failed = |status: &Value| {
        assert_eq!(status["state"], "failed", "{status}");
    };
    let created = run_operation(
        &mut conn,
        "event.create",
        json!({"account": SERVER, "event": meeting_input(), "transaction_id": "tx-lost"}),
    )
    .await;
    failed(&created);
    assert_eq!(
        mailed(slice.wire()),
        pairs(&[
            ("REQUEST: Planning", "ada@example.com"),
            ("REQUEST: Planning", "room-1@example.com"),
        ])
    );

    // The event the create made, read into the cache by a sync.
    let synced = run_operation(&mut conn, "calendar.rebuild", json!({"account": SERVER})).await;
    succeeded(&synced);
    let updated = run_operation(
        &mut conn,
        "event.update",
        json!({"account": SERVER, "event": "fake-created-1", "fields": {"location": "Room 2"}}),
    )
    .await;
    failed(&updated);
    assert_eq!(
        mailed(slice.wire())[2..],
        pairs(&[
            ("REQUEST: Planning", "ada@example.com"),
            ("REQUEST: Planning", "room-1@example.com"),
        ])
    );

    let cancelled = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": SERVER, "event": "fake-created-1"}),
    )
    .await;
    failed(&cancelled);
    assert_eq!(
        mailed(slice.wire())[4..],
        pairs(&[
            ("CANCEL: Planning", "ada@example.com"),
            ("CANCEL: Planning", "room-1@example.com"),
        ])
    );

    let answered = run_operation(
        &mut conn,
        "event.respond",
        json!({"account": SERVER, "event": "ev-meeting", "response": "accept"}),
    )
    .await;
    failed(&answered);
    assert_eq!(
        mailed(slice.wire())[6..],
        pairs(&[("REPLY: Project review", "ada@example.com")])
    );
}

/// A retry of a create whose first try the cache holds, on a server that
/// does not schedule, reads what became of the invitation from the outbox
/// row the first try left, recipient by recipient: the refused attendee
/// stays refused rather than being reported invited. With no such row,
/// the invitation never went out, and the retry reaches the server again
/// and mails it; the same holds when the retry finds no cached event and
/// adopts the server's (PERSO-348, review).
#[tokio::test]
async fn a_create_retry_reports_its_invitation_from_the_outbox_row() {
    let slice = unscheduled_slice(|wire| refuse(wire, "ada@example.com", "550 5.1.1 no such user"));
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let create =
        json!({"account": SERVER, "event": meeting_input(), "transaction_id": "tx-retried"});
    let first = run_operation(&mut conn, "event.create", create.clone()).await;
    let first = succeeded(&first).clone();
    assert_eq!(first["invited"], json!(["room-1@example.com"]), "{first}");
    let id = first["event"]["id"].as_str().unwrap().to_string();
    let asked_once = asked(slice.wire()).len();

    let cached = run_operation(&mut conn, "event.create", create.clone()).await;
    let cached = succeeded(&cached).clone();
    assert_eq!(cached["event"]["id"], id.as_str());
    assert_eq!(cached["invited"], json!(["room-1@example.com"]), "{cached}");
    let refused = cached["refused"].as_array().expect("the refused attendee");
    assert_eq!(refused.len(), 1, "{cached}");
    assert_eq!(refused[0]["address"], "ada@example.com");
    assert!(
        refused[0]["error"]
            .as_str()
            .unwrap()
            .contains("no such user"),
        "{cached}"
    );
    assert_eq!(asked(slice.wire()).len(), asked_once, "nothing sent again");

    // Adopted from the server: the row's outcomes again.
    let store = read_fixture::store(slice.root(), SERVER);
    store
        .conn()
        .execute(
            "DELETE FROM calendar_events WHERE account = ?1 AND event_id = ?2",
            [SERVER, id.as_str()],
        )
        .unwrap();
    let adopted = run_operation(&mut conn, "event.create", create.clone()).await;
    let adopted = succeeded(&adopted).clone();
    assert_eq!(
        adopted["invited"],
        json!(["room-1@example.com"]),
        "{adopted}"
    );
    assert_eq!(
        adopted["refused"][0]["address"], "ada@example.com",
        "{adopted}"
    );
    assert_eq!(asked(slice.wire()).len(), asked_once, "nothing sent again");

    // No outbox row: the invitation never went out, so the retry sends it.
    store.conn().execute("DELETE FROM outbox", []).unwrap();
    let resent = run_operation(&mut conn, "event.create", create).await;
    let resent = succeeded(&resent).clone();
    assert_eq!(resent["invited"], json!(["room-1@example.com"]), "{resent}");
    assert!(
        asked(slice.wire()).len() > asked_once,
        "the invitation sent"
    );
}

/// A retry of a create whose first try the cache holds, on a Graph
/// account, which schedules, settles from the cache alone, the attendees
/// invited by the server, without signing in to Graph to ask whether it
/// schedules: the daemon restarted without the calendar fake has no token
/// to sign in with (PERSO-348, review).
#[tokio::test]
async fn a_create_retry_on_graph_settles_from_the_cache_without_signing_in() {
    let mut slice = Slice::start();
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let create = json!({"account": SERVER, "event": meeting_input(), "transaction_id": "tx-graph"});
    let first = run_operation(&mut conn, "event.create", create.clone()).await;
    let id = succeeded(&first)["event"]["id"].clone();
    drop(conn);
    slice.daemon.take().expect("the daemon runs").stop();
    slice.daemon = Some(DaemonFixture::start_with(slice.root(), None, &[]));
    let mut conn = slice.connect().await;

    let retried = run_operation(&mut conn, "event.create", create).await;
    let retried = succeeded(&retried).clone();
    assert_eq!(retried["event"]["id"], id, "{retried}");
    assert_eq!(
        retried["invited"],
        json!(["ada@example.com", "room-1@example.com"]),
        "{retried}"
    );
}

/// A cancel of a meeting the cache holds and the server no longer does
/// counts as done, as a removal of an event already gone does, and on a
/// server that does not schedule says that nobody was told, since no
/// cancellation went out, rather than naming every attendee (PERSO-348,
/// review).
#[tokio::test]
async fn a_cancel_of_an_event_the_server_lost_tells_nobody_where_mp_mails_for_the_server() {
    let slice = unscheduled_slice(|_| ());
    let mut conn = slice.connect().await;
    rebuild(&mut conn, SERVER).await;
    let created = run_operation(
        &mut conn,
        "event.create",
        json!({"account": SERVER, "event": meeting_input()}),
    )
    .await;
    let id = succeeded(&created)["event"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // A copy of it the cache holds and the server never did.
    read_fixture::store(slice.root(), SERVER)
        .conn()
        .execute(
            "INSERT INTO calendar_events SELECT account, calendar_id, 'ev-gone', 'gone@x.org', \
             recurrence_id, start_utc, end_utc, all_day, start_date, end_date, zone, \
             last_modified, json_set(event_json, '$.id', 'ev-gone', '$.uid', 'gone@x.org'), \
             inherits FROM calendar_events WHERE account = ?1 AND event_id = ?2",
            [SERVER, id.as_str()],
        )
        .unwrap();
    let before = mailed(slice.wire()).len();

    let cancelled = run_operation(
        &mut conn,
        "event.cancel",
        json!({"account": SERVER, "event": "ev-gone"}),
    )
    .await;
    assert_eq!(succeeded(&cancelled)["notified"], json!([]), "{cancelled}");
    assert_eq!(mailed(slice.wire()).len(), before, "nothing went out");
}

/// An answer whose reply waits in the outbox, the organizer's server having
/// deferred it, is no failed answer: `event.respond` settles with the
/// organizer under `queued` and the server's reason, on an invitation
/// mail's event and on a CalDAV server that does not schedule, whose
/// answer is on the server already; one the server refuses for good names
/// the organizer under `refused`; `calendar.rsvp` names them the same way
/// (PERSO-348, review).
#[tokio::test]
async fn an_answer_whose_reply_waits_or_is_refused_says_so() {
    let deferred = "451 4.3.0 try again later";
    let imip = Slice::start_wired(&[], |_| (), |wire| refuse(wire, "chair@tum.de", deferred));
    let mut conn = imip.connect().await;
    let event = format!("imip:{}", row_of(imip.root(), IMIP));
    let status = run_operation(
        &mut conn,
        "event.respond",
        json!({"account": IMIP, "event": event, "response": "accept"}),
    )
    .await;
    let result = succeeded(&status).clone();
    assert_eq!(result["delivered"], false, "{result}");
    assert_eq!(result["queued"][0]["address"], "chair@tum.de", "{result}");
    assert!(
        result["queued"][0]["error"]
            .as_str()
            .unwrap()
            .contains("try again later"),
        "{result}"
    );
    assert!(result.get("refused").is_none(), "{result}");

    let shown = view(&mut conn, json!({"accounts": [IMIP]})).await;
    let selector = shown
        .iter()
        .find_map(|event| event["source"]["selector"].as_str())
        .expect("the invitation's selector")
        .to_string();
    let status = run_operation(
        &mut conn,
        "calendar.rsvp",
        json!({"account": IMIP, "selector": selector, "response": "decline"}),
    )
    .await;
    let result = succeeded(&status).clone();
    assert_eq!(result["delivered"], false, "{result}");
    assert_eq!(result["queued"][0]["address"], "chair@tum.de", "{result}");

    let unscheduled = unscheduled_slice(|wire| {
        refuse(wire, "ada@example.com", "550 5.1.1 no such user");
    });
    let mut conn = unscheduled.connect().await;
    rebuild(&mut conn, SERVER).await;
    let status = run_operation(
        &mut conn,
        "event.respond",
        json!({"account": SERVER, "event": "ev-meeting", "response": "accept"}),
    )
    .await;
    let result = succeeded(&status).clone();
    assert_eq!(result["via"], "imip", "{result}");
    assert_eq!(result["delivered"], false, "{result}");
    assert_eq!(
        result["refused"][0]["address"], "ada@example.com",
        "{result}"
    );
    assert!(result.get("queued").is_none(), "{result}");
}
