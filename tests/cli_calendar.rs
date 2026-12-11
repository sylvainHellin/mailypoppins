//! The server calendar through the CLI (PERSO-200, phase 1).
//!
//! Every row runs a real `mp daemon run` against the calendar fixture with the
//! calendar fake armed through `MAILYPOPPINS_DAEMON_FAKE_CALENDAR` and the
//! account without a backend on the fake SMTP and IMAP servers of
//! `tests/support/` (PERSO-331), and runs the `mp` binary against it:
//!
//! - `mp calendar rebuild` reports the server resync beside the reply fold;
//! - `mp calendar list` prints the fake's calendars and the invitation
//!   calendars, and `--json` the `calendar.list` answer;
//! - `mp calendar view` places a timed, an all-day and a recurring event (two
//!   occurrences) on their days in the agenda, day and week layouts, filters
//!   by account and calendar, and `--json` prints the `calendar.view` answer;
//! - `mp calendar hide` and `mp calendar show` take a calendar out of the
//!   views and back;
//! - `mp event show` renders the card, and `mp event respond` reaches the fake
//!   with each answer, its comment and its send choice;
//! - `mp event respond` on an invitation mail answers through `event.respond`: through the server on an
//!   account whose calendar holds the invitation's event, by iMIP reply on an
//!   account without a backend.
//!
//! The views run in `--zone UTC`, the zone the fixture dates its events in.

mod support;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Output;

use chrono::{Datelike, Days, NaiveDate, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;

use mailypoppins::calendar_backend::fake::{RecordedResponse, FAKE_CALENDAR_ENV};
use mailypoppins::calendar_backend::Response;
use mailypoppins::calendar_model::{Event, EventTime};

use support::calendar_fixture::{at, day, event, fake_spec_with, request_ics, seed, IMIP, SERVER};
use support::fake_smtp::{SmtpAnswer, SmtpStep};
use support::parity::DaemonFixture;
use support::read_fixture;
use support::wire_fixture::WireServers;

/// The invitation mail of the account with a backend, about the server's
/// meeting.
const SERVER_INVITE: &str = "mp://evoqs/inbox/meeting@example.com";
/// The invitation mail of the account without one.
const IMIP_INVITE: &str = "mp://perso/inbox/loc-day@example.com";
/// A Graph account that opts out of the server calendar.
const OUTLOOK: &str = "outlook";
/// Its invitation mail.
const OUTLOOK_INVITE: &str = "mp://outlook/inbox/outlook-invite@example.com";

/// [`OUTLOOK`]'s configuration, after the fixture's two accounts.
const OUTLOOK_CONFIG: &str = r#"
[[accounts]]
name = "outlook"
default_from = "me@outlook.example"
auth_method = "graph"
calendar_backend = "none"

[accounts.imap]
sync_interval_secs = 0

[accounts.oauth2]
client_id = "11111111-1111-1111-1111-111111111111"
tenant_id = "22222222-2222-2222-2222-222222222222"
"#;

/// The fixture, plus [`OUTLOOK`] holding an invitation mail.
fn seed_outlook(root: &Path) {
    seed(root);
    let config = root.join("config.toml");
    let text = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, text + OUTLOOK_CONFIG).unwrap();
    let mut mail = read_fixture::email(
        "Chair <chair@tum.de>",
        "me@outlook.example",
        "Invitation: Board meeting",
        "Mon, 6 Jul 2026 10:00:00 +0200",
        "agenda to follow\n",
    );
    mail.message_id = Some("<outlook-invite@example.com>".into());
    mail.calendar_ics = Some(request_ics(
        "board@tum.de",
        "Board meeting",
        at(2, 10),
        "me@outlook.example",
    ));
    read_fixture::ingest(root, OUTLOOK, "inbox", 1, &mail);
}

/// The two occurrences of a weekly series, one and eight days out.
fn weekly() -> Vec<Event> {
    [(1, "ev-weekly-1"), (8, "ev-weekly-2")]
        .into_iter()
        .map(|(days, id)| {
            let mut occurrence = event(
                id,
                "cal-main",
                "weekly@example.com",
                "Weekly sync",
                EventTime::timed(at(days, 14), at(days, 15), "Europe/Berlin").unwrap(),
            );
            occurrence.series_master_id = Some("ev-weekly".into());
            occurrence
        })
        .collect()
}

/// A meeting the server account organizes, twenty days out, past the
/// agenda's fourteen, for which Ada proposed the next morning.
fn proposed() -> Event {
    use mailypoppins::calendar_model::{
        Attendee, AttendeeRole, OwnResponse, ResponseStatus, TimeSlot,
    };
    let mut budget = event(
        "ev-budget",
        "cal-main",
        "budget@example.com",
        "Budget",
        EventTime::timed(at(20, 14), at(20, 15), "Europe/Berlin").unwrap(),
    );
    budget.is_organizer = true;
    budget.own_response = OwnResponse::Organizer;
    budget.attendees = vec![Attendee {
        name: Some("Ada Lovelace".into()),
        email: "ada@example.com".into(),
        role: AttendeeRole::Required,
        status: ResponseStatus::Tentative,
        proposed_time: Some(TimeSlot {
            start: at(21, 8),
            end: at(21, 9),
        }),
    }];
    budget
}

/// An occurrence of a weekly retrospective the server account organizes,
/// twenty-two days out, for which Ada proposed the next morning.
fn proposed_occurrence() -> Event {
    use mailypoppins::calendar_model::{EventKind, TimeSlot};
    let mut retro = proposed();
    retro.id = "ev-retro-22".into();
    retro.uid = "retro@example.com".into();
    retro.summary = "Retrospective".into();
    retro.kind = EventKind::Occurrence;
    retro.series_master_id = Some("ev-retro".into());
    retro.recurrence_id = Some(at(22, 14).to_rfc3339());
    retro.recurrence = Some("Weekly".into());
    retro.time = EventTime::timed(at(22, 14), at(22, 15), "Europe/Berlin").unwrap();
    retro.attendees[0].proposed_time = Some(TimeSlot {
        start: at(23, 8),
        end: at(23, 9),
    });
    retro
}

/// A seeded root, its daemon, the calendar fake's log and the fake servers
/// [`IMIP`] sends over.
struct Slice {
    tmp: TempDir,
    ledger: TempDir,
    daemon: Option<DaemonFixture>,
    wire: WireServers,
}

impl Slice {
    fn start() -> Slice {
        Slice::start_refusing(&[])
    }

    /// A slice whose SMTP server answers the `RCPT` of each of `refused`
    /// with its reply, for good: a `5xx` refuses, a `4xx` defers.
    fn start_refusing(refused: &[(&str, &str)]) -> Slice {
        Slice::start_with(refused, seed_outlook)
    }

    /// The slice with the account without a backend also holding the sent
    /// copies of two invitations it organised (PERSO-204).
    fn start_organised() -> Slice {
        Slice::start_organised_refusing(&[])
    }

    /// The same, the SMTP server answering the `RCPT` of each of `refused`
    /// with its reply, for good.
    fn start_organised_refusing(refused: &[(&str, &str)]) -> Slice {
        Slice::start_organised_with(|wire| refuse_all(wire, refused))
    }

