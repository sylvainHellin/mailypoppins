//! The event form's availability rows (PERSO-255, phase 2, slice 7): the
//! frame of the rows under the form, and the query they follow, asked once
//! it has stood still, its answer landing only while it is still the one
//! asked.
//!
//! The query itself is `calendar.freebusy`, which
//! `tests/daemon_freebusy_slice.rs` drives against a daemon process; here the
//! TUI's call stops at a scripted door, and its settle is the payload the
//! daemon's `operation.finished` carries.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use insta::assert_snapshot;
use serde_json::{json, Value};

use mp_protocol::calendar::{
    CalendarFreeBusyResult, CalendarInfo, CalendarSchedule, CalendarScheduleItem,
};

use crate::tui::app::{
    Action, App, Availability, EventCalendarChoice, EventForm, EventFormRow, Overlay,
    AVAILABILITY_DEBOUNCE,
};
use crate::tui::commands::{dispatch, settled};
use crate::tui::events::Awaited;
use crate::tui::queries::Queries;
use crate::tui::ui::golden_frames::{calendar_fixture, frame_snapshot, HEIGHT, WIDTH};

/// The event form on Tuesday 4 August 2026, 14:00 to 15:30 in Berlin, with
/// an attendee, an outside address and a room.
fn form() -> EventForm {
    let calendars = vec![EventCalendarChoice {
        account: "evoqs".into(),
        id: "cal-main".into(),
        name: "Kalender".into(),
        teams: true,
    }];
    let day = chrono::NaiveDate::from_ymd_opt(2026, 8, 4).unwrap();
    let mut form = EventForm::new(calendars, "evoqs", day, "Europe/Berlin");
    form.title = "Budget review".into();
    form.start = "14:00".into();
    form.end = "15:30".into();
    form.to = "ada@example.org, someone@gmail.com".into();
    form.rooms = "room-1@example.org".into();
    form
}

/// `calendar.list`'s rows of the account, with `free-busy` or without.
fn calendars(free_busy: bool) -> Vec<CalendarInfo> {
    let mut features = vec!["write".to_string(), "online-meeting".to_string()];
    if free_busy {
        features.push("free-busy".into());
    }
    vec![CalendarInfo {
        account: "evoqs".into(),
        id: "cal-main".into(),
        name: "Kalender".into(),
        color: None,
        is_default: true,
        can_edit: true,
        visible: true,
        backend: "graph".into(),
        features,
    }]
}

/// A view of the Berlin day from `2026-08-03T22:00Z` at 30-minute slots,
/// free but for `marks` (slot, digit).
fn view(marks: &[(usize, char)]) -> String {
    let mut slots = vec!['0'; 48];
    for (slot, digit) in marks {
        slots[*slot] = *digit;
    }
    slots.into_iter().collect()
}

/// The settled answer for the form: the user busy 09:00 to 10:00, Ada away
/// 13:00 to 14:00 and tentative 15:00 to 15:30, the room free, the outside
/// address without free/busy.
fn answer() -> CalendarFreeBusyResult {
    let schedule = |address: &str, view: String| CalendarSchedule {
        address: address.into(),
        view,
        items: Vec::new(),
        error: None,
    };
    let mut own = schedule("sylvain@example.org", view(&[(18, '2'), (19, '2')]));
    own.items.push(CalendarScheduleItem {
        start: "2026-08-04T07:00:00Z".into(),
        end: "2026-08-04T08:00:00Z".into(),
        status: "busy".into(),
        subject: Some("Jour fixe".into()),
        location: None,
    });
    CalendarFreeBusyResult {
        account: "evoqs".into(),
        start: "2026-08-03T22:00:00Z".into(),
        end: "2026-08-04T22:00:00Z".into(),
        interval_minutes: 30,
        schedules: vec![
            own,
            schedule("ada@example.org", view(&[(26, '3'), (27, '3'), (30, '1')])),
            CalendarSchedule {
                address: "someone@gmail.com".into(),
                view: String::new(),
                items: Vec::new(),
                error: Some("Proxy web request failed (5016)".into()),
            },
            schedule("room-1@example.org", view(&[])),
        ],
    }
}

