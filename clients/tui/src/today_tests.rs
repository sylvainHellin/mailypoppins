//! The sidebar's today agenda (PERSO-429) in the TUI: when it reads
//! `calendar.view`, what it keeps of the answer, and that a failed read
//! leaves it empty without an error on the screen.
//!
//! The daemon is a door that answers `calendar.list` and `calendar.view`
//! with the events a test gives it, or refuses the view, and records every
//! call.

use std::sync::{Arc, Mutex};

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{json, Value};

use mp_protocol::calendar::CalendarEvent;
use mp_protocol::events::KIND_CALENDAR_CHANGED;
use mp_protocol::state::Bootstrap;
use mp_protocol::EventEnvelope;

use crate::app::{test_clock::PinnedNow, App};
use crate::ui::golden_frames::{calendar_event, timed};

const INSTANCE: &str = "today-tests";

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

#[derive(Clone, Default)]
struct Daemon {
    events: Arc<Mutex<Vec<CalendarEvent>>>,
    refuse: Arc<Mutex<bool>>,
    calls: Calls,
}

impl crate::queries::Queries for Daemon {
    fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_string(), params.clone()));
        match method {
            "calendar.list" => Ok(json!({ "calendars": [] })),
            "calendar.view" if *self.refuse.lock().unwrap() => {
                anyhow::bail!("the calendar cache is unreadable")
            }
            "calendar.view" => Ok(json!({
                "range": {"start": params["start"], "end": params["end"]},
                "zone": "Europe/Berlin",
                "window": {"start": "2026-10-01T00:00:00Z", "end": "2027-03-01T00:00:00Z"},
                "events": *self.events.lock().unwrap(),
            })),
            other => anyhow::bail!("the today door answers no {other}"),
        }
    }
}

impl Daemon {
    fn views(&self) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(method, _)| method == "calendar.view")
            .map(|(_, params)| params.clone())
            .collect()
    }
}

fn at(instant: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(instant)
        .unwrap()
        .with_timezone(&Utc)
}

/// The account `work`, open, in Europe/Berlin, with a session on `daemon`,
/// past the bootstrap at 10.
fn app(daemon: &Daemon) -> App {
    let served = daemon.clone();
    let mut app = App::default_for_tests();
    app.account_config.name = "work".to_string();
    app.accounts = vec![crate::app::AccountState::for_tests("work")];
    app.calendar_view.zone = "Europe/Berlin".parse().unwrap();
    app.session = Some(crate::session::Session::serving(move || served));
    app.apply_bootstrap(&Bootstrap {
        instance_id: INSTANCE.to_string(),
        revision: 10,
        ..Default::default()
    });
    app
}

/// Three timed events of Thursday 2026-12-10 in Berlin, out of start order,
/// an all-day one, one that ends that morning after starting the day before,
/// and one of the Friday.
fn week() -> Vec<CalendarEvent> {
    vec![
        calendar_event(
            "work",
            "cal",
            "e3",
            "Chalk pictures",
            timed("2026-12-10T13:00:00Z", "2026-12-10T14:00:00Z"),
        ),
        calendar_event(
            "work",
            "cal",
            "e1",
            "Q3 ledger with George",
            timed("2026-12-10T09:00:00Z", "2026-12-10T09:30:00Z"),
        ),
        calendar_event(
            "work",
            "cal",
            "all",
            "Fair day",
            mp_protocol::calendar::CalendarEventTime::AllDay {
                start: "2026-12-10".to_string(),
                end: "2026-12-11".to_string(),
            },
        ),
        calendar_event(
            "work",
            "cal",
            "e2",
            "Chimney sweep",
            timed("2026-12-10T09:30:00Z", "2026-12-10T10:00:00Z"),
        ),
        calendar_event(
            "work",
            "cal",
            "night",
            "Night watch",
            timed("2026-12-09T22:00:00Z", "2026-12-10T05:00:00Z"),
        ),
        calendar_event(
            "work",
            "cal",
            "fri",
            "Friday tea",
            timed("2026-12-11T15:00:00Z", "2026-12-11T16:00:00Z"),
        ),
    ]
}

fn ids(app: &App) -> Vec<&str> {
    app.today_events().iter().map(|e| e.id.as_str()).collect()
}