    /// The same, with what `setup` makes of the fake servers.
    fn start_organised_with(setup: impl FnOnce(&WireServers)) -> Slice {
        Slice::start_wired(setup, |root| {
            seed_outlook(root);
            support::calendar_fixture::seed_organised(root);
        })
    }

    fn start_with(refused: &[(&str, &str)], seed_root: impl FnOnce(&Path)) -> Slice {
        Slice::start_wired(|wire| refuse_all(wire, refused), seed_root)
    }

    /// The root `seed_root` writes, [`IMIP`] moved onto the fake servers and
    /// the daemon over it; `setup` makes what it tests of the servers once
    /// the daemon's first drain has run ([`WireServers::await_startup_drain`]).
    fn start_wired(setup: impl FnOnce(&WireServers), seed_root: impl FnOnce(&Path)) -> Slice {
        Slice::start_wired_on(IMIP, |spec| spec, setup, seed_root)
    }

    /// A slice whose calendar fake does not schedule, its writes owing the
    /// iTIP the daemon mails, with [`SERVER`] on the fake servers, whose
    /// SMTP answers the `RCPT` of each of `refused` with its reply
    /// (PERSO-348).
    fn start_unscheduled(refused: &[(&str, &str)]) -> Slice {
        Slice::start_wired_on(
            SERVER,
            |mut spec| {
                spec["owes_itip"] = json!(true);
                spec
            },
            |wire| refuse_all(wire, refused),
            seed_outlook,
        )
    }

    /// [`Slice::start_wired`] with `account` on the fake servers and the
    /// calendar fake's spec as `spec` makes it.
    fn start_wired_on(
        account: &str,
        spec: impl FnOnce(Value) -> Value,
        setup: impl FnOnce(&WireServers),
        seed_root: impl FnOnce(&Path),
    ) -> Slice {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tempfile::tempdir().unwrap();
        seed_root(tmp.path());
        let wire = WireServers::start();
        wire.wire(tmp.path(), account);
        let events = [weekly(), vec![proposed(), proposed_occurrence()]].concat();
        let written = fake_spec_with(&ledger.path().join("calendar.jsonl"), false, events);
        let spec =
            spec(serde_json::from_str(&written).expect("the fake's spec is JSON")).to_string();
        let env = [(FAKE_CALENDAR_ENV, spec.as_str())];
        let daemon = DaemonFixture::start_with(tmp.path(), None, &env);
        wire.await_startup_drain(tmp.path(), account);
        setup(&wire);
        Slice {
            tmp,
            ledger,
            daemon: Some(daemon),
            wire,
        }
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    fn run(&self, args: &[&str]) -> Output {
        self.daemon.as_ref().unwrap().mp_routed(args)
    }

    /// `mp <args>`, which must succeed; its stdout without colour.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "mp {} failed:\n{}\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        plain(&String::from_utf8_lossy(&out.stdout))
    }

    /// `mp <args>`, which must fail; its stderr.
    fn err(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            !out.status.success(),
            "mp {} succeeded:\n{}",
            args.join(" "),
            String::from_utf8_lossy(&out.stdout)
        );
        plain(&String::from_utf8_lossy(&out.stderr))
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).expect("JSON on stdout")
    }

    /// What the calendar fake was answered, in order.
    fn answers(&self) -> Vec<RecordedResponse> {
        std::fs::read_to_string(self.ledger.path().join("calendar.jsonl"))
            .map(|text| {
                text.lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The SMTP server answers the `RCPT` of each of `refused` with its reply,
/// for good.
fn refuse_all(wire: &WireServers, refused: &[(&str, &str)]) {
    for (address, reply) in refused {
        wire.smtp
            .answer_for(address, SmtpStep::Rcpt, Some(SmtpAnswer::reply(reply)));
    }
}

impl Drop for Slice {
    fn drop(&mut self) {
        if let Some(daemon) = self.daemon.take() {
            daemon.stop();
        }
    }
}

/// `text` without its ANSI colour sequences.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            chars.by_ref().find(|c| *c == 'm');
        } else {
            out.push(c);
        }
    }
    out
}

/// The day `days` from today, in UTC.
fn date(days: u64) -> NaiveDate {
    Utc::now().date_naive() + Days::new(days)
}

/// The text of `--on`/`--from` for the day `days` from today.
fn on(days: u64) -> String {
    format!("+{days}")
}

/// A view's days: each heading's date, and the event lines under it.
fn by_day(text: &str) -> BTreeMap<NaiveDate, Vec<String>> {
    let mut days = BTreeMap::new();
    let mut current = None;
    for line in text.lines() {
        if let Some(day) = line
            .get(4..14)
            .and_then(|raw| NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok())
            .filter(|_| !line.starts_with(' '))
        {
            current = Some(day);
            days.insert(day, Vec::new());
        } else if let (Some(day), true) = (current, line.starts_with("  ")) {
            days.get_mut(&day).unwrap().push(line.trim().to_string());
        }
    }
    days
}

/// The summaries of a day's event lines, in order.
fn summaries(lines: &[String]) -> Vec<&str> {
    [
        "Weekly sync",
        "Project review",
        "LOC Day planning",
        "Holiday",
        "Board meeting",
    ]
    .into_iter()
    .flat_map(|summary| {
        lines
            .iter()
            .enumerate()
            .filter(move |(_, line)| line.contains(summary))
            .map(move |(n, _)| (n, summary))
    })
    .collect::<BTreeMap<_, _>>()
    .into_values()
    .collect()
}

fn row_of(root: &Path, account: &str) -> i64 {
    read_fixture::store(root, account)
        .conn()
        .query_row("SELECT id FROM messages LIMIT 1", [], |row| row.get(0))
        .unwrap()
}