/// The form with its availability rows: the legend, the hour ruler, a row
/// per schedule from 07:00 to 20:00 named in the form's label column (the
/// user's "You", the room's marked), the outside address hatched and
/// reading "no free/busy", the chosen time a band of `bg:surface` across
/// the ruler and the rows, marked under them; and the same rows, waiting,
/// while the first query is still on its way.
#[test]
fn golden_calendar_event_form_availability() {
    let mut app = calendar_fixture();
    let form = form();
    let key = form.free_busy_key().unwrap();
    app.overlay = Overlay::EventForm(Box::new(form));
    app.calendar_view.availability = Availability {
        seen: Some((key.clone(), Instant::now())),
        asked: Some(key.clone()),
        operation: None,
        answer: Some(Ok(answer())),
    };
    assert_snapshot!(
        "event_form_availability",
        frame_snapshot(&mut app, WIDTH, HEIGHT)
    );

    app.calendar_view.availability = Availability {
        seen: Some((key.clone(), Instant::now())),
        asked: Some(key),
        operation: Some("op-1".into()),
        answer: None,
    };
    assert_snapshot!(
        "event_form_availability_checking",
        frame_snapshot(&mut app, WIDTH, HEIGHT)
    );
}

/// The name column of a row as the frame shows it inside the form's
/// panel: the indent and the 13-wide label column.
fn name(name: &str) -> String {
    format!("  {name:<13}")
}

/// The 52 cells of the row `who` names (two per half hour from 07:00).
fn track(frame: &str, who: &str) -> String {
    let prefix = name(who);
    let line = frame
        .lines()
        .find(|line| line.contains(&prefix))
        .unwrap_or_else(|| panic!("no row for {who:?} in\n{frame}"));
    let at = line.find(&prefix).unwrap() + prefix.len();
    // The snapshot trims a line's trailing blanks, and on a narrow screen
    // the row's last free cell and the panel's padding end the line.
    format!("{:<52}", line[at..].chars().take(52).collect::<String>())
}

/// The 52 cells of the line marking the chosen time and the event's own
/// under the rows, at the columns of the user's row.
fn marks(frame: &str) -> String {
    let you = name("You");
    let row = frame.lines().find(|line| line.contains(&you)).unwrap();
    let column = row[..row.find(&you).unwrap()].chars().count() + you.chars().count();
    let line = frame
        .lines()
        .skip_while(|line| !line.contains(&you))
        .take_while(|line| !line.starts_with("== style runs"))
        .find(|line| line.contains(['\u{2501}', '\u{2504}', '\u{254d}']))
        .unwrap_or_else(|| panic!("no marks in\n{frame}"));
    line.chars().skip(column).take(52).collect()
}

/// A row's expected cells: free (a gridline on each hour, blank between)
/// but for `marks` (half-hour slot from 07:00, glyph).
fn cells(marks: &[(usize, char)]) -> String {
    (0..52)
        .map(
            |cell| match marks.iter().find(|(slot, _)| *slot == cell / 2) {
                Some((_, glyph)) => *glyph,
                None if cell % 4 == 0 => '\u{258f}',
                None => ' ',
            },
        )
        .collect()
}

/// The rows' cells, row by row, a glyph per status; the hour labels on
/// the gridlines; the legend; the chosen time marked under the rows.
#[test]
fn the_rows_read_the_days_slots_from_seven_to_eight() {
    let mut app = calendar_fixture();
    let form = form();
    let key = form.free_busy_key().unwrap();
    app.overlay = Overlay::EventForm(Box::new(form));
    app.calendar_view.availability = Availability {
        seen: Some((key.clone(), Instant::now())),
        asked: Some(key),
        operation: None,
        answer: Some(Ok(answer())),
    };
    let frame = frame_snapshot(&mut app, WIDTH, HEIGHT);
    let busy = '\u{2587}';
    assert_eq!(track(&frame, "You"), cells(&[(4, busy), (5, busy)]));
    assert_eq!(
        track(&frame, "ada"),
        cells(&[(12, '\u{2593}'), (13, '\u{2593}'), (16, '\u{2592}')])
    );
    assert_eq!(track(&frame, "\u{2302} room-1"), cells(&[]));
    assert_eq!(
        track(&frame, "someone"),
        format!("{} no free/busy", "\u{2571}".repeat(39))
    );
    // 14:00 to 15:30 is slots 14 to 16, cells 28 to 33.
    assert_eq!(
        marks(&frame),
        format!(
            "{}{}{}",
            " ".repeat(28),
            "\u{2501}".repeat(6),
            " ".repeat(18)
        )
    );
    assert!(
        frame.contains(&format!(
            "{}07  08  09  10  11  12  13  14  15  16  17  18  19",
            name("")
        )),
        "{frame}"
    );
    assert!(
        frame.contains(&format!(
            "{}\u{2587} busy  \u{2592} tentative  \u{2593} away  \u{2591} elsewhere",
            name("Availability")
        )),
        "{frame}"
    );
    assert!(!frame.contains("this event"), "a new event has no own time");

    // A form too narrow for two cells a slot gives each one cell, a label
    // every other hour.
    let narrow = frame_snapshot(&mut app, 66, HEIGHT);
    assert!(
        narrow.contains(&format!("{}07  09  11  13  15  17  19", name(""))),
        "{narrow}"
    );
    let you: String = track(&narrow, "You").chars().take(26).collect();
    assert_eq!(
        you,
        "\u{258f}   \u{2587}\u{2587}  \u{258f}   \u{258f}   \u{258f}   \u{258f}   \u{258f} "
    );
}

