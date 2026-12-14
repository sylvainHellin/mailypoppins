//! The sending mark on a draft row (PERSO-442): the TUI's counterpart of the
//! desktop list's `sending` badge.
//!
//! A draft is being sent from the moment this window's send starts until its
//! operation settles, and while any window's undo-send hold names it; the
//! row shows [`glyphs::SENDING`] for that span and loses it after.

use std::cell::RefCell;

use serde_json::{json, Value};

use mp_protocol::events::{KIND_SEND_HOLD_FIRED, KIND_SEND_HOLD_STARTED};
use mp_protocol::send::HoldStatus;
use mp_protocol::state::Bootstrap;
use mp_protocol::EventEnvelope;

use crate::app::{Action, App, EmailEntry};
use crate::commands::dispatch;
use crate::glyphs;
use crate::queries::Queries;
use crate::ui::golden_frames::{drafts_fixture, render_buffer, text_rows};

const INSTANCE: &str = "sending";

/// A door that answers every call with the operation id `op-1`.
#[derive(Default)]
struct Door {
    calls: RefCell<Vec<String>>,
}

impl Queries for Door {
    fn call(&self, method: &str, _params: Value) -> anyhow::Result<Value> {
        self.calls.borrow_mut().push(method.to_string());
        Ok(json!({"operation_id": "op-1"}))
    }
}

/// The Drafts fixture bootstrapped on [`INSTANCE`], so its events apply, with
/// a second readable draft and both readable ones approved.
fn drafts_app() -> App {
    let mut app = drafts_fixture();
    app.apply_bootstrap(&Bootstrap {
        instance_id: INSTANCE.to_string(),
        revision: 1,
        ..Bootstrap::default()
    });
    let mut emails = (*app.emails).clone();
    emails[1].status = "approved".to_string();
    let mut other = emails[1].clone();
    other.draft_id = Some("draft-2".to_string());
    other.subject = "Angebot".to_string();
    other.status = "draft".to_string();
    emails.push(other);
    app.emails = std::sync::Arc::new(emails);
    app.email_cache = vec![None, Some(std::sync::Arc::clone(&app.emails)), None, None];
    app.rebuild_visible();
    app
}

fn draft<'a>(app: &'a App, id: &str) -> &'a EmailEntry {
    app.emails
        .iter()
        .find(|e| e.draft_id.as_deref() == Some(id))
        .expect("the fixture lists the draft")
}

fn sending(app: &App) -> Vec<String> {
    app.emails
        .iter()
        .filter(|e| app.is_sending(e))
        .filter_map(|e| e.draft_id.clone())
        .collect()
}

fn hold(account: &str, draft_id: &str) -> HoldStatus {
    HoldStatus {
        operation_id: "op-other".to_string(),
        account: account.to_string(),
        draft_id: draft_id.to_string(),
        subject: "Re: Statusbericht KW31".to_string(),
        hold_secs: 20,
        remaining_secs: 20,
        fires_at: "2026-07-30T09:00:20Z".to_string(),
        origin: "gui".to_string(),
    }
}

fn event(revision: u64, kind: &str, payload: Value) -> EventEnvelope {
    EventEnvelope {
        instance_id: INSTANCE.to_string(),
        revision,
        kind: kind.to_string(),
        payload,
    }
}

fn finished(revision: u64, state: &str) -> EventEnvelope {
    event(
        revision,
        "operation.finished",
        json!({"operation_id": "op-1", "state": state, "result": {"sent": 1, "failed": 0}}),
    )
}

/// `x` on a draft starts `send.draft`; the draft is marked from that moment,
/// before any hold event lands, and the other draft is not.
#[test]
fn a_draft_this_window_sends_is_marked_until_its_send_settles() {
    let _data = mp_core::config::test_env::TestDataDir::new();
    let mut app = drafts_app();
    assert!(sending(&app).is_empty(), "nothing is sent yet");

    let door = Door::default();
    let account = app.account_config.name.clone();
    crate::commands::start_draft_send(&mut app, &door, &account, 0, "draft-1");
    assert_eq!(sending(&app), ["draft-1"]);

    app.apply_event(&finished(2, "succeeded"));
    assert!(sending(&app).is_empty(), "the settled send leaves no mark");
}

