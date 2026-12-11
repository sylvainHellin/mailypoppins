//! The calendar reminders in the TUI (PERSO-255): the hint bar's count, the
//! reminders overlay and its snooze and dismiss, and a fired reminder on the
//! status line and as a notification.
//!
//! The daemon half is a canned [`Queries`] that holds the waiting list and
//! answers the three reminder calls the way the daemon does; the daemon's own
//! behaviour is `tests/daemon_reminder_slice.rs`'s. The frame is built from
//! [`calendar_fixture`]'s pinned zone with all-day reminders, so no line reads
//! the clock.

use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent};
use insta::assert_snapshot;
use serde_json::{json, Value};

use crate::tui::app::{App, Overlay, View};
use crate::tui::events::Applied;
use crate::tui::glyphs::PILL_RIGHT;
use crate::tui::queries::Queries;
use crate::tui::session::Session;
use crate::tui::ui::golden_frames::{
    calendar_fixture, frame_snapshot, render_buffer, text_rows, HEIGHT, WIDTH,
};

use super::daemon::CallLog;

/// A reminder as the daemon sends it, `presenter` its presenter's kind and
/// connection, if any.
fn reminder(
    event: &str,
    summary: &str,
    start: &str,
    all_day: bool,
    presenter: Option<(&str, u64)>,
) -> Value {
    json!({
        "account": "evoqs",
        "event": event,
        "summary": summary,
        "start": start,
        "all_day": all_day,
        "location": "Room 2.14",
        "minutes_before": 15,
        "presenter": presenter.map(|(kind, _)| kind),
        "presenter_connection": presenter.map(|(_, conn)| conn),
    })
}

/// The daemon's reminder calls over a waiting list: a snooze or a dismissal
/// takes the reminder off it.
struct Reminding {
    log: CallLog,
    waiting: Arc<Mutex<Vec<Value>>>,
}

impl Queries for Reminding {
    fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.log
            .lock()
            .unwrap()
            .push((method.to_string(), params.clone()));
        let mut waiting = self.waiting.lock().unwrap();
        match method {
            "calendar.reminders" => Ok(json!({"reminders": *waiting})),
            "calendar.dismiss_reminder" | "calendar.snooze_reminder" => {
                waiting.retain(|r| r["event"] != params["event"]);
                Ok(
                    json!({"account": params["account"], "event": params["event"],
                          "until": "2026-08-04T09:05:00Z"}),
                )
            }
            other => anyhow::bail!("no {other} here"),
        }
    }
}

fn app_with(waiting: Vec<Value>) -> (App, CallLog) {
    let log = CallLog::default();
    let mut app = calendar_fixture();
    let (log_in, waiting) = (log.clone(), Arc::new(Mutex::new(waiting)));
    app.session = Some(Session::serving(move || Reminding {
        log: log_in,
        waiting,
    }));
    app.apply_bootstrap(&mp_protocol::state::Bootstrap {
        instance_id: "tui-test".to_string(),
        revision: 1,
        connection: TUI_CONNECTION,
        ..Default::default()
    });
    (app, log)
}

/// The daemon's id of the TUI's connection in [`app_with`].
const TUI_CONNECTION: u64 = 3;

fn methods(log: &CallLog) -> Vec<(String, Value)> {
    log.lock().unwrap().clone()
}

fn key(c: char) -> KeyEvent {
    KeyEvent::from(KeyCode::Char(c))
}

fn fired(app: &mut App, revision: u64, payload: Value) -> Applied {
    app.apply_event(&mp_protocol::EventEnvelope {
        instance_id: "tui-test".to_string(),
        revision,
        kind: mp_protocol::events::KIND_CALENDAR_REMINDER.to_string(),
        payload,
    })
}

/// The status line after the reminder pill `badge`, once its closing cap and
/// the gap of at least three cells that parts the pills from the
/// right-aligned hints are checked and skipped; `None` when no row of
/// `frame` holds the pill or the hints stand closer.
fn hints_after_badge<'a>(frame: &'a str, badge: &str) -> Option<&'a str> {
    let rest = frame.lines().find_map(|row| row.split_once(badge))?.1;
    let rest = rest.strip_prefix(' ')?.strip_prefix(PILL_RIGHT.rich)?;
    let hints = rest.trim_start_matches(' ');
    (rest.len() - hints.len() >= 3).then_some(hints)
}