/// While the next query runs (an attendee typed), the last answer's rows
/// stay, dimmed, the new address waits as a placeholder row and the ruler
/// says it is checking, so the rows do not collapse; the answer's day is
/// the one they read. Working elsewhere and an unknown slot have their own
/// glyphs.
#[test]
fn the_rows_stay_while_the_next_query_runs() {
    let mut app = calendar_fixture();
    let mut form = form();
    let mut last = answer();
    last.schedules[0].view = view(&[(22, '4'), (23, '4')])[..38].to_string();
    form.to.push_str(", kim@example.org");
    let next = form.free_busy_key().unwrap();
    app.overlay = Overlay::EventForm(Box::new(form));
    app.calendar_view.availability = Availability {
        seen: Some((next.clone(), Instant::now())),
        asked: Some(next),
        operation: Some("op-2".into()),
        answer: Some(Ok(last)),
    };
    let frame = frame_snapshot(&mut app, WIDTH, HEIGHT);
    // The view ends at 19:00, slot 24 from 07:00.
    assert_eq!(
        track(&frame, "You"),
        cells(&[
            (8, '\u{2591}'),
            (9, '\u{2591}'),
            (24, '\u{2571}'),
            (25, '\u{2571}')
        ])
    );
    assert_eq!(track(&frame, "kim"), "\u{2508}".repeat(52));
    assert!(
        frame.contains(&format!("{}07  08", name("checking\u{2026}"))),
        "{frame}"
    );
    let buffer = crate::tui::ui::golden_frames::render_buffer(&mut app, WIDTH, HEIGHT);
    let text = crate::tui::ui::golden_frames::text_rows(&buffer);
    let y = text
        .lines()
        .position(|line| line.contains(&name("ada")))
        .unwrap() as u16;
    let x = (0..WIDTH)
        .find(|x| buffer[(*x, y)].symbol() == "\u{2593}")
        .unwrap();
    assert!(
        buffer[(x, y)]
            .modifier
            .contains(ratatui::style::Modifier::DIM),
        "the last answer's rows are dimmed"
    );
    let rows = text_rows(&frame)
        .iter()
        .filter(|line| {
            ["You", "ada", "someone", "\u{2302} room-1", "kim"]
                .iter()
                .any(|who| line.contains(&name(who)))
        })
        .count();
    assert_eq!(rows, 5, "{frame}");

    // The answer lands: the same five rows, undimmed.
    let mut answer = answer();
    answer.schedules.push(CalendarSchedule {
        address: "kim@example.org".into(),
        view: view(&[]),
        items: Vec::new(),
        error: None,
    });
    let state = &mut app.calendar_view.availability;
    state.operation = None;
    state.answer = Some(Ok(answer));
    let landed = frame_snapshot(&mut app, WIDTH, HEIGHT);
    assert_eq!(
        text_rows(&landed).len(),
        text_rows(&frame).len(),
        "{landed}"
    );
    assert_eq!(track(&landed, "kim"), cells(&[]));
    assert!(!landed.contains("checking"), "{landed}");
}

/// Two rows whose local parts would read the same in the name column are
/// named by their whole address instead, so they stay apart; a row whose
/// local part is its own keeps the short name.
#[test]
fn rows_that_would_read_the_same_are_named_by_their_address() {
    let frame = waiting_rows(
        "info@a.com, info@b.com, ada@example.org",
        "room@a.org, room@b.org",
        &[
            "info@a.com",
            "info@b.com",
            "ada",
            "\u{2302} room@a.org",
            "\u{2302} room@b.org",
        ],
    );
    assert!(!frame.contains(&name("info")), "{frame}");
}

