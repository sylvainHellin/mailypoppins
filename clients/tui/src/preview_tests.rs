//! The preview pane's body read (T1): off the draw path, capped, and never
//! painted over a row the cursor has left.
//!
//! The daemon is a door holding one body per row. It answers `message.get`
//! the way `src/daemon/methods/message.rs` does for what these tests read,
//! cutting a body at `body_limit` with the same `mp_core::body` rule, and it
//! can hold its answers back until a test releases them, which is how a slow
//! answer for a row the cursor already left is staged. Every call is
//! recorded.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};

use crossterm::event::{KeyCode, KeyEvent};
use serde_json::{json, Value};

use crate::app::{App, EmailEntry, Focus, MailboxInfo, MailboxKind, MessageRef};

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// The bodies by row, every call, and a gate that holds `message.get`.
#[derive(Clone, Default)]
struct Daemon {
    bodies: Arc<HashMap<i64, String>>,
    calls: Calls,
    /// `true` while `message.get` answers wait.
    held: Arc<(Mutex<bool>, Condvar)>,
}

impl Daemon {
    fn hold(&self) {
        *self.held.0.lock().unwrap() = true;
    }

    fn release(&self) {
        *self.held.0.lock().unwrap() = false;
        self.held.1.notify_all();
    }

    fn gets(&self) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == "message.get")
            .map(|(_, p)| p.clone())
            .collect()
    }
}

impl crate::queries::Queries for Daemon {
    fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_string(), params.clone()));
        match method {
            // Answered in call order on the one session thread, so a
            // barrier's answer means every call posted before it is recorded.
            "test.barrier" => Ok(json!({})),
            "message.get" => {
                let (lock, released) = &*self.held;
                let mut held = lock.lock().unwrap();
                while *held {
                    held = released.wait(held).unwrap();
                }
                drop(held);
                let row = params["row_id"].as_i64().unwrap_or_default();
                let body = self.bodies.get(&row).cloned().unwrap_or_default();
                let limit = params["body_limit"].as_u64();
                let cut =
                    limit.and_then(|limit| mp_core::body::cut_for_preview(&body, limit as usize));
                let mut answer = json!({
                    "account": "work",
                    "body": cut.unwrap_or(&body),
                    "to": "me@x.example",
                });
                if cut.is_some() {
                    answer["body_truncated"] = json!(true);
                }
                Ok(answer)
            }
            other => Err(anyhow::anyhow!("unexpected {other}")),
        }
    }
}

fn received(row: i64) -> EmailEntry {
    EmailEntry {
        msg: Some(MessageRef::new(row)),
        selector: Some(format!("mp://work/inbox/m{row}")),
        subject: format!("Message {row}"),
        status: "inbox".to_string(),
        read: true,
        skip: None,
        ..crate::app::entry_from_skip(mp_protocol::draft::DraftSkip {
            path: "x.md".to_string(),
            error: String::new(),
        })
    }
}

/// The account `work` listing rows 1, 2 and 3 in its Inbox, on a session
/// whose daemon holds `bodies`.
fn app(bodies: &[(i64, String)]) -> (App, Daemon) {
    let daemon = Daemon {
        bodies: Arc::new(bodies.iter().cloned().collect()),
        ..Daemon::default()
    };
    let served = daemon.clone();
    let mut app = App::default_for_tests();
    app.account_config.name = "work".to_string();
    app.accounts = vec![crate::app::AccountState::for_tests("work")];
    app.mailboxes = vec![MailboxInfo {
        label: "Inbox".to_string(),
        icon: "",
        id: "inbox".to_string(),
        kind: MailboxKind::Inbox,
        server_name: None,
    }];
    app.emails = Arc::new(vec![received(1), received(2), received(3)]);
    app.email_cache = vec![Some(Arc::clone(&app.emails))];
    app.mailbox_counts = vec![3];
    app.rebuild_visible();
    app.session = Some(crate::session::Session::serving(move || served));
    (app, daemon)
}

/// Wait until the session thread has handled every call posted so far.
fn barrier(app: &App) {
    app.session
        .as_ref()
        .unwrap()
        .call("test.barrier", json!({}))
        .expect("the barrier answers");
}

fn down(app: &mut App) {
    app.handle_key(KeyEvent::from(KeyCode::Char('j')));
}

fn bodies() -> Vec<(i64, String)> {
    vec![
        (1, "body of one\n".to_string()),
        (2, "body of two\n".to_string()),
        (3, "body of three\n".to_string()),
    ]
}