/// `mp calendar rebuild`, `list`, `view`, `hide` and `show`.
#[test]
fn calendar_list_view_hide_and_show_through_the_cli() {
    let slice = Slice::start();

    let rebuilt = slice.ok(&["calendar", "rebuild", "-A", SERVER]);
    assert!(
        rebuilt.contains(
            "server calendar: 2 calendar(s), 6 event(s) synced, 0 removed, 2 baseline(s)"
        ),
        "{rebuilt}"
    );
    let rebuilt = slice.ok(&["calendar", "rebuild", "-A", IMIP]);
    assert!(!rebuilt.contains("server calendar"), "{rebuilt}");

    // The list: one line per calendar, the default marked.
    let listed = slice.ok(&["calendar", "list"]);
    let rows: Vec<Vec<&str>> = listed
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert_eq!(
        rows,
        [
            vec![
                SERVER,
                "Calendar",
                "cal-main",
                "graph",
                "visible",
                "#3b82f6",
                "(default)"
            ],
            vec![
                SERVER,
                "Holidays",
                "cal-second",
                "graph",
                "visible",
                "#3b82f6"
            ],
            vec![SERVER, "Invitations", "imip", "none", "visible", "-"],
            vec![IMIP, "Invitations", "imip", "none", "visible", "-"],
            vec![OUTLOOK, "Invitations", "imip", "none", "visible", "-"],
        ]
    );
    let one = slice.json(&["calendar", "list", "-A", IMIP, "--json"]);
    assert_eq!(one["calendars"].as_array().unwrap().len(), 1, "{one}");
    assert_eq!(one["calendars"][0]["id"], "imip");

    // The agenda: today through fourteen days out, only the days with events,
    // the server's copy of the meeting and not its invitation mail.
    let agenda = by_day(&slice.ok(&["calendar", "view", "--zone", "UTC"]));
    let expected: BTreeMap<NaiveDate, Vec<&str>> = [
        (date(1), vec!["Weekly sync"]),
        (date(2), vec!["Board meeting"]),
        (date(3), vec!["Project review"]),
        (date(4), vec!["LOC Day planning"]),
        (date(5), vec!["Holiday"]),
        (date(6), vec!["Holiday"]),
        (date(8), vec!["Weekly sync"]),
    ]
    .into_iter()
    .collect();
    let seen: BTreeMap<NaiveDate, Vec<&str>> = agenda
        .iter()
        .map(|(day, lines)| (*day, summaries(lines)))
        .collect();
    assert_eq!(seen, expected, "{agenda:?}");
    let meeting = &agenda[&date(3)][0];
    assert!(
        meeting.starts_with("09:00-10:00  ? Project review"),
        "{meeting}"
    );
    assert!(meeting.ends_with("[evoqs/Calendar]"), "{meeting}");
    assert!(
        agenda[&date(5)][0].starts_with("all day"),
        "{:?}",
        agenda[&date(5)]
    );
    assert!(agenda[&date(4)][0].contains("@ Room 4.12  [perso/Invitations]"));

    // One account, and an agenda range of its own.
    let evoqs = by_day(&slice.ok(&[
        "calendar",
        "view",
        "--zone",
        "UTC",
        "-A",
        SERVER,
        "--from",
        &on(2),
        "--to",
        &on(5),
    ]));
    assert_eq!(
        evoqs.keys().copied().collect::<Vec<_>>(),
        [date(3), date(5)]
    );

    // A day: its events by start.
    let day = slice.ok(&["calendar", "view", "day", "--on", &on(3), "--zone", "UTC"]);
    let day = by_day(&day);
    assert_eq!(day.len(), 1);
    assert_eq!(summaries(&day[&date(3)]), ["Project review"]);
    let empty = slice.ok(&["calendar", "view", "day", "--on", &on(7), "--zone", "UTC"]);
    assert!(empty.contains("  no events"), "{empty}");

    // A week: Monday to Sunday around the second occurrence, every day listed.
    let week_text = slice.ok(&["calendar", "view", "week", "--on", &on(8), "--zone", "UTC"]);
    let week = by_day(&week_text);
    let monday = date(8) - Days::new(u64::from(date(8).weekday().num_days_from_monday()));
    assert_eq!(
        week.keys().copied().collect::<Vec<_>>(),
        (0..7).map(|n| monday + Days::new(n)).collect::<Vec<_>>(),
        "{week_text}"
    );
    assert!(
        summaries(&week[&date(8)]).contains(&"Weekly sync"),
        "{week_text}"
    );
    assert!(week_text.starts_with(&format!("Week {}", monday.iso_week().week())));

    // The raw answer.
    let raw = slice.json(&["calendar", "view", "--zone", "UTC", "-A", SERVER, "--json"]);
    assert_eq!(raw["zone"], "UTC");
    assert!(
        raw["range"]["start"].is_string() && raw["window"]["end"].is_string(),
        "{raw}"
    );
    let ids: Vec<&str> = raw["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["ev-weekly-1", "ev-meeting", "ev-holiday", "ev-weekly-2"]
    );
    let only = slice.json(&[
        "calendar",
        "view",
        "--zone",
        "UTC",
        "--calendar",
        "cal-second",
        "--json",
    ]);
    assert_eq!(only["events"].as_array().unwrap().len(), 1, "{only}");

    // Hidden: out of the views, back with --hidden, and shown again.
    let hidden = slice.ok(&["calendar", "hide", "cal-second", "-A", SERVER]);
    assert!(hidden.contains("evoqs/cal-second is hidden"), "{hidden}");
    let agenda = slice.ok(&["calendar", "view", "--zone", "UTC"]);
    assert!(!agenda.contains("Holiday"), "{agenda}");
    let all = slice.ok(&["calendar", "view", "--zone", "UTC", "--hidden"]);
    assert!(all.contains("Holiday"), "{all}");
    assert!(slice
        .ok(&["calendar", "list", "-A", SERVER])
        .contains("cal-second  graph  hidden"));
    let shown = slice.ok(&["calendar", "show", "cal-second", "-A", SERVER]);
    assert!(shown.contains("evoqs/cal-second is visible"), "{shown}");
    assert!(slice
        .ok(&["calendar", "view", "--zone", "UTC"])
        .contains("Holiday"));

    let unknown = slice.err(&["calendar", "hide", "nope", "-A", SERVER]);
    assert!(unknown.contains("nope"), "{unknown}");
    let bad_date = slice.err(&["calendar", "view", "--on", "someday"]);
    assert!(bad_date.contains("YYYY-MM-DD"), "{bad_date}");
}

/// `mp event show` and `mp event respond`, on the event and on its invitation mail, on an account
/// whose calendar holds the invitation's event.
#[test]
fn event_show_and_respond_through_the_cli() {
    let slice = Slice::start();
    slice.ok(&["calendar", "rebuild", "-A", SERVER]);

    let card = slice.ok(&["event", "show", "ev-meeting", "-A", SERVER]);
    for line in [
        "Project review",
        "  when        ",
        "  calendar    evoqs/Calendar",
        "  organizer   Ada Lovelace <ada@example.com>",
        "  attendees   sylvain@example.com  required, needs-action",
        "  response    ? needs-action",
        "  id          ev-meeting",
    ] {
        assert!(card.contains(line), "{line:?} in\n{card}");
    }
    let occurrence = slice.ok(&["event", "show", "ev-weekly-2", "-A", SERVER]);
    assert!(
        occurrence.contains("recurrence  one occurrence of a series"),
        "{occurrence}"
    );
    let raw = slice.json(&["event", "show", "ev-meeting", "-A", SERVER, "--json"]);
    assert_eq!(raw["account"], SERVER);
    assert_eq!(raw["event"]["id"], "ev-meeting");
    assert_eq!(raw["event"]["time"]["kind"], "timed");

    let accepted = slice.ok(&[
        "event",
        "respond",
        "ev-meeting",
        "accept",
        "--comment",
        "running late",
        "-A",
        SERVER,
    ]);
    assert!(
        accepted.contains("Accepted ev-meeting: through the server, organizer told"),
        "{accepted}"
    );
    assert!(accepted.contains("comment: running late"), "{accepted}");
    let tentative = slice.json(&[
        "event",
        "respond",
        "ev-meeting",
        "tentative",
        "--no-send-response",
        "-A",
        SERVER,
        "--json",
    ]);
    assert_eq!(tentative["via"], "server");
    assert_eq!(tentative["response"], "tentative");
    assert_eq!(tentative["send_response"], false);
    assert_eq!(tentative["delivered"], false);
    assert_eq!(tentative["comment"], Value::Null);
    // A comment nobody is told of is the daemon's refusal, not a Graph 400.
    let unsent = slice.err(&[
        "event",
        "respond",
        "ev-meeting",
        "decline",
        "--comment",
        "away",
        "--no-send-response",
        "-A",
        SERVER,
    ]);
    assert!(
        unsent.contains("A comment goes to the organizer, so it needs send_response"),
        "{unsent}"
    );
    slice.ok(&["event", "respond", "ev-meeting", "decline", "-A", SERVER]);

    // `mp event respond` on the meeting's invitation mail answers the server event.
    let invited = slice.ok(&[
        "event",
        "respond",
        SERVER_INVITE,
        "accept",
        "--comment",
        "on my way",
    ]);
    assert!(
        invited.contains("Accepted: Project review \u{2014} replied to ada@example.com"),
        "{invited}"
    );

    let answer = |response, comment: Option<&str>, send_response| RecordedResponse {
        event: "ev-meeting".into(),
        response,
        comment: comment.map(str::to_string),
        send_response,
        proposed_time: None,
    };
    assert_eq!(
        slice.answers(),
        [
            answer(Response::Accept, Some("running late"), true),
            answer(Response::Tentative, None, false),
            answer(Response::Decline, None, true),
            answer(Response::Accept, Some("on my way"), true),
        ]
    );

    let unknown = slice.err(&["event", "show", "nope", "-A", SERVER]);
    assert!(unknown.contains("nope"), "{unknown}");
}