/// A clashing name too long for the column is cut in the middle: the start,
/// then the end of the address where the local parts are the same, else
/// the end of the local part, which is where the rows differ.
#[test]
fn long_rows_that_would_read_the_same_keep_the_end_that_differs() {
    waiting_rows(
        "info@example.com, info@example.org, info@company-a.de, info@company-b.de, \
         sylvain.hellin@x.de, sylvain.hellinger@y.de",
        "",
        &[
            "info\u{2026}ple.com",
            "info\u{2026}ple.org",
            "info\u{2026}ny-a.de",
            "info\u{2026}ny-b.de",
            "sylv\u{2026}.hellin",
            "sylv\u{2026}llinger",
        ],
    );
    waiting_rows(
        "",
        "conference-room@site-a.org, conference-room@site-b.org, \
         boardroom-north-1@example.org, boardroom-north-2@example.org",
        &[
            "\u{2302} con\u{2026}-a.org",
            "\u{2302} con\u{2026}-b.org",
            "\u{2302} boa\u{2026}orth-1",
            "\u{2302} boa\u{2026}orth-2",
        ],
    );
}

#[test]
fn clashing_rows_show_where_they_differ() {
    // Addresses that differ just after the @ keep the start cut, which
    // shows it; those that differ at the end take the middle cut.
    waiting_rows(
        "office@ls1.tum.de, office@ls2.tum.de, info@eu.example.com, info@us.example.com, \
         info@company-a.de, info@company-b.de",
        "",
        &[
            "office@ls1.\u{2026}",
            "office@ls2.\u{2026}",
            "info@eu.exa\u{2026}",
            "info@us.exa\u{2026}",
            "info\u{2026}ny-a.de",
            "info\u{2026}ny-b.de",
        ],
    );
    // Addresses that differ past the start cut and before the middle cut's
    // end are cut around the part that differs.
    waiting_rows(
        "contact@dept-1.example.org, contact@dept-2.example.org, contact@dept-3.example.org",
        "boardroom-north-1@example.org, boardroom-north-2@example.org",
        &[
            "con\u{2026}pt-1.ex\u{2026}",
            "con\u{2026}pt-2.ex\u{2026}",
            "con\u{2026}pt-3.ex\u{2026}",
            "\u{2302} boa\u{2026}orth-1",
            "\u{2302} boa\u{2026}orth-2",
        ],
    );
}

/// The frame of a form inviting `to` and booking `rooms` while their
/// availability is on its way, after checking that each of `names` names a
/// waiting row.
fn waiting_rows(to: &str, rooms: &str, names: &[&str]) -> String {
    let mut app = calendar_fixture();
    let mut form = form();
    form.to = to.into();
    form.rooms = rooms.into();
    let key = form.free_busy_key().unwrap();
    app.overlay = Overlay::EventForm(Box::new(form));
    app.calendar_view.availability = Availability {
        seen: Some((key.clone(), Instant::now())),
        asked: Some(key),
        operation: Some("op-1".into()),
        answer: None,
    };
    let frame = frame_snapshot(&mut app, WIDTH, HEIGHT);
    let waiting = "\u{2508}".repeat(52);
    for who in names {
        assert_eq!(track(&frame, who), waiting, "{who}");
    }
    frame
}

/// Answers `calendar.freebusy` with a fresh operation id each call, or
/// refuses once `refuse` is set.
#[derive(Default)]
struct Door {
    calls: Mutex<Vec<Value>>,
    refuse: Mutex<Option<String>>,
}

impl Queries for Door {
    fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        assert_eq!(method, "calendar.freebusy");
        if let Some(why) = self.refuse.lock().unwrap().clone() {
            anyhow::bail!("{why}");
        }
        let mut calls = self.calls.lock().unwrap();
        calls.push(params);
        Ok(json!({"operation_id": format!("op-fb-{}", calls.len())}))
    }
}

/// An app with the form open on an account whose calendars do or do not
/// serve free/busy.
fn app_with_form(free_busy: bool) -> App {
    let mut app = App::default_for_tests();
    app.calendar_view.calendars = calendars(free_busy);
    app.overlay = Overlay::EventForm(Box::new(form()));
    app
}

/// The `QueryFreeBusy` actions queued so far, taken off the queue.
fn queries(app: &mut App) -> Vec<mp_protocol::calendar::CalendarFreeBusyParams> {
    let mut asked = Vec::new();
    app.pending_actions.retain(|action| match action {
        Action::QueryFreeBusy(params) => {
            asked.push((**params).clone());
            false
        }
        _ => true,
    });
    asked
}