/// The bootstrap reads the waiting reminders, the status line counts them in
/// a pill ahead of the hints, and `R` opens the overlay over them, where the
/// hint bar gives way to the overlay's own footer.
#[test]
fn golden_reminders_overlay() {
    let (mut app, log) = app_with(vec![
        reminder("ev-loc", "LOC Day", "2026-08-05T22:00:00Z", true, None),
        reminder("ev-hol", "Holiday", "2026-08-06T22:00:00Z", true, None),
    ]);
    assert_eq!(methods(&log)[0], ("calendar.reminders".into(), json!({})));
    assert_eq!(app.reminders.len(), 2);
    let frame = frame_snapshot(&mut app, WIDTH, HEIGHT);
    let hints = hints_after_badge(&frame, "\u{25f7} 2 (R)");
    assert!(
        hints.is_some_and(|h| h.starts_with("j/k Events")),
        "{frame}"
    );
    app.handle_key(key('R'));
    assert!(matches!(app.overlay, Overlay::Reminders(_)));
    assert_snapshot!(frame_snapshot(&mut app, WIDTH, HEIGHT));
}

/// The Calendar view's status line on a 129-column terminal, the narrowest
/// that holds every hint ahead of the key to the other views beside the mode
/// pill and the `3 to answer` pill, the week pill giving way to them: with a
/// reminder waiting, the compact badge takes the place of `a/d/w Layout`, so
/// `c Calendars` and `n New` stay in full either way, with no ellipsis.
#[test]
fn the_calendar_hint_bar_fits_129_columns_with_a_reminder() {
    let bar = |waiting: Vec<Value>| {
        let (mut app, _) = app_with(waiting);
        let rows = text_rows(&render_buffer(&mut app, 129, 30));
        rows.lines()
            .find(|row| row.contains(" CALENDAR "))
            .unwrap_or_else(|| panic!("no hint bar in\n{rows}"))
            .to_string()
    };
    let idle = bar(Vec::new());
    let waiting = bar(vec![reminder(
        "ev-loc",
        "LOC Day",
        "2026-08-05T22:00:00Z",
        true,
        None,
    )]);
    for row in [&idle, &waiting] {
        assert!(row.contains("c Calendars  n New"), "{row}");
        assert!(!row.contains('\u{2026}'), "{row}");
        assert!(row.ends_with("  Space Views"), "{row}");
    }
    assert!(idle.contains("a/d/w Layout"), "{idle}");
    assert!(!idle.contains('\u{25f7}'), "{idle}");
    assert!(
        waiting.find("CALENDAR") < waiting.find("\u{25f7} 1 (R)"),
        "the badge follows the mode pill: {waiting}"
    );
    let hints = hints_after_badge(&waiting, "\u{25f7} 1 (R)");
    assert!(
        hints.is_some_and(|h| h.starts_with("j/k Events  h/l Day/week  Enter Card")),
        "{waiting}"
    );
    assert!(!waiting.contains("a/d/w"), "{waiting}");
}

/// The Calendar view's status line on a 110-column terminal with and without
/// a reminder: the mode pill, the `3 to answer` pill and the reminder badge
/// all stay, and the hints that no longer fit beside them, `c Calendars` and
/// `n New`, leave whole, never cut mid-word, the key to the other views kept
/// last.
#[test]
fn the_calendar_hint_bar_drops_whole_hints_at_110_columns_with_a_reminder() {
    let bar = |waiting: Vec<Value>| {
        let (mut app, _) = app_with(waiting);
        let rows = text_rows(&render_buffer(&mut app, 110, 30));
        rows.lines()
            .find(|row| row.contains(" CALENDAR "))
            .unwrap_or_else(|| panic!("no hint bar in\n{rows}"))
            .to_string()
    };
    let idle = bar(Vec::new());
    let waiting = bar(vec![reminder(
        "ev-loc",
        "LOC Day",
        "2026-08-05T22:00:00Z",
        true,
        None,
    )]);
    for row in [&idle, &waiting] {
        assert!(row.find("CALENDAR") < row.find("3 to answer"), "{row}");
        assert!(!row.contains('\u{2026}'), "{row}");
        assert!(!row.contains("c Calendars"), "{row}");
        assert!(!row.contains("n New"), "{row}");
    }
    assert!(!idle.contains('\u{25f7}'), "{idle}");
    assert_eq!(
        hints_after_badge(&idle, "3 to answer"),
        Some("j/k Events  h/l Day/week  a/d/w Layout  Enter Card  V Respond  Space Views"),
        "{idle}"
    );
    assert!(
        waiting.find("3 to answer") < waiting.find("\u{25f7} 1 (R)"),
        "{waiting}"
    );
    assert_eq!(
        hints_after_badge(&waiting, "\u{25f7} 1 (R)"),
        Some("j/k Events  h/l Day/week  Enter Card  V Respond  Space Views"),
        "{waiting}"
    );
}