/// `mp event show` on a mailed series names the occurrence its organizer
/// cancelled on its own, as the TUI's and the desktop's invitation cards do,
/// and `--json` carries it as `cancelled_instances` (PERSO-346).
#[test]
fn event_show_names_an_occurrence_cancelled_on_its_own() {
    let mail = |message_id: &str, subject: &str, ics: &str| {
        let mut mail = read_fixture::email(
            "Chair <chair@tum.de>",
            "perso@example.com",
            subject,
            "Mon, 6 Jul 2026 10:00:00 +0200",
            "\n",
        );
        mail.message_id = Some(format!("<{message_id}>"));
        mail.calendar_ics = Some(ics.as_bytes().to_vec());
        mail
    };
    let vevent = |method: &str, sequence: u32, lines: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\n\
             UID:jour-fixe@tum.de\r\nSEQUENCE:{sequence}\r\nDTSTAMP:20260701T090000Z\r\n\
             SUMMARY:Jour fixe\r\n{lines}ORGANIZER:mailto:chair@tum.de\r\n\
             ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:perso@example.com\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    let series = vevent(
        "REQUEST",
        0,
        "DTSTART:20270104T090000Z\r\nDTEND:20270104T100000Z\r\nRRULE:FREQ=WEEKLY\r\n",
    );
    let cancel = vevent(
        "CANCEL",
        1,
        "RECURRENCE-ID:20270111T090000Z\r\nDTSTART:20270111T090000Z\r\n",
    );
    let slice = Slice::start_with(&[], |root| {
        seed_outlook(root);
        read_fixture::ingest(
            root,
            IMIP,
            "inbox",
            2,
            &mail("series@tum.de", "Jour fixe", &series),
        );
        read_fixture::ingest(
            root,
            IMIP,
            "inbox",
            3,
            &mail("cancel@tum.de", "Cancelled: Jour fixe", &cancel),
        );
    });
    let event = sent_row(slice.root(), "series@tum.de");

    let card = slice.ok(&["event", "show", &event, "-A", IMIP]);
    assert!(
        card.contains("1 occurrence(s) cancelled: 2027-01-11T09:00"),
        "{card}"
    );
    let raw = slice.json(&["event", "show", &event, "-A", IMIP, "--json"]);
    let cancelled = raw["event"]["cancelled_instances"].as_array().unwrap();
    assert_eq!(cancelled.len(), 1, "{raw}");
    assert!(
        cancelled[0]
            .as_str()
            .unwrap()
            .starts_with("2027-01-11T09:00"),
        "{raw}"
    );
}

/// `mp event respond --propose` proposes a new time with a tentative or a
/// decline, keeping the meeting's length, and prints it; the daemon's
/// refusals reach stderr with exit 1. The organizer's `mp event show` lists
/// the attendee's proposal, and `mp event update --use-proposal` moves the
/// meeting to it, on an occurrence of a series that occurrence alone.
#[test]
fn a_new_time_is_proposed_and_taken_through_the_cli() {
    let slice = Slice::start();
    slice.ok(&["calendar", "rebuild", "-A", SERVER]);
    let start = format!("{}T15:00", day(3).date_naive());
    let proposed = slice.ok(&[
        "event",
        "respond",
        "ev-meeting",
        "tentative",
        "--propose",
        &start,
        "--zone",
        "UTC",
        "-A",
        SERVER,
    ]);
    assert!(
        proposed.contains("Tentative ev-meeting: through the server, organizer told"),
        "{proposed}"
    );
    assert!(proposed.contains("proposed: "), "{proposed}");
    let answers = slice.answers();
    let slot = &answers.last().unwrap().proposed_time.as_ref().unwrap().slot;
    assert_eq!((slot.start, slot.end), (at(3, 15), at(3, 16)));

    let json = slice.json(&[
        "event",
        "respond",
        "ev-meeting",
        "decline",
        "--propose",
        &start,
        "--propose-duration",
        "30m",
        "--zone",
        "UTC",
        "-A",
        SERVER,
        "--json",
    ]);
    assert_eq!(
        json["proposed_time"]["end"],
        (at(3, 15) + chrono::Duration::minutes(30))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    );
    let accept = slice.err(&[
        "event",
        "respond",
        "ev-meeting",
        "accept",
        "--propose",
        &start,
        "-A",
        SERVER,
    ]);
    assert!(accept.contains("not with accept"), "{accept}");
    let silent = slice.err(&[
        "event",
        "respond",
        "ev-meeting",
        "tentative",
        "--propose",
        &start,
        "--no-send-response",
        "-A",
        SERVER,
    ]);
    assert!(silent.contains("needs send_response"), "{silent}");
    assert_eq!(slice.answers().len(), 2, "a refusal reaches no server");

    let shown = slice.ok(&["event", "show", "ev-budget", "-A", SERVER]);
    assert!(shown.contains("proposes "), "{shown}");
    let nobody = slice.err(&[
        "event",
        "update",
        "ev-budget",
        "--use-proposal",
        "bob@example.com",
        "-A",
        SERVER,
    ]);
    assert!(
        nobody.contains("bob@example.com is not an attendee of Budget"),
        "{nobody}"
    );
    let taken = slice.json(&[
        "event",
        "update",
        "ev-budget",
        "--use-proposal",
        "ADA@example.com",
        "-A",
        SERVER,
        "--json",
    ]);
    let instant = |key: &str| {
        chrono::DateTime::parse_from_rfc3339(taken["event"]["time"][key].as_str().unwrap())
            .unwrap()
            .to_utc()
    };
    assert_eq!((instant("start"), instant("end")), (at(21, 8), at(21, 9)));
    assert_eq!(taken["event"]["time"]["zone"], "Europe/Berlin");

    // On an occurrence of a series the proposal moves that occurrence
    // alone, with no --scope, and a --scope beside it is refused.
    let scoped = slice.err(&[
        "event",
        "update",
        "ev-retro-22",
        "--use-proposal",
        "ada@example.com",
        "--scope",
        "series",
        "-A",
        SERVER,
    ]);
    assert!(scoped.contains("cannot be used with"), "{scoped}");
    let one = slice.json(&[
        "event",
        "update",
        "ev-retro-22",
        "--use-proposal",
        "ada@example.com",
        "-A",
        SERVER,
        "--json",
    ]);
    assert_eq!(one["scope"], "occurrence", "{one}");
    assert_eq!(one["event"]["id"], "ev-retro-22");
    assert_eq!(one["event"]["kind"], "exception");
    let moved = |key: &str| {
        chrono::DateTime::parse_from_rfc3339(one["event"]["time"][key].as_str().unwrap())
            .unwrap()
            .to_utc()
    };
    assert_eq!((moved("start"), moved("end")), (at(23, 8), at(23, 9)));
}