/// The settle of `operation_id` with `result`, as the event drain lands it.
fn land(app: &mut App, operation_id: &str, result: &CalendarFreeBusyResult) {
    let landed = settled(
        &Awaited::FreeBusy {
            operation_id: operation_id.into(),
        },
        &json!({"operation_id": operation_id, "state": "succeeded",
                "result": serde_json::to_value(result).unwrap()}),
    );
    crate::tui::bg::handle_bg_result(app, landed);
}

/// The form's query is asked once it has stood still for the debounce, not
/// per keystroke; a changed address asks again; an answer for the query no
/// longer asked is dropped; a closed form forgets its rows.
#[test]
fn the_form_asks_free_busy_once_its_query_stands_still() {
    let mut app = app_with_form(true);
    let door = Door::default();
    let t0 = Instant::now();
    app.tick_availability(t0);
    app.tick_availability(t0 + Duration::from_millis(100));
    assert!(queries(&mut app).is_empty(), "not before the debounce");
    assert!(app.tick_availability(t0 + AVAILABILITY_DEBOUNCE));
    let asked = queries(&mut app);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].account, "evoqs");
    assert_eq!(
        asked[0].addresses,
        ["ada@example.org", "someone@gmail.com", "room-1@example.org"]
    );
    assert_eq!(
        (asked[0].start.as_str(), asked[0].end.as_str()),
        ("2026-08-04", "2026-08-04")
    );
    assert_eq!(asked[0].zone.as_deref(), Some("Europe/Berlin"));
    assert!(dispatch(
        &mut app,
        &door,
        &Action::QueryFreeBusy(Box::new(asked[0].clone()))
    ));
    assert_eq!(
        app.calendar_view.availability.operation.as_deref(),
        Some("op-fb-1")
    );
    assert_eq!(app.bg_count, 1);
    app.tick_availability(t0 + Duration::from_secs(2));
    assert!(queries(&mut app).is_empty(), "the same query is asked once");

    // Typing a new address: each change restarts the wait, and a
    // half-typed address is not asked about.
    let t1 = t0 + Duration::from_secs(3);
    let type_to = |app: &mut App, to: &str| {
        if let Overlay::EventForm(form) = &mut app.overlay {
            form.to = to.into();
        }
    };
    type_to(&mut app, "ada@example.org, kim@exa");
    app.tick_availability(t1);
    type_to(&mut app, "ada@example.org, kim@example.org");
    app.tick_availability(t1 + Duration::from_millis(100));
    app.tick_availability(t1 + Duration::from_millis(400));
    assert!(
        queries(&mut app).is_empty(),
        "the debounce runs from the last change"
    );
    app.tick_availability(t1 + Duration::from_millis(100) + AVAILABILITY_DEBOUNCE);
    let asked = queries(&mut app);
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked[0].addresses,
        ["ada@example.org", "kim@example.org", "room-1@example.org"]
    );
    assert!(dispatch(
        &mut app,
        &door,
        &Action::QueryFreeBusy(Box::new(asked[0].clone()))
    ));

    land(&mut app, "op-fb-1", &answer());
    assert!(
        app.calendar_view.availability.answer.is_none(),
        "the first query's answer is stale"
    );
    land(&mut app, "op-fb-2", &answer());
    assert_eq!(app.calendar_view.availability.answer, Some(Ok(answer())));
    assert!(!app.calendar_view.availability.checking());
    assert_eq!(app.bg_count, 0);

    app.overlay = Overlay::None;
    assert!(app.tick_availability(t1 + Duration::from_secs(5)));
    assert!(app.calendar_view.availability.answer.is_none());
    assert!(app.calendar_view.availability.seen.is_none());
}

/// An account whose calendars lack `free-busy` asks nothing and shows no
/// rows; a refused query is the rows' sentence.
#[test]
fn no_free_busy_asks_nothing_and_a_refusal_is_the_rows_sentence() {
    let mut app = app_with_form(false);
    let t0 = Instant::now();
    app.tick_availability(t0);
    app.tick_availability(t0 + Duration::from_secs(1));
    assert!(queries(&mut app).is_empty());
    assert!(app.calendar_view.availability.seen.is_none());

    let mut app = app_with_form(true);
    app.tick_availability(t0);
    app.tick_availability(t0 + Duration::from_secs(1));
    let asked = queries(&mut app);
    let door = Door::default();
    *door.refuse.lock().unwrap() = Some("calendar needs a re-login".into());
    assert!(dispatch(
        &mut app,
        &door,
        &Action::QueryFreeBusy(Box::new(asked[0].clone()))
    ));
    assert_eq!(
        app.calendar_view.availability.answer,
        Some(Err("calendar needs a re-login".into()))
    );
    assert_eq!(app.bg_count, 0, "nothing is awaited");
    let frame = frame_snapshot(&mut app, WIDTH, HEIGHT);
    assert!(
        frame.contains("unavailable: calendar needs a re-login"),
        "{frame}"
    );
}