/// Nothing is read while the active account's store is still opening; once
/// it is open one `calendar.view` reads the active account's day in Berlin,
/// and keeps its timed events that start that day, in start order.
#[test]
fn the_first_read_waits_for_the_open_account_and_keeps_todays_timed_events() {
    let _now = PinnedNow::set(at("2026-12-10T08:00:00Z"));
    let daemon = Daemon::default();
    *daemon.events.lock().unwrap() = week();
    let mut app = app(&daemon);
    app.accounts[0].opening = true;
    assert!(!app.today_due());
    assert!(!app.refresh_today_if_due());
    assert!(daemon.views().is_empty());

    app.accounts[0].opening = false;
    assert!(app.today_due());
    assert!(app.refresh_today_if_due());
    let views = daemon.views();
    assert_eq!(views.len(), 1, "{views:?}");
    assert_eq!(views[0]["accounts"], json!(["work"]));
    assert_eq!(views[0]["start"], json!("2026-12-10T00:00:00+01:00"));
    assert_eq!(views[0]["end"], json!("2026-12-11T00:00:00+01:00"));
    assert_eq!(ids(&app), ["e1", "e2", "e3"]);

    // Read for today: the next draw asks nothing.
    assert!(!app.today_due());
    assert!(!app.refresh_today_if_due());
    assert_eq!(daemon.views().len(), 1);
}

/// `calendar.changed` reads the day again at once, once a first read has
/// been made; before it, the event leaves the read to the first frame.
#[test]
fn calendar_changed_reads_the_day_again() {
    let _now = PinnedNow::set(at("2026-12-10T08:00:00Z"));
    let daemon = Daemon::default();
    let mut app = app(&daemon);
    let changed = |revision| EventEnvelope {
        instance_id: INSTANCE.to_string(),
        revision,
        kind: KIND_CALENDAR_CHANGED.to_string(),
        payload: json!({"account": "work"}),
    };
    app.apply_event(&changed(11));
    assert!(daemon.views().is_empty(), "no read before the first frame");

    app.refresh_today_if_due();
    assert_eq!(daemon.views().len(), 1);
    assert!(app.today_events().is_empty());

    *daemon.events.lock().unwrap() = week();
    app.apply_event(&changed(12));
    assert_eq!(daemon.views().len(), 2);
    assert_eq!(ids(&app), ["e1", "e2", "e3"]);
}

/// Past midnight the first draw reads the new day.
#[test]
fn a_new_local_date_reads_the_day_again_at_the_next_draw() {
    let daemon = Daemon::default();
    *daemon.events.lock().unwrap() = week();
    let mut app = app(&daemon);
    {
        // 23:30 in Berlin on the Thursday.
        let _now = PinnedNow::set(at("2026-12-10T22:30:00Z"));
        assert!(app.refresh_today_if_due());
        assert!(!app.refresh_today_if_due());
        assert_eq!(ids(&app), ["e1", "e2", "e3"]);
    }
    // 00:30 in Berlin on the Friday, still the Thursday in UTC.
    let _now = PinnedNow::set(at("2026-12-10T23:30:00Z"));
    assert!(app.today_due());
    assert!(app.refresh_today_if_due());
    let views = daemon.views();
    assert_eq!(views.len(), 2);
    assert_eq!(views[1]["start"], json!("2026-12-11T00:00:00+01:00"));
    assert_eq!(ids(&app), ["fri"]);
    assert_eq!(
        app.today.read_for,
        Some((
            "work".to_string(),
            NaiveDate::from_ymd_opt(2026, 12, 11).unwrap()
        ))
    );
}

/// A read the daemon refuses empties the agenda, which hides the section,
/// and puts nothing on the status line; it is not read again until the next
/// change or the next day.
#[test]
fn a_failed_read_leaves_the_agenda_empty_without_an_error() {
    let _now = PinnedNow::set(at("2026-12-10T08:00:00Z"));
    let daemon = Daemon::default();
    *daemon.events.lock().unwrap() = week();
    let mut app = app(&daemon);
    app.refresh_today_if_due();
    assert_eq!(ids(&app), ["e1", "e2", "e3"]);

    *daemon.refuse.lock().unwrap() = true;
    app.on_calendar_changed();
    assert_eq!(daemon.views().len(), 2);
    assert!(app.today_events().is_empty());
    assert_eq!(app.status_message, None);
    assert!(!app.refresh_today_if_due(), "no retry at every frame");
}

/// An account switch shows no events of the other account, and the next
/// draw reads the new account's day.
#[test]
fn an_account_switch_reads_the_new_accounts_day() {
    let _now = PinnedNow::set(at("2026-12-10T08:00:00Z"));
    let daemon = Daemon::default();
    *daemon.events.lock().unwrap() = week();
    let mut app = app(&daemon);
    app.accounts
        .push(crate::app::AccountState::for_tests("home"));
    app.refresh_today_if_due();
    assert_eq!(ids(&app), ["e1", "e2", "e3"]);

    app.switch_account(1);
    assert!(app.today_events().is_empty(), "work's events under home");
    assert!(app.refresh_today_if_due());
    let views = daemon.views();
    assert_eq!(views.len(), 2);
    assert_eq!(views[1]["accounts"], json!(["home"]));
}