/// `mp event respond` on an invitation mail of an account without a backend still sends the iMIP reply,
/// now through `event.respond`, and refuses `--no-send-response` there.
#[test]
fn mp_invite_still_answers_an_imip_invitation() {
    let slice = Slice::start();
    // Read before the reply is filed beside it.
    let event = format!("imip:{}", row_of(slice.root(), IMIP));

    let silent = slice.err(&[
        "-A",
        IMIP,
        "event",
        "respond",
        IMIP_INVITE,
        "decline",
        "--no-send-response",
    ]);
    assert!(silent.contains("send_response"), "{silent}");

    let replied = slice.ok(&[
        "-A",
        IMIP,
        "event",
        "respond",
        IMIP_INVITE,
        "accept",
        "--comment",
        "gladly",
    ]);
    assert_eq!(
        replied.trim(),
        "\u{2713} Accepted: LOC Day planning \u{2014} replied to chair@tum.de"
    );
    let submitted = slice
        .wire
        .submissions()
        .into_iter()
        .filter(|(_, address, acknowledged)| address == "chair@tum.de" && *acknowledged)
        .count();
    assert_eq!(submitted, 1, "the reply reached the organizer");

    let result = slice.json(&[
        "event",
        "respond",
        &event,
        "tentative",
        "-A",
        IMIP,
        "--json",
    ]);
    assert_eq!(result["via"], "imip", "{result}");
    assert_eq!(result["delivered"], true, "{result}");
    assert_eq!(result["event"], event.as_str());
    assert!(slice.answers().is_empty(), "no server call for a mail");

    // A Graph account sends no iMIP reply: without a server calendar to answer
    // through, its invitation is refused once the selector has resolved.
    let graph = slice.err(&["-A", OUTLOOK, "event", "respond", OUTLOOK_INVITE, "accept"]);
    assert!(
        graph.contains("RSVP is not supported for Graph accounts yet"),
        "{graph}"
    );
}

/// `mp event respond` takes the invitation mail by every received selector
/// form `mp invite` took, not only the full one: `<mailbox>/<message-id>`
/// and the bare `<message-id>` answer the same mail (PERSO-436).
#[test]
fn event_respond_takes_the_short_selector_forms_of_an_invitation_mail() {
    let slice = Slice::start();
    for (selector, answer, said) in [
        ("inbox/loc-day@example.com", "accept", "Accepted"),
        ("loc-day@example.com", "decline", "Declined"),
    ] {
        let replied = slice.ok(&["-A", IMIP, "event", "respond", selector, answer]);
        assert_eq!(
            replied.trim(),
            format!("\u{2713} {said}: LOC Day planning \u{2014} replied to chair@tum.de"),
            "{selector}"
        );
    }
    let submitted = slice
        .wire
        .submissions()
        .into_iter()
        .filter(|(_, address, acknowledged)| address == "chair@tum.de" && *acknowledged)
        .count();
    assert_eq!(submitted, 2, "each form reached the organizer");

    // A message-id the store does not hold is a mail selector all the same,
    // and fails as one rather than as an unknown event.
    let missing = slice.err(&[
        "-A",
        IMIP,
        "event",
        "respond",
        "nobody@example.com",
        "accept",
    ]);
    assert!(missing.contains("no match for"), "{missing}");
}

/// A CalDAV event id is the resource href, which starts with `/` and may
/// hold an `@` in the principal's path and in the UID-named file; `mp event
/// respond` reads it as the event it is, not as an invitation mail's
/// message-id, and the answer reaches `event.respond` (PERSO-436).
#[test]
fn event_respond_reads_a_caldav_href_with_an_at_as_an_event_id() {
    const HREF: &str = "/dav/calendars/user/me@x.com/work/a1b2@host.ics";
    let slice = Slice::start_wired_on(
        IMIP,
        |mut spec| {
            let mut href = event(
                HREF,
                "cal-main",
                "a1b2@host",
                "Standup",
                EventTime::timed(at(4, 9), at(4, 10), "UTC").unwrap(),
            );
            href.own_response = mailypoppins::calendar_model::OwnResponse::NeedsAction;
            spec["events"]
                .as_array_mut()
                .expect("the fake's spec lists its events")
                .push(serde_json::to_value(href).unwrap());
            spec
        },
        |_| {},
        seed_outlook,
    );
    slice.ok(&["calendar", "rebuild", "-A", SERVER]);

    let accepted = slice.ok(&["event", "respond", HREF, "accept", "-A", SERVER]);
    assert!(
        accepted.contains(&format!("Accepted {HREF}: through the server")),
        "{accepted}"
    );
    assert_eq!(
        slice.answers(),
        [RecordedResponse {
            event: HREF.into(),
            response: Response::Accept,
            comment: None,
            send_response: true,
            proposed_time: None,
        }]
    );
}

/// An iMIP reply the organizer's server refused is a failure on both paths:
/// `--json` still prints the object, `"delivered": false`, and exits 1 with
/// the same error on stderr (PERSO-200).
#[test]
fn an_undelivered_imip_reply_fails_with_and_without_json() {
    let slice = Slice::start_refusing(&[("chair@tum.de", "550 5.1.1 no such mailbox")]);
    let event = format!("imip:{}", row_of(slice.root(), IMIP));

    let out = slice.run(&["event", "respond", &event, "accept", "-A", IMIP, "--json"]);
    assert!(!out.status.success(), "--json exited 0");
    let result: Value = serde_json::from_slice(&out.stdout).expect("the object on stdout");
    assert_eq!(result["via"], "imip", "{result}");
    assert_eq!(result["delivered"], false, "{result}");
    let stderr = plain(&String::from_utf8_lossy(&out.stderr));
    assert!(stderr.contains("Failed to send the RSVP"), "{stderr}");

    let plain_err = slice.err(&["event", "respond", &event, "decline", "-A", IMIP]);
    assert!(plain_err.contains("Failed to send the RSVP"), "{plain_err}");
}

/// An answer whose reply the organizer's server deferred waits in the
/// outbox, which is no failure: `mp event respond` exits 0 on an event and on its invitation mail alike,
/// print the answer with the organizer as waiting in the outbox, and
/// `--json` names them under `queued` (PERSO-348, review).
#[test]
fn a_deferred_reply_waits_in_the_outbox_and_exits_zero() {
    let slice = Slice::start_refusing(&[("chair@tum.de", "451 4.3.0 try again later")]);
    let event = format!("imip:{}", row_of(slice.root(), IMIP));
    let waits = "chair@tum.de (To): ";
    let invited = slice.ok(&["-A", IMIP, "event", "respond", IMIP_INVITE, "accept"]);
    assert!(
        invited.contains(waits) && invited.contains("waits in the outbox"),
        "{invited}"
    );
    let printed = slice.ok(&["event", "respond", &event, "tentative", "-A", IMIP]);
    assert!(
        printed.contains(waits) && printed.contains("waits in the outbox"),
        "{printed}"
    );
    let result = slice.json(&["event", "respond", &event, "decline", "-A", IMIP, "--json"]);
    assert_eq!(result["delivered"], false, "{result}");
    assert_eq!(result["queued"][0]["address"], "chair@tum.de", "{result}");
}