/// The text rows of `frame_snapshot`'s output, without its style runs.
fn text_rows(frame: &str) -> Vec<&str> {
    frame
        .lines()
        .skip(1)
        .take_while(|line| !line.starts_with("== style runs"))
        .collect()
}

/// The form at the 80x24 test height for `form`, with the availability of
/// [`answer`] for its day.
fn short_form_app(form: EventForm) -> App {
    let mut app = calendar_fixture();
    let key = form.free_busy_key().unwrap();
    app.overlay = Overlay::EventForm(Box::new(form));
    app.calendar_view.availability = Availability {
        seen: Some((key.clone(), Instant::now())),
        asked: Some(key),
        operation: None,
        answer: Some(Ok(answer())),
    };
    app
}

/// On a short terminal the form keeps its problem line and its keys, and
/// shows as many availability rows as the height leaves, the rest counted:
/// at 80x26 the header and one row, at 80x25 the count alone in the blank
/// under the title, at 80x22 the count alone too, the fields showing the
/// window that holds the cursor row and an arrow telling more lie below.
#[test]
fn a_short_terminal_keeps_the_problem_line_under_the_rows() {
    let mut form = form();
    form.end = "13:00".into();
    let mut app = short_form_app(form);
    let frame = frame_snapshot(&mut app, 80, 22);
    assert_snapshot!("event_form_availability_80x22", frame);
    for (height, rows, more) in [(26, 1, "+3 more"), (25, 0, "+4 more"), (22, 0, "+4 more")] {
        let frame = frame_snapshot(&mut app, 80, height);
        let text = text_rows(&frame);
        let at = |needle: &str| text.iter().position(|line| line.contains(needle));
        let problem = at("The end comes before the start")
            .unwrap_or_else(|| panic!("no problem line at 80x{height}:\n{frame}"));
        let last = at("Description")
            .or_else(|| at("Repeats"))
            .expect("the last field shown");
        let keys = at("Enter create").expect("the keys");
        assert!(last < problem && problem < keys, "{frame}");
        assert_eq!(
            at("Description").is_none(),
            frame.contains("\u{2193} more fields"),
            "a hidden field is told at 80x{height}:\n{frame}"
        );
        let shown = text
            .iter()
            .filter(|line| {
                ["You", "ada", "someone", "\u{2302} room-1"]
                    .iter()
                    .any(|who| line.contains(&name(who)))
            })
            .count();
        assert_eq!(shown, rows, "rows at 80x{height}:\n{frame}");
        assert_eq!(more.is_empty(), !frame.contains("more"), "{frame}");
        if !more.is_empty() {
            assert!(frame.contains(more), "{more} at 80x{height}:\n{frame}");
        }
    }
    // Shorter still, the last fields go before the problem line does.
    let frame = frame_snapshot(&mut app, 80, 20);
    assert!(frame.contains("The end comes before the start"), "{frame}");
    assert!(frame.contains("Enter create"), "{frame}");
}

/// A repeating event's form at 80x24, its Every, On and Ends rows three
/// more than the height holds: the availability keeps its count, the
/// problem line and the keys their rows, and the window of the fields
/// follows the cursor, so a row Tab reaches is always on screen.
#[test]
fn a_short_terminal_shows_the_repeat_rows_the_cursor_reaches() {
    let mut form = form();
    form.end = "13:00".into();
    form.cycle_repeat(true);
    form.cycle_repeat(true);
    form.repeat_on = "Tu, Th".into();
    form.row = EventFormRow::RepeatOn;
    let mut app = short_form_app(form);
    let frame = frame_snapshot(&mut app, 80, 24);
    assert_snapshot!("event_form_repeat_80x24", frame);
    for row in [
        EventFormRow::Calendar,
        EventFormRow::Ends,
        EventFormRow::Description,
    ] {
        let Overlay::EventForm(form) = &mut app.overlay else {
            unreachable!()
        };
        form.row = row;
        let frame = frame_snapshot(&mut app, 80, 24);
        let text = text_rows(&frame);
        let at = |needle: &str| text.iter().position(|line| line.contains(needle));
        let label = match row {
            EventFormRow::Calendar => "Calendar ",
            EventFormRow::Ends => "Ends ",
            _ => "Description ",
        };
        let shown = at(label).unwrap_or_else(|| panic!("{row:?} off screen:\n{frame}"));
        let more = at("+4 more").expect("the availability's count");
        let problem = at("The end comes before the start").expect("the problem line");
        let keys = at("Enter create").expect("the keys");
        assert!(shown < more && more < problem && problem < keys, "{frame}");
    }
}