/// Drawing a frame reads nothing from the daemon: the body read belongs to
/// the step before the draw, never inside `view`.
#[test]
fn drawing_a_frame_sends_no_body_read() {
    let (mut app, daemon) = app(&bodies());
    crate::ui::golden_frames::draw_only(&mut app, 120, 30);
    barrier(&app);
    assert!(daemon.gets().is_empty(), "a draw sent {:?}", daemon.gets());
}

/// The step before a frame asks for the cursor's body, capped to what a
/// pane can show, and the answer fills the pane once it lands.
#[test]
fn the_preview_asks_for_a_capped_body() {
    let (mut app, daemon) = app(&bodies());
    crate::ui::prepare(&mut app);
    app.settle_preview();
    let gets = daemon.gets();
    assert_eq!(gets.len(), 1, "{gets:?}");
    assert_eq!(gets[0]["row_id"], json!(1));
    assert_eq!(
        gets[0]["body_limit"],
        json!(crate::app::PREVIEW_BODY_LIMIT),
        "{gets:?}"
    );
    assert_eq!(app.preview_body.text(), "body of one\n");
}

/// An answer for a row the cursor has already left is dropped: the pane
/// never shows row 1's body under row 2, and row 2's own read follows.
#[test]
fn a_stale_answer_is_never_painted() {
    let (mut app, daemon) = app(&bodies());
    daemon.hold();
    crate::ui::prepare(&mut app);
    down(&mut app);
    crate::ui::prepare(&mut app);
    daemon.release();
    // Row 1's answer lands now; whatever the steps before the frames do
    // with it, row 1's body is never what the pane shows for row 2.
    for _ in 0..50 {
        crate::ui::prepare(&mut app);
        assert_ne!(app.preview_body.text(), "body of one\n");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    app.settle_preview();
    assert_eq!(app.preview_body.text(), "body of two\n");
    let rows: Vec<Value> = daemon.gets().iter().map(|g| g["row_id"].clone()).collect();
    assert_eq!(
        rows,
        vec![json!(1), json!(2)],
        "one read in flight at a time"
    );
}

/// A held key over many rows leaves one read in flight, and the pane ends
/// on the row the cursor stopped on.
#[test]
fn a_burst_of_moves_reads_the_row_it_stops_on() {
    let (mut app, daemon) = app(&bodies());
    daemon.hold();
    crate::ui::prepare(&mut app);
    down(&mut app);
    crate::ui::prepare(&mut app);
    down(&mut app);
    crate::ui::prepare(&mut app);
    daemon.release();
    app.settle_preview();
    assert_eq!(app.preview_body.text(), "body of three\n");
    let rows: Vec<Value> = daemon.gets().iter().map(|g| g["row_id"].clone()).collect();
    assert_eq!(
        rows,
        vec![json!(1), json!(3)],
        "row 2 was passed over unread"
    );
}

/// A long body shows capped in the pane, cut on a whole line; focusing the
/// reader asks again without the cap and shows the whole of it.
#[test]
fn the_reader_gets_the_whole_body() {
    let long = "Grüße aus München — 🦀\n".repeat(10_000);
    assert!(long.len() > crate::app::PREVIEW_BODY_LIMIT);
    let (mut app, daemon) = app(&[(1, long.clone())]);
    crate::ui::prepare(&mut app);
    app.settle_preview();
    let shown = app.preview_body.text().to_string();
    assert!(shown.len() <= crate::app::PREVIEW_BODY_LIMIT);
    assert!(long.starts_with(&shown) && shown.ends_with('\n'));

    app.focus = Focus::Preview;
    crate::ui::prepare(&mut app);
    app.settle_preview();
    assert_eq!(app.preview_body.text(), long, "the reader reads it all");
    let gets = daemon.gets();
    assert_eq!(gets.len(), 2, "{gets:?}");
    assert!(gets[1].get("body_limit").is_none(), "{gets:?}");
}

/// A body the cap does not reach is read once: focusing the reader does not
/// ask for it again.
#[test]
fn a_short_body_is_not_read_twice_for_the_reader() {
    let (mut app, daemon) = app(&bodies());
    crate::ui::prepare(&mut app);
    app.settle_preview();
    app.focus = Focus::Preview;
    crate::ui::prepare(&mut app);
    app.settle_preview();
    assert_eq!(daemon.gets().len(), 1, "{:?}", daemon.gets());
    assert_eq!(app.preview_body.text(), "body of one\n");
}