/// On a CalDAV server that does not schedule, the answer is on the server
/// whatever became of the reply mp mailed: one the organizer's server
/// refused for good exits 0 and names the organizer with the reason, in
/// `mp event respond` on an event and on its invitation mail alike, and neither says the reply
/// has not reached the organizer "yet", as nothing will send it again
/// (PERSO-348, review).
#[test]
fn a_refused_reply_on_a_server_that_does_not_schedule_keeps_the_answer() {
    let slice = Slice::start_unscheduled(&[("ada@example.com", "550 5.1.1 no such user")]);
    slice.ok(&["calendar", "rebuild", "-A", SERVER]);
    let refused = "ada@example.com (To): 550 5.1.1 no such user; refused for good";
    let printed = slice.ok(&["event", "respond", "ev-meeting", "accept", "-A", SERVER]);
    assert!(printed.contains(refused), "{printed}");
    assert!(
        printed.contains(": the iMIP reply did not reach the organizer\n"),
        "{printed}"
    );
    let invited = slice.ok(&["event", "respond", SERVER_INVITE, "decline"]);
    assert!(invited.contains(refused), "{invited}");
    assert!(
        invited.contains(" \u{2014} the reply to ada@example.com did not reach them\n"),
        "{invited}"
    );
}

/// On a CalDAV server that does not schedule, `mp event create` prints who
/// took the invitation mp mailed and each attendee it did not reach, with
/// the SMTP server's reason (PERSO-348).
#[test]
fn event_create_names_whom_the_invitation_mail_did_not_reach() {
    let slice = Slice::start_unscheduled(&[("ada@example.com", "550 5.1.1 no such user")]);
    slice.ok(&["calendar", "rebuild", "-A", SERVER]);
    let start = format!("{}T14:00", day(10).date_naive());
    let printed = slice.ok(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--summary",
        "Planning",
        "--start",
        &start,
        "--duration",
        "1h",
        "--zone",
        "Europe/Berlin",
        "--to",
        "ada@example.com",
        "--room",
        "room-1@example.com",
    ]);
    assert!(
        printed.contains("invited: room-1@example.com\n"),
        "{printed}"
    );
    assert!(
        printed.contains("ada@example.com (To): 550 5.1.1 no such user"),
        "{printed}"
    );
}

/// `mp event create` sends the event the flags name through `event.create`,
/// prints the server's event with the people it invited, and a rerun with
/// the transaction id the JSON answer carries creates nothing more; a
/// mistake in the flags is the daemon's sentence and exit 1.
#[test]
fn event_create_through_the_cli() {
    let slice = Slice::start();
    slice.ok(&["calendar", "rebuild", "-A", SERVER]);
    let start = format!("{}T14:00", day(10).date_naive());

    let printed = slice.ok(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--summary",
        "Planning",
        "--start",
        &start,
        "--duration",
        "1h",
        "--zone",
        "Europe/Berlin",
        "--to",
        "ada@example.com",
        "--room",
        "room-1@example.com",
        "--teams",
        "--reminder",
        "10",
    ]);
    assert!(printed.contains("Created Planning ("), "{printed}");
    assert!(
        printed.contains("invited: ada@example.com, room-1@example.com"),
        "{printed}"
    );
    assert!(
        printed.contains("  calendar    evoqs/Calendar"),
        "{printed}"
    );

    let created = slice.json(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--summary",
        "Away",
        "--start",
        &day(12).date_naive().to_string(),
        "--end",
        &day(13).date_naive().to_string(),
        "--no-reminder",
        "--show-as",
        "oof",
        "--json",
    ]);
    assert_eq!(created["event"]["time"]["kind"], "all-day");
    assert_eq!(created["event"]["show_as"], "oof", "{created}");
    assert!(created["event"].get("reminder").is_none(), "{created}");
    let transaction_id = created["transaction_id"].as_str().unwrap().to_string();
    let id = created["event"]["id"].as_str().unwrap().to_string();
    let again = slice.json(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--summary",
        "Away",
        "--start",
        &day(12).date_naive().to_string(),
        "--transaction-id",
        &transaction_id,
        "--json",
    ]);
    assert_eq!(again["event"]["id"], id.as_str());

    let refused = slice.err(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--summary",
        "Late",
        "--start",
        &start,
    ]);
    assert!(refused.contains("needs --end or --duration"), "{refused}");

    let no_teams = slice.err(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--calendar",
        "cal-second",
        "--summary",
        "Call",
        "--start",
        &start,
        "--duration",
        "30m",
        "--teams",
    ]);
    assert!(
        no_teams.contains("The calendar Holidays of evoqs offers no Teams meetings"),
        "{no_teams}"
    );

    // The invitation-by-mail flags need an account without a server
    // calendar (PERSO-437), and are refused by name before a call.
    let by_mail = slice.err(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--summary",
        "Call",
        "--start",
        &start,
        "--duration",
        "30m",
        "--cc",
        "ada@example.com",
        "--uid",
        "earlier@example.com",
    ]);
    assert_eq!(
        by_mail.lines().last().unwrap_or_default(),
        format!(
            "Error: {SERVER} creates the event in its server calendar, whose server sends the \
             invitations, so it takes no --cc, --uid: they are for an invitation mailed from an \
             account without a server calendar; --optional invites an optional attendee"
        )
    );
}

/// `mp event update --clear-attendees` removes every attendee, as emptying
/// the attendee lists of the TUI's and the desktop's form does, and is
/// refused beside a new list (PERSO-348).
#[test]
fn event_update_clears_the_attendees() {
    let slice = Slice::start();
    slice.ok(&["calendar", "rebuild", "-A", SERVER]);
    let start = format!("{}T14:00", day(10).date_naive());
    let meeting = slice.json(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--summary",
        "Planning",
        "--start",
        &start,
        "--duration",
        "1h",
        "--to",
        "ada@example.com",
        "--json",
    ]);
    let id = meeting["event"]["id"].as_str().unwrap().to_string();
    let cleared = slice.json(&[
        "event",
        "update",
        &id,
        "-A",
        SERVER,
        "--clear-attendees",
        "--json",
    ]);
    assert!(
        cleared["event"]["attendees"]
            .as_array()
            .is_none_or(|attendees| attendees.is_empty()),
        "{cleared}"
    );
    let both = slice.err(&[
        "event",
        "update",
        &id,
        "-A",
        SERVER,
        "--clear-attendees",
        "--to",
        "ada@example.com",
    ]);
    assert!(both.contains("cannot be used with"), "{both}");
}