/// The edit form (`E`) on the user's meeting of Tuesday 4 August 2026, 15:00
/// to 16:00 in Berlin, with Ada and a room, moved to 17:00 to 18:00.
fn edit_form() -> EventForm {
    let event: mp_protocol::calendar::CalendarEvent = serde_json::from_value(json!({
        "account": "evoqs", "calendar": "cal-main", "id": "ev-budget", "uid": "u",
        "summary": "Budget review",
        "time": {"kind": "timed", "start": "2026-08-04T13:00:00Z",
                 "end": "2026-08-04T14:00:00Z", "zone": "Europe/Berlin"},
        "attendees": [
            {"email": "ada@example.org", "role": "required", "status": "accepted"},
            {"email": "room-1@example.org", "role": "resource", "status": "accepted"},
        ],
        "own_response": "organizer", "is_organizer": true,
        "is_online_meeting": false, "reminder": 15,
        "sensitivity": "normal", "show_as": "busy",
    }))
    .unwrap();
    let choice = EventCalendarChoice {
        account: "evoqs".into(),
        id: "cal-main".into(),
        name: "Kalender".into(),
        teams: true,
    };
    let mut form = EventForm::edit(&event, choice, "Europe/Berlin".parse().unwrap());
    form.start = "17:00".into();
    form.end = "18:00".into();
    form
}

/// The edit form's answer: the user busy 15:00 to 16:00, which is the
/// meeting itself, Ada too, the room free.
fn edit_answer() -> CalendarFreeBusyResult {
    let schedule = |address: &str, view: String| CalendarSchedule {
        address: address.into(),
        view,
        items: Vec::new(),
        error: None,
    };
    CalendarFreeBusyResult {
        account: "evoqs".into(),
        start: "2026-08-03T22:00:00Z".into(),
        end: "2026-08-04T22:00:00Z".into(),
        interval_minutes: 30,
        schedules: vec![
            schedule("sylvain@example.org", view(&[(30, '2'), (31, '2')])),
            schedule("ada@example.org", view(&[(30, '2'), (31, '2')])),
            schedule("room-1@example.org", view(&[])),
        ],
    }
}

/// An edit form follows its query as the create form does: it asks once the
/// event's day and people have stood still for the debounce, and again
/// when an address changes.
#[test]
fn the_edit_form_asks_free_busy_once_its_query_stands_still() {
    let mut app = App::default_for_tests();
    app.calendar_view.calendars = calendars(true);
    app.overlay = Overlay::EventForm(Box::new(edit_form()));
    let t0 = Instant::now();
    app.tick_availability(t0);
    app.tick_availability(t0 + Duration::from_millis(100));
    assert!(queries(&mut app).is_empty(), "not before the debounce");
    assert!(app.tick_availability(t0 + AVAILABILITY_DEBOUNCE));
    let asked = queries(&mut app);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].account, "evoqs");
    assert_eq!(
        asked[0].addresses,
        ["ada@example.org", "room-1@example.org"]
    );
    assert_eq!(
        (asked[0].start.as_str(), asked[0].end.as_str()),
        ("2026-08-04", "2026-08-04")
    );
    let door = Door::default();
    assert!(dispatch(
        &mut app,
        &door,
        &Action::QueryFreeBusy(Box::new(asked[0].clone()))
    ));
    land(&mut app, "op-fb-1", &edit_answer());
    assert_eq!(
        app.calendar_view.availability.answer,
        Some(Ok(edit_answer()))
    );

    if let Overlay::EventForm(form) = &mut app.overlay {
        form.to = "ada@example.org, kim@example.org".into();
    }
    let t1 = t0 + Duration::from_secs(2);
    app.tick_availability(t1);
    assert!(queries(&mut app).is_empty(), "the debounce runs again");
    app.tick_availability(t1 + AVAILABILITY_DEBOUNCE);
    let asked = queries(&mut app);
    assert_eq!(
        asked[0].addresses,
        ["ada@example.org", "kim@example.org", "room-1@example.org"]
    );
}