/// A send that fails leaves the draft in the list, and unmarked.
#[test]
fn a_failed_send_drops_the_mark() {
    let _data = mp_core::config::test_env::TestDataDir::new();
    let mut app = drafts_app();
    let door = Door::default();
    let account = app.account_config.name.clone();
    crate::commands::start_draft_send(&mut app, &door, &account, 0, "draft-1");
    app.apply_event(&event(
        2,
        "operation.finished",
        json!({"operation_id": "op-1", "state": "failed", "error": {"code": "x", "message": "boom"}}),
    ));
    assert!(sending(&app).is_empty());
}

/// `cX` sends every approved draft of the account: the approved ones the
/// list shows are marked, the unapproved one is not.
#[test]
fn send_approved_marks_the_approved_drafts_the_list_shows() {
    let _data = mp_core::config::test_env::TestDataDir::new();
    let mut app = drafts_app();
    let door = Door::default();
    dispatch(&mut app, &door, &Action::SendApproved);
    assert_eq!(door.calls.borrow().as_slice(), ["send.approved"]);
    assert_eq!(sending(&app), ["draft-1"]);
    assert!(!app.is_sending(draft(&app, "draft-2")));

    app.apply_event(&finished(2, "succeeded"));
    assert!(sending(&app).is_empty());
}

/// A hold another window armed marks the draft it names for as long as it
/// counts down; a hold for the same id on another account marks nothing.
#[test]
fn another_windows_hold_marks_its_draft_while_it_counts_down() {
    let _data = mp_core::config::test_env::TestDataDir::new();
    let mut app = drafts_app();
    let account = app.account_config.name.clone();

    let elsewhere = hold("someone-else", "draft-1");
    app.apply_event(&event(
        2,
        KIND_SEND_HOLD_STARTED,
        serde_json::to_value(&elsewhere).unwrap(),
    ));
    assert!(sending(&app).is_empty(), "another account's draft-1");

    let mut here = hold(&account, "draft-1");
    here.operation_id = "op-here".to_string();
    app.apply_event(&event(
        3,
        KIND_SEND_HOLD_STARTED,
        serde_json::to_value(&here).unwrap(),
    ));
    assert_eq!(sending(&app), ["draft-1"]);

    app.apply_event(&event(
        4,
        KIND_SEND_HOLD_FIRED,
        serde_json::to_value(&here).unwrap(),
    ));
    assert!(
        sending(&app).is_empty(),
        "the other window owns the send now"
    );
}

/// The row draws the sending glyph in `info` beside the approved one, and
/// only on the draft being sent.
#[test]
fn the_row_of_a_draft_being_sent_draws_the_sending_glyph() {
    let _data = mp_core::config::test_env::TestDataDir::new();
    let mut app = drafts_app();
    let door = Door::default();
    let account = app.account_config.name.clone();
    crate::commands::start_draft_send(&mut app, &door, &account, 0, "draft-1");

    let buffer = render_buffer(&mut app, 120, 40);
    let rows = text_rows(&buffer);
    let lines: Vec<&str> = rows.lines().collect();
    let line_of = |needle: &str| {
        lines
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no row with {needle:?}:\n{rows}"))
    };
    let sent = line_of("Re: S");
    let other = line_of("Angebot");
    assert!(
        lines[sent].contains(glyphs::SENDING.rich),
        "{}",
        lines[sent]
    );
    assert!(
        lines[sent].contains(glyphs::APPROVED.rich),
        "{}",
        lines[sent]
    );
    assert!(
        !lines[other].contains(glyphs::SENDING.rich),
        "{}",
        lines[other]
    );
    assert!(
        !lines[other].contains(glyphs::APPROVED.rich),
        "{}",
        lines[other]
    );

    let y = sent as u16;
    let x = (0..buffer.area().width)
        .find(|&x| buffer[(x, y)].symbol() == glyphs::SENDING.rich)
        .expect("the sending glyph's cell");
    assert_eq!(buffer[(x, y)].fg, crate::theme::active().info);
}