/// `mp event update` sends only the fields its flags name and prints the
/// changed event; an attendee may change their copy's show-as and reminder
/// and nothing else; `mp event cancel` tells the attendees and names them,
/// `mp event delete` removes an event that tells nobody, and a live meeting
/// is refused a delete with the daemon's sentence and exit 1.
#[test]
fn event_update_cancel_and_delete_through_the_cli() {
    let slice = Slice::start();
    slice.ok(&["calendar", "rebuild", "-A", SERVER]);
    let start = format!("{}T14:00", day(10).date_naive());
    let meeting = slice.json(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--summary",
        "Planning",
        "--start",
        &start,
        "--duration",
        "1h",
        "--zone",
        "Europe/Berlin",
        "--location",
        "Room 1",
        "--to",
        "ada@example.com",
        "--json",
    ]);
    let id = meeting["event"]["id"].as_str().unwrap().to_string();

    let moved = format!("{}T16:00", day(10).date_naive());
    let printed = slice.ok(&[
        "event",
        "update",
        &id,
        "-A",
        SERVER,
        "--start",
        &moved,
        "--clear-location",
        "--summary",
        "Planning, moved",
    ]);
    assert!(
        printed.contains(&format!("Updated Planning, moved ({id})")),
        "{printed}"
    );
    let shown = slice.json(&["event", "show", &id, "-A", SERVER, "--json"]);
    assert_eq!(shown["event"]["summary"], "Planning, moved");
    assert!(shown["event"].get("location").is_none(), "{shown}");
    let reminder = slice.json(&[
        "event",
        "update",
        &id,
        "-A",
        SERVER,
        "--reminder",
        "5",
        "--json",
    ]);
    assert_eq!(reminder["event"]["reminder"], 5);
    assert_eq!(reminder["event"]["summary"], "Planning, moved");

    let attendee = slice.err(&[
        "event",
        "update",
        "ev-meeting",
        "-A",
        SERVER,
        "--summary",
        "Mine now",
    ]);
    assert!(
        attendee.contains("Only the organizer can change this event"),
        "{attendee}"
    );
    let own_copy = slice.json(&[
        "event",
        "update",
        "ev-meeting",
        "-A",
        SERVER,
        "--show-as",
        "free",
        "--json",
    ]);
    assert_eq!(own_copy["event"]["show_as"], "free");

    let live = slice.err(&["event", "delete", &id, "-A", SERVER]);
    assert!(live.contains("cancel it to tell them"), "{live}");
    let cancelled = slice.ok(&[
        "event",
        "cancel",
        &id,
        "-A",
        SERVER,
        "--comment",
        "Postponed",
    ]);
    assert!(
        cancelled.contains(&format!("Cancelled {id}")),
        "{cancelled}"
    );
    assert!(cancelled.contains("told: ada@example.com"), "{cancelled}");

    let solo = slice.json(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--summary",
        "Focus",
        "--start",
        &start,
        "--duration",
        "2h",
        "--json",
    ]);
    let solo = solo["event"]["id"].as_str().unwrap().to_string();
    let nobody = slice.err(&["event", "cancel", &solo, "-A", SERVER]);
    assert!(nobody.contains("invites nobody"), "{nobody}");
    let deleted = slice.json(&["event", "delete", &solo, "-A", SERVER, "--json"]);
    assert_eq!(deleted["event"], solo.as_str());
    let gone = slice.err(&["event", "show", &solo, "-A", SERVER]);
    assert!(gone.contains(&format!("has no event {solo}")), "{gone}");
}