/// The edit form's rows: the slots the meeting holds now (15:00 to 16:00)
/// in the event's own colour on every row and marked `┄` under the rows,
/// with its legend item, and the chosen time (17:00 to 18:00) a band of
/// raised background across the ruler and the rows, marked `━`, as in the
/// create form; at 80x24 the problem line and the keys keep their rows and
/// the availability is the count of its rows.
#[test]
fn golden_calendar_event_edit_form_availability() {
    let mut app = calendar_fixture();
    let form = edit_form();
    let key = form.free_busy_key().unwrap();
    app.overlay = Overlay::EventForm(Box::new(form));
    app.calendar_view.availability = Availability {
        seen: Some((key.clone(), Instant::now())),
        asked: Some(key),
        operation: None,
        answer: Some(Ok(edit_answer())),
    };
    let frame = frame_snapshot(&mut app, WIDTH, HEIGHT);
    assert_snapshot!("event_edit_form_availability", frame);
    assert!(frame.contains("\u{2504} this event"), "{frame}");
    let busy = '\u{2587}';
    assert_eq!(track(&frame, "You"), cells(&[(16, busy), (17, busy)]));
    // 15:00 to 16:00 is cells 32 to 35, 17:00 to 18:00 cells 40 to 43.
    assert_eq!(
        marks(&frame),
        format!(
            "{}{}{}{}{}",
            " ".repeat(32),
            "\u{2504}".repeat(4),
            " ".repeat(4),
            "\u{2501}".repeat(4),
            " ".repeat(8)
        )
    );

    // The colour the style runs do not record: the meeting's two slots on
    // each row, the chosen slots' band on the ruler and on every row.
    let buffer = crate::tui::ui::golden_frames::render_buffer(&mut app, WIDTH, HEIGHT);
    let theme = crate::tui::theme::active();
    let text = crate::tui::ui::golden_frames::text_rows(&buffer);
    let you = text
        .lines()
        .find(|line| line.contains(&name("You")))
        .unwrap_or_else(|| panic!("no row for You in\n{text}"));
    // The row number's four columns, then the track after the name column.
    let x0 = (you[..you.find(&name("You")).unwrap()].chars().count() + name("You").chars().count()
        - 4) as u16;
    for who in ["You", "ada", "\u{2302} room-1"] {
        let y = text
            .lines()
            .position(|line| line.contains(&name(who)))
            .unwrap_or_else(|| panic!("no row for {who} in\n{text}")) as u16;
        let coloured: Vec<u16> = (0..52)
            .filter(|n| buffer[(x0 + n, y)].fg == theme.accent_alt)
            .collect();
        assert_eq!(coloured, [32, 33, 34, 35], "{who}");
        let band: Vec<u16> = (0..52)
            .filter(|n| buffer[(x0 + n, y)].bg == theme.surface)
            .collect();
        assert_eq!(band, [40, 41, 42, 43], "{who}");
    }
    let ruler = text
        .lines()
        .position(|line| line.contains("07  08  09"))
        .unwrap() as u16;
    let band: Vec<u16> = (0..52)
        .filter(|n| buffer[(x0 + n, ruler)].bg == theme.surface)
        .collect();
    assert_eq!(band, [40, 41, 42, 43], "the ruler");

    let frame = frame_snapshot(&mut app, 80, 24);
    assert_snapshot!("event_edit_form_availability_80x24", frame);
    let text = text_rows(&frame);
    let at = |needle: &str| text.iter().position(|line| line.contains(needle));
    let description = at("Description").expect("the last field");
    let more = at("+3 more").unwrap_or_else(|| panic!("no count in\n{frame}"));
    let problem = at("Times in Europe/Berlin").expect("the problem line");
    let keys = at("Enter save").expect("the keys");
    assert!(
        description < more && more < problem && problem < keys,
        "{frame}"
    );
}

/// A refusal too long for the row is cut with an ellipsis.
#[test]
fn a_long_refusal_is_cut_with_an_ellipsis() {
    let mut app = calendar_fixture();
    let form = form();
    let key = form.free_busy_key().unwrap();
    app.overlay = Overlay::EventForm(Box::new(form));
    let why = "The free/busy query failed: the server answered a long sentence \
               that runs well past the form's right border";
    app.calendar_view.availability = Availability {
        seen: Some((key.clone(), Instant::now())),
        asked: Some(key),
        operation: None,
        answer: Some(Err(why.into())),
    };
    let frame = frame_snapshot(&mut app, WIDTH, HEIGHT);
    let line = text_rows(&frame)
        .into_iter()
        .find(|line| line.contains("unavailable: "))
        .unwrap_or_else(|| panic!("no refusal in\n{frame}"));
    assert!(
        line.contains("unavailable: The free/busy query failed: the server an\u{2026}  "),
        "{line}"
    );
}