/// `s` snoozes the reminder under the cursor for five minutes, `d`
/// dismisses the next, each through the daemon and the list read again, and
/// the overlay closes once nothing waits; `Enter` opens the event.
#[test]
fn the_overlay_snoozes_dismisses_and_opens() {
    let (mut app, log) = app_with(vec![
        reminder("ev-a", "Standup", "2026-08-04T07:00:00Z", false, None),
        reminder("ev-b", "Review", "2026-08-04T08:00:00Z", false, None),
    ]);
    app.handle_key(key('R'));
    app.handle_key(key('s'));
    assert!(methods(&log).contains(&(
        "calendar.snooze_reminder".into(),
        json!({"account": "evoqs", "event": "ev-a", "minutes": 5})
    )));
    assert_eq!(app.reminders.len(), 1);
    assert_eq!(
        app.status_message.as_deref(),
        Some("Snoozed Standup for 5 min")
    );
    app.handle_key(key('d'));
    assert!(methods(&log).contains(&(
        "calendar.dismiss_reminder".into(),
        json!({"account": "evoqs", "event": "ev-b"})
    )));
    assert!(app.reminders.is_empty());
    assert!(matches!(app.overlay, Overlay::None), "nothing left to show");
    app.handle_key(key('R'));
    assert_eq!(app.status_message.as_deref(), Some("No reminders waiting"));

    // Enter goes to the event's day in the Calendar view, which reads it.
    let (mut app, log) = app_with(vec![reminder(
        "ev-jour-1",
        "Jour fixe",
        "2026-08-04T08:00:00Z",
        false,
        None,
    )]);
    app.view = View::Mail;
    app.handle_key(key('R'));
    app.handle_key(KeyEvent::from(KeyCode::Enter));
    assert_eq!(app.view, View::Calendar);
    assert_eq!(
        app.calendar_view.anchor,
        chrono::NaiveDate::from_ymd_opt(2026, 8, 4).unwrap()
    );
    assert!(methods(&log)
        .iter()
        .any(|(method, _)| method == "calendar.view"));
}

/// A fired reminder joins the list and the status line; it raises a
/// notification only when notifications are on and the daemon names this
/// TUI's connection as the presenter, not another TUI's nor the desktop app's.
#[test]
fn a_fired_reminder_notifies_only_as_the_presenter() {
    let (mut app, _) = app_with(Vec::new());
    app.global_config.notifications = true;
    let capture = mp_core::notify::test_sink::capture();
    let applied = fired(
        &mut app,
        2,
        reminder(
            "ev-a",
            "Standup",
            "2026-08-04T07:00:00Z",
            false,
            Some(("gui", 2)),
        ),
    );
    assert_eq!(applied, Applied::Ignored);
    assert_eq!(app.reminders.len(), 1);
    assert!(
        app.status_message
            .as_deref()
            .is_some_and(|line| line.contains("Reminder: Standup")),
        "{:?}",
        app.status_message
    );
    assert!(capture.shown().is_empty(), "the desktop app presents");

    // Another TUI is the presenter: this one shows the reminder and stays
    // quiet, so two TUIs raise one notification.
    fired(
        &mut app,
        3,
        reminder(
            "ev-a",
            "Standup",
            "2026-08-04T07:00:00Z",
            false,
            Some(("tui", TUI_CONNECTION + 1)),
        ),
    );
    assert!(capture.shown().is_empty(), "another TUI presents");

    fired(
        &mut app,
        4,
        reminder(
            "ev-a",
            "Standup",
            "2026-08-04T07:00:00Z",
            false,
            Some(("tui", TUI_CONNECTION)),
        ),
    );
    assert_eq!(app.reminders.len(), 1, "a snooze that ended replaces it");
    let shown = capture.shown();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].0, "Standup");
    assert!(shown[0].1.ends_with(", Room 2.14"), "{shown:?}");

    app.global_config.notifications = false;
    fired(
        &mut app,
        5,
        reminder(
            "ev-b",
            "Review",
            "2026-08-04T08:00:00Z",
            false,
            Some(("tui", TUI_CONNECTION)),
        ),
    );
    assert_eq!(capture.shown().len(), 1, "notifications are off");
    assert_eq!(app.reminders.len(), 2);
}