/// `mp event create --repeat` makes a series whose occurrences the views
/// show, `--monthly-by weekday` names the start's week of the month;
/// `mp event update`, `cancel` and `delete` refuse an occurrence without
/// `--scope`, change or remove one occurrence with `--scope occurrence` and
/// the whole series with `--scope series`, and a flag outside its rule is
/// refused before the daemon is asked.
#[test]
fn a_series_through_the_cli() {
    let slice = Slice::start();
    slice.ok(&["calendar", "rebuild", "-A", SERVER]);
    let first = day(10).date_naive();
    let start = format!("{first}T09:00");
    let until = (first + Days::new(14)).to_string();
    let created = slice.json(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--summary",
        "Standup",
        "--start",
        &start,
        "--duration",
        "15m",
        "--zone",
        "UTC",
        "--to",
        "ada@example.com",
        "--repeat",
        "weekly",
        "--until",
        &until,
        "--json",
    ]);
    let master = created["event"]["id"].as_str().unwrap().to_string();
    let weekday = mailypoppins::calendar_model::Weekday::of_date(first).name();
    assert_eq!(created["event"]["kind"], "series-master");
    assert_eq!(
        created["event"]["recurrence"],
        format!("Weekly on {weekday} until {until}")
    );
    let view = slice.json(&[
        "calendar", "view", "-A", SERVER, "--from", "+0", "--to", "+30", "--zone", "UTC", "--json",
    ]);
    let occurrences: Vec<String> = view["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["series_master_id"] == master.as_str())
        .map(|e| e["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(occurrences.len(), 3, "{view}");

    let monthly = slice.json(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--summary",
        "Review",
        "--start",
        &start,
        "--duration",
        "1h",
        "--zone",
        "UTC",
        "--repeat",
        "monthly",
        "--monthly-by",
        "weekday",
        "--count",
        "2",
        "--json",
    ]);
    let index = mailypoppins::calendar_model::WeekIndex::of_date(first).word();
    assert_eq!(
        monthly["event"]["recurrence"],
        format!("Monthly on the {index} {weekday} (2 times)")
    );
    let refused = slice.err(&[
        "event",
        "create",
        "-A",
        SERVER,
        "--summary",
        "Bad",
        "--start",
        &start,
        "--duration",
        "1h",
        "--repeat",
        "daily",
        "--on",
        "MO",
    ]);
    assert!(refused.contains("--on names the days"), "{refused}");

    let (one, two, three) = (&occurrences[0], &occurrences[1], &occurrences[2]);
    let unscoped = slice.err(&["event", "update", one, "-A", SERVER, "--summary", "x"]);
    assert!(unscoped.contains("name the scope"), "{unscoped}");
    let moved = slice.json(&[
        "event",
        "update",
        two,
        "-A",
        SERVER,
        "--scope",
        "occurrence",
        "--summary",
        "Standup, moved",
        "--json",
    ]);
    assert_eq!(moved["scope"], "occurrence");
    assert_eq!(moved["event"]["kind"], "exception");
    let renamed = slice.ok(&[
        "event",
        "update",
        one,
        "-A",
        SERVER,
        "--scope",
        "series",
        "--summary",
        "Daily standup",
    ]);
    assert!(
        renamed.contains(&format!("Updated Daily standup ({master})")),
        "{renamed}"
    );
    let shown = slice.json(&["event", "show", three, "-A", SERVER, "--json"]);
    assert_eq!(shown["event"]["summary"], "Daily standup");

    let cancelled = slice.ok(&[
        "event",
        "cancel",
        one,
        "-A",
        SERVER,
        "--scope",
        "occurrence",
    ]);
    assert!(
        cancelled.contains(&format!("Cancelled the occurrence {one}")),
        "{cancelled}"
    );
    let all = slice.ok(&["event", "cancel", two, "-A", SERVER, "--scope", "series"]);
    assert!(
        all.contains(&format!("Cancelled the series of {two}")),
        "{all}"
    );
    let gone = slice.err(&["event", "show", three, "-A", SERVER]);
    assert!(gone.contains("has no event"), "{gone}");
    let solo = monthly["event"]["id"].as_str().unwrap().to_string();
    let deleted = slice.json(&[
        "event", "delete", &solo, "-A", SERVER, "--scope", "series", "--json",
    ]);
    assert_eq!(deleted["scope"], "series");
}

/// The `imip:` id of the sent invitation whose `Message-ID` holds `needle`.
fn sent_row(root: &Path, needle: &str) -> String {
    let id: i64 = read_fixture::store(root, IMIP)
        .conn()
        .query_row(
            "SELECT id FROM messages WHERE message_id LIKE ?1",
            [format!("%{needle}%")],
            |row| row.get(0),
        )
        .unwrap();
    format!("imip:{id}")
}

/// `mp event update` and `mp event cancel` reach an invitation the account
/// organised by mail (PERSO-204): the update prints the new version, a
/// cancel names who was told, and `--occurrence` cancels one occurrence of
/// a series.
#[test]
fn an_invitation_the_account_organised_changes_through_the_cli() {
    let slice = Slice::start_organised();
    let meeting = sent_row(slice.root(), "budget-review");
    let series = sent_row(slice.root(), "own-weekly");

    let updated = slice.json(&[
        "event",
        "update",
        &meeting,
        "--location",
        "Room 1.01",
        "-A",
        IMIP,
        "--json",
    ]);
    assert_eq!(updated["event"]["location"], "Room 1.01", "{updated}");
    let current = updated["event"]["id"].as_str().unwrap().to_string();
    assert_ne!(current, meeting, "the update's sent copy is the event now");

    let unsent = slice.err(&["event", "update", &current, "--reminder", "10", "-A", IMIP]);
    assert!(unsent.contains("an invitation mail carries"), "{unsent}");

    // An empty --occurrence (an unset shell variable) is refused, never read
    // as the whole series.
    let blank = slice.err(&["event", "cancel", &series, "--occurrence", "", "-A", IMIP]);
    assert!(blank.contains("name the occurrence"), "{blank}");

    let occurrence = at(13, 8).to_rfc3339();
    let one = slice.ok(&[
        "event",
        "cancel",
        &series,
        "--occurrence",
        &occurrence,
        "-A",
        IMIP,
    ]);
    assert_eq!(
        one.trim(),
        format!("\u{2713} Cancelled the occurrence {series}\n  told: ada@example.com")
    );

    let all = slice.ok(&[
        "event",
        "cancel",
        &current,
        "--comment",
        "Numbers not in yet",
        "-A",
        IMIP,
    ]);
    assert_eq!(
        all.trim(),
        format!("\u{2713} Cancelled {current}\n  told: ada@example.com, bob@example.com")
    );
    let again = slice.err(&["event", "cancel", &current, "-A", IMIP]);
    assert!(again.contains("cancelled already"), "{again}");
}

/// `mp event cancel` on an invitation the account organised that invites
/// nobody but the account itself, here once an update dropped every other
/// attendee, says no mail was sent and why, rather than naming who was
/// told (PERSO-389).
#[test]
fn an_invitation_to_nobody_else_is_cancelled_without_mail_through_the_cli() {
    let slice = Slice::start_organised();
    let meeting = sent_row(slice.root(), "budget-review");
    let updated = slice.json(&[
        "event",
        "update",
        &meeting,
        "--to",
        "perso@example.com",
        "-A",
        IMIP,
        "--json",
    ]);
    let current = updated["event"]["id"].as_str().unwrap().to_string();

    let cancelled = slice.ok(&["event", "cancel", &current, "-A", IMIP]);
    assert_eq!(
        cancelled.trim(),
        format!("\u{2713} Cancelled {current}\n  no mail was sent: nobody else was invited")
    );
    let shown = slice.json(&["event", "show", &current, "-A", IMIP, "--json"]);
    assert_eq!(shown["event"]["cancelled"], true, "{shown}");
}

/// A Graph account cancels no invitation by mail, one to nobody else
/// included: the refusal comes before anything is filed, so no local Sent
/// copy exists for the Graph Sent Items sync to prune as vanished and
/// leave the event live again (PERSO-389).
#[test]
fn a_graph_account_cancels_no_invitation_by_mail() {
    let slice = Slice::start_organised();
    let invitation = format!("imip:{}", row_of(slice.root(), OUTLOOK));
    let refused = slice.err(&["event", "cancel", &invitation, "-A", OUTLOOK]);
    assert!(
        refused.contains(
            "Changing or cancelling an invitation by mail is not supported for Graph accounts"
        ),
        "{refused}"
    );
    let sent: i64 = read_fixture::store(slice.root(), OUTLOOK)
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE mailbox <> 'inbox'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(sent, 0, "nothing was filed for {OUTLOOK}");
}

/// `mp event update` on an invitation mail prints the attendees the server
/// refused it for, as `mp draft send` prints a refused recipient.
#[test]
fn an_invitation_update_names_the_attendees_the_server_refused() {
    let slice = Slice::start_organised_refusing(&[("cy@example.com", "550 no such user")]);
    let meeting = sent_row(slice.root(), "budget-review");
    let out = slice.ok(&[
        "event",
        "update",
        &meeting,
        "--to",
        "ada@example.com",
        "--to",
        "cy@example.com",
        "-A",
        IMIP,
    ]);
    assert!(
        out.contains("\u{2717} cy@example.com (To): 550 no such user"),
        "{out}"
    );
}

/// `mp event update` and `mp event cancel` name each attendee an
/// invitation mail's message did not reach yet under what became of them:
/// waiting in the outbox for a later sync, parked with no verdict, or
/// refused for good.
#[test]
fn an_invitation_change_says_who_waits_in_the_outbox_and_who_was_refused() {
    let slice = Slice::start_organised_refusing(&[
        ("cy@example.com", "550 no such user"),
        ("bob@example.com", "451 4.7.1 try again later"),
    ]);
    let meeting = sent_row(slice.root(), "budget-review");
    let out = slice.ok(&[
        "event",
        "update",
        &meeting,
        "--to",
        "ada@example.com",
        "--to",
        "cy@example.com",
        "-A",
        IMIP,
    ]);
    assert!(
        out.contains(
            "\u{2717} cy@example.com (To): 550 no such user; refused for good, \
             so they will not get it"
        ),
        "{out}"
    );
    assert!(
        out.contains(
            "\u{29d7} bob@example.com (To): 451 4.7.1 try again later; waits \
             in the outbox and goes out with a later sync"
        ),
        "{out}"
    );

    // The server takes the message for Bob and hangs up before its verdict.
    let parked = Slice::start_organised_with(|wire| {
        wire.smtp.answer_for(
            "bob@example.com",
            SmtpStep::Message,
            Some(SmtpAnswer::HangUp),
        )
    });
    let meeting = sent_row(parked.root(), "budget-review");
    let out = parked.ok(&["event", "cancel", &meeting, "-A", IMIP]);
    assert!(out.contains("told: ada@example.com"), "{out}");
    assert!(
        out.contains(&format!(
            "? bob@example.com (To): {}; parked in the outbox with no verdict, so they may \
             have it: check, then find its row with mp outbox list -A {IMIP}, then mp outbox retry \
             -A {IMIP} <id> or mp outbox discard -A {IMIP} <id>",
            "the connection closed before the server answered"
        )),
        "{out}"
    );
}
