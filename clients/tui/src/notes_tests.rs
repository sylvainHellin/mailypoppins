//! The notes on mail in the TUI (PERSO-315): `n` and its prompt over the
//! list, the row glyph's state, `fN`, the `N` list with its keys, and
//! `note.changed` keeping the rows and an open list live.
//!
//! The daemon is a door that keeps the notes in a vector and answers the
//! `note.*` calls the way `src/daemon/methods/note.rs` does for what these
//! tests read; every call is recorded.

use std::sync::{Arc, Mutex};

use crossterm::event::{KeyCode, KeyEvent};
use serde_json::{json, Value};

use mp_core::agent_send::{Outcome, SendError};
use mp_protocol::events::KIND_NOTE_CHANGED;
use mp_protocol::note::{Note, NoteState};
use mp_protocol::state::Bootstrap;
use mp_protocol::EventEnvelope;

use crate::app::{
    Action, App, EmailEntry, MailboxInfo, MailboxKind, MessageRef, NoteTarget, Overlay,
};

const INSTANCE: &str = "notes-tests";

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// The daemon's notes and every call made to it.
#[derive(Clone, Default)]
struct Daemon {
    notes: Arc<Mutex<Vec<Note>>>,
    calls: Calls,
    /// A daemon older than D4, whose `message.get` ignores `note: true`.
    no_note_key: bool,
}

impl crate::queries::Queries for Daemon {
    fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_string(), params.clone()));
        let mut notes = self.notes.lock().unwrap();
        match method {
            "note.get" => {
                let selector = params["selector"].as_str().unwrap_or_default();
                let note = notes
                    .iter()
                    .find(|n| n.selector.as_deref() == Some(selector))
                    .cloned();
                Ok(json!({ "note": note }))
            }
            "message.get" => {
                let mut answer = json!({ "body": "Hello", "to": "me@x.example" });
                if params["note"] == json!(true) && !self.no_note_key {
                    let row = params["row_id"].as_i64().unwrap_or_default();
                    let selector = format!("mp://work/inbox/{}@x", ["a", "b"][row as usize - 1]);
                    let note = notes
                        .iter()
                        .find(|n| n.selector.as_deref() == Some(selector.as_str()))
                        .cloned();
                    answer["note"] = json!(note);
                }
                Ok(answer)
            }
            "note.list" => Ok(json!({ "notes": *notes })),
            "note.set" | "note.set_many" => Ok(json!({ "notes": [] })),
            "note.clear" => {
                let before = notes.len();
                let id = params["id"].as_str().unwrap_or_default().to_string();
                notes.retain(|n| n.id != id);
                Ok(json!({ "removed": before - notes.len() }))
            }
            "note.clear_done" => {
                let before = notes.len();
                notes.retain(|n| n.state != NoteState::Done);
                Ok(json!({ "removed": before - notes.len() }))
            }
            "note.export" => {
                let ids: Vec<&str> = notes
                    .iter()
                    .filter(|n| n.state == NoteState::Open)
                    .map(|n| n.id.as_str())
                    .collect();
                Ok(json!({ "text": format!("I have notes {ids:?}"), "ids": ids }))
            }
            "note.handoff" => {
                let ids = params["ids"].clone();
                Ok(json!({ "text": "I have notes", "ids": ids }))
            }
            other => Err(anyhow::anyhow!("unexpected {other}")),
        }
    }
}

fn note(id: &str, key: &str, state: NoteState) -> Note {
    Note {
        id: id.to_string(),
        selector: Some(format!("mp://work/inbox/{key}")),
        account: "work".to_string(),
        message_id: Some(key.to_string()),
        draft_id: None,
        text: "say yes".to_string(),
        state,
        result: (state == NoteState::Done).then(|| "Drafted a reply".to_string()),
        created: "2026-11-16T10:00:00Z".to_string(),
        updated: "2026-11-16T10:00:00Z".to_string(),
        from: "Stefan <s@x.example>".to_string(),
        to: "me@x.example".to_string(),
        subject: format!("About {key}"),
        orphaned: false,
    }
}

fn received(row: i64, key: &str) -> EmailEntry {
    EmailEntry {
        msg: Some(MessageRef::new(row)),
        selector: Some(format!("mp://work/inbox/{key}")),
        subject: format!("About {key}"),
        status: "inbox".to_string(),
        read: true,
        ..crate::app::entry_from_skip(mp_protocol::draft::DraftSkip {
            path: "x.md".to_string(),
            error: String::new(),
        })
    }
}

/// The account `work` listing `emails` in its Inbox, with a session on a
/// daemon holding `notes`, past the bootstrap at 10.
fn app(emails: Vec<EmailEntry>, notes: Vec<Note>) -> (App, Daemon) {
    app_on(Daemon::default(), emails, notes)
}

/// [`app`] on a given daemon, an older one say.
fn app_on(daemon: Daemon, emails: Vec<EmailEntry>, notes: Vec<Note>) -> (App, Daemon) {
    *daemon.notes.lock().unwrap() = notes;
    let served = daemon.clone();
    let mut app = App::default_for_tests();
    app.account_config.name = "work".to_string();
    app.accounts = vec![crate::app::AccountState::for_tests("work")];
    let mailbox = |label: &str, id: &str, kind: MailboxKind| MailboxInfo {
        label: label.to_string(),
        icon: "",
        id: id.to_string(),
        kind,
        server_name: None,
    };
    app.mailboxes = vec![
        mailbox("Inbox", "inbox", MailboxKind::Inbox),
        mailbox("Sent", "sent", MailboxKind::Sent),
    ];
    app.emails = Arc::new(emails);
    app.email_cache = vec![Some(Arc::clone(&app.emails)), Some(Arc::new(Vec::new()))];
    app.mailbox_counts = vec![app.emails.len(), 0];
    app.rebuild_visible();
    app.session = Some(crate::session::Session::serving(move || served));
    app.apply_bootstrap(&Bootstrap {
        instance_id: INSTANCE.to_string(),
        revision: 10,
        ..Default::default()
    });
    (app, daemon)
}

fn press(app: &mut App, c: char) {
    app.handle_key(KeyEvent::from(KeyCode::Char(c)));
}

fn key(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::from(code));
}

fn typed(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, c);
    }
}

/// The calls after the ones the bootstrap made, `note.*` only.
fn calls(daemon: &Daemon) -> Vec<(String, Value)> {
    daemon
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m.starts_with("note."))
        .cloned()
        .collect()
}

fn changed(revision: u64, notes: &[Note]) -> EventEnvelope {
    EventEnvelope {
        instance_id: INSTANCE.to_string(),
        revision,
        kind: KIND_NOTE_CHANGED.to_string(),
        payload: json!({ "notes": notes }),
    }
}

/// `n` opens straight on the text line: what is typed is the note, Enter
/// sets it, and no preset is asked for or sent; Esc writes nothing.
#[test]
fn n_opens_on_the_text_line_and_enter_sets_the_note() {
    let (mut app, daemon) = app(vec![received(1, "a@x")], vec![]);
    press(&mut app, 'n');
    key(&mut app, KeyCode::Esc);
    assert!(app.note_prompt.is_none());
    assert!(calls(&daemon).is_empty(), "Esc wrote nothing");
    press(&mut app, 'n');
    assert!(app.note_prompt.is_some());
    typed(&mut app, "yes, Tuesday");
    key(&mut app, KeyCode::Enter);
    assert!(app.note_prompt.is_none());
    assert_eq!(
        calls(&daemon),
        [(
            "note.set".to_string(),
            json!({"selector": "mp://work/inbox/a@x", "text": "yes, Tuesday"})
        )]
    );
    assert_eq!(app.status_message.as_deref(), Some("Note set"));
}

/// Enter on an empty line is refused with a sentence on unnoted mail, and
/// clears the note on mail that has one, the status line saying so.
#[test]
fn enter_on_an_empty_line_clears_a_note_and_is_refused_without_one() {
    let mut noted = received(1, "a@x");
    noted.note = Some(NoteState::Open);
    let (mut app, daemon) = app(
        vec![noted, received(2, "b@x")],
        vec![note("n1", "a@x", NoteState::Open)],
    );
    press(&mut app, 'j');
    press(&mut app, 'n');
    key(&mut app, KeyCode::Enter);
    assert!(app.note_prompt.is_some(), "the prompt stays open");
    assert!(calls(&daemon).iter().all(|(m, _)| m == "note.get"));
    assert!(
        app.status_message
            .as_deref()
            .is_some_and(|s| s.contains("Type the instruction")),
        "{:?}",
        app.status_message
    );
    key(&mut app, KeyCode::Esc);

    press(&mut app, 'k');
    press(&mut app, 'n');
    for _ in "say yes".chars() {
        key(&mut app, KeyCode::Backspace);
    }
    key(&mut app, KeyCode::Enter);
    assert!(app.note_prompt.is_none());
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some(("note.clear".to_string(), json!({"id": "n1"})))
    );
    assert_eq!(app.status_message.as_deref(), Some("Note cleared"));
}

/// Backspace on an empty line does nothing: holding it on a pre-filled line
/// empties the line and never deletes the note or closes the prompt.
#[test]
fn backspace_on_an_empty_line_does_nothing() {
    let mut noted = received(1, "a@x");
    noted.note = Some(NoteState::Open);
    let (mut app, daemon) = app(vec![noted], vec![note("n1", "a@x", NoteState::Open)]);
    press(&mut app, 'n');
    for _ in 0..20 {
        key(&mut app, KeyCode::Backspace);
    }
    assert!(app.note_prompt.is_some(), "the prompt stays open");
    assert!(
        calls(&daemon).iter().all(|(m, _)| m == "note.get"),
        "{:?}",
        calls(&daemon)
    );
    typed(&mut app, "say no");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some((
            "note.set".to_string(),
            json!({"selector": "mp://work/inbox/a@x", "text": "say no"})
        ))
    );
}

/// At 80x24 the reader alone is drawn once `Tab` gives it the keyboard,
/// and `n` there still draws the prompt line (PERSO-429) with its keys, then
/// the typed text, whichever card has the focus.
#[test]
fn the_note_prompt_is_drawn_over_the_reader_on_one_card() {
    use crate::ui::golden_frames::{render_buffer, text_rows};
    let (mut app, _daemon) = app(vec![received(1, "a@x")], vec![]);
    render_buffer(&mut app, 80, 24);
    key(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, crate::app::Focus::Headers);
    press(&mut app, 'n');
    assert!(app.note_prompt.is_some());
    let text = text_rows(&render_buffer(&mut app, 80, 24));
    assert!(text.contains("note: "), "{text}");
    assert!(text.contains("Enter   save"), "{text}");
    assert!(text.contains("Ctrl+S  save and send"), "{text}");
    assert!(!text.contains("preset"), "{text}");
    typed(&mut app, "yes, Tuesday");
    let text = text_rows(&render_buffer(&mut app, 80, 24));
    assert!(text.contains("yes, Tuesday"), "{text}");
}

/// On a `v` selection the note goes to every selected row in one call.
#[test]
fn n_on_a_selection_sets_the_note_on_each_row() {
    let (mut app, daemon) = app(
        vec![received(1, "a@x"), received(2, "b@x"), received(3, "c@x")],
        vec![],
    );
    press(&mut app, 'v');
    press(&mut app, 'j');
    press(&mut app, 'j');
    press(&mut app, 'v');
    press(&mut app, 'n');
    typed(&mut app, "file it");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some((
            "note.set_many".to_string(),
            json!({
                "selectors": ["mp://work/inbox/a@x", "mp://work/inbox/c@x"],
                "text": "file it"
            })
        ))
    );
    assert_eq!(
        app.status_message.as_deref(),
        Some("Note set on 2 messages")
    );
}

/// A `v` selection of one noted row, the cursor elsewhere, opens `n` on
/// that note's text, as the desktop does on one marked row: Enter keeps
/// the edit on it, and an empty Enter clears it.
#[test]
fn n_on_a_selection_of_one_noted_row_edits_and_clears_its_note() {
    let mut noted = received(1, "a@x");
    noted.note = Some(NoteState::Open);
    let (mut app, daemon) = app(
        vec![noted, received(2, "b@x")],
        vec![note("n1", "a@x", NoteState::Open)],
    );
    press(&mut app, 'v');
    press(&mut app, 'j');
    press(&mut app, 'n');
    assert_eq!(
        calls(&daemon),
        [(
            "note.get".to_string(),
            json!({"selector": "mp://work/inbox/a@x"})
        )]
    );
    typed(&mut app, "!");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some((
            "note.set".to_string(),
            json!({"selector": "mp://work/inbox/a@x", "text": "say yes!"})
        ))
    );

    press(&mut app, 'n');
    for _ in "say yes".chars() {
        key(&mut app, KeyCode::Backspace);
    }
    key(&mut app, KeyCode::Enter);
    assert!(app.note_prompt.is_none());
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some(("note.clear".to_string(), json!({"id": "n1"})))
    );
    assert_eq!(app.status_message.as_deref(), Some("Note cleared"));
}

/// `n` on a noted row reads its note and opens on its text, the hint
/// saying an empty Enter clears it; a done note opens on an empty line with
/// its result shown, so what is typed is a new instruction.
#[test]
fn n_on_a_noted_row_edits_it_and_on_a_done_one_takes_a_new_instruction() {
    use crate::ui::golden_frames::{render_buffer, text_rows};
    let mut open = received(1, "a@x");
    open.note = Some(NoteState::Open);
    let mut done = received(2, "b@x");
    done.note = Some(NoteState::Done);
    let (mut app, daemon) = app(
        vec![open, done],
        vec![
            note("n1", "a@x", NoteState::Open),
            note("n2", "b@x", NoteState::Done),
        ],
    );
    // One card below 100 columns: the prompt line spans the terminal.
    press(&mut app, 'n');
    let text = text_rows(&render_buffer(&mut app, 99, 30));
    assert!(text.contains("say yes"), "{text}");
    assert!(text.contains("empty: clear the note"), "{text}");
    typed(&mut app, "!");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some((
            "note.set".to_string(),
            json!({"selector": "mp://work/inbox/a@x", "text": "say yes!"})
        ))
    );

    press(&mut app, 'j');
    press(&mut app, 'n');
    let text = text_rows(&render_buffer(&mut app, 99, 30));
    assert!(text.contains("done: Drafted a reply"), "{text}");
    typed(&mut app, "now say no");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some((
            "note.set".to_string(),
            json!({"selector": "mp://work/inbox/b@x", "text": "now say no"})
        ))
    );
}

/// The methods of every call after the bootstrap, in order.
fn methods(daemon: &Daemon) -> Vec<String> {
    daemon
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|(m, _)| m.clone())
        .filter(|m| m == "message.get" || m.starts_with("note."))
        .collect()
}

/// The params of each `message.get`, in order.
fn message_gets(daemon: &Daemon) -> Vec<Value> {
    daemon
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == "message.get")
        .map(|(_, params)| params.clone())
        .collect()
}

/// [`received`] with a body to preview: not the parse-skipped draft its
/// base entry is.
fn readable(row: i64, key: &str) -> EmailEntry {
    EmailEntry {
        skip: None,
        ..received(row, key)
    }
}

/// One frame's preview refresh, as `ui::draw` runs it, then the read let
/// land and the next frame's refresh.
fn open_the_cursor_row(app: &mut App) {
    app.refresh_preview_body();
    app.refresh_preview_note();
    app.settle_preview();
    app.refresh_preview_note();
}

/// Opening a noted row costs one daemon request (D4): its `message.get`
/// asks the note with the body, and the band shows it with no `note.get`;
/// a row without a note asks nothing extra.
#[test]
fn opening_a_noted_row_reads_its_note_in_the_body_read() {
    let mut open = readable(1, "a@x");
    open.note = Some(NoteState::Open);
    let (mut app, daemon) = app(
        vec![open, readable(2, "b@x")],
        vec![note("n1", "a@x", NoteState::Open)],
    );
    open_the_cursor_row(&mut app);
    assert_eq!(methods(&daemon), ["message.get"]);
    let asked = message_gets(&daemon)[0].clone();
    assert_eq!(asked["note"], json!(true), "{asked}");
    assert_eq!(
        app.preview_note.note.as_ref().map(|n| n.id.as_str()),
        Some("n1")
    );
    assert_eq!(app.preview_body.text(), "Hello");

    // A frame on the same row asks nothing again.
    open_the_cursor_row(&mut app);
    assert_eq!(methods(&daemon), ["message.get"]);

    // The row without a note: the body read alone, without `note`.
    press(&mut app, 'j');
    open_the_cursor_row(&mut app);
    assert_eq!(methods(&daemon), ["message.get", "message.get"]);
    let asked = message_gets(&daemon)[1].clone();
    assert!(asked.get("note").is_none(), "{asked}");
    assert_eq!(app.preview_note.note, None);
}

/// A note answer that comes back after the cursor left its row does not land
/// on the row the cursor is on now: the band shows nothing of the first
/// row's note on the second, whose own read then brings its note (D4).
#[test]
fn a_late_note_answer_does_not_land_on_the_row_the_cursor_moved_to() {
    let mut first = readable(1, "a@x");
    first.note = Some(NoteState::Open);
    let mut second = readable(2, "b@x");
    second.note = Some(NoteState::Open);
    let (mut app, daemon) = app(
        vec![first, second],
        vec![
            note("n1", "a@x", NoteState::Open),
            note("n2", "b@x", NoteState::Open),
        ],
    );
    app.refresh_preview_body();
    assert!(app.preview_pending(), "the first row's read is out");
    press(&mut app, 'j');
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.preview_pending() {
        app.take_preview_answers();
        assert!(
            std::time::Instant::now() < deadline,
            "the read never came back"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(
        app.preview_note.note.as_ref().map(|n| n.id.as_str()),
        None,
        "the first row's note landed under the second"
    );

    open_the_cursor_row(&mut app);
    assert_eq!(methods(&daemon), ["message.get", "message.get"]);
    assert_eq!(message_gets(&daemon)[1]["row_id"], json!(2));
    assert_eq!(
        app.preview_note.note.as_ref().map(|n| n.id.as_str()),
        Some("n2")
    );
}

/// A daemon older than D4 answers `message.get` without the note: the band
/// falls back to its own `note.get`, as before.
#[test]
fn an_older_daemon_still_shows_the_band_through_note_get() {
    let mut open = readable(1, "a@x");
    open.note = Some(NoteState::Open);
    let older = Daemon {
        no_note_key: true,
        ..Daemon::default()
    };
    let (mut app, daemon) = app_on(older, vec![open], vec![note("n1", "a@x", NoteState::Open)]);
    open_the_cursor_row(&mut app);
    assert_eq!(methods(&daemon), ["message.get", "note.get"]);
    assert_eq!(
        app.preview_note.note.as_ref().map(|n| n.id.as_str()),
        Some("n1")
    );
}

/// `note.changed` gives each row its note's state, a message by its key in
/// any mailbox; `fN` then lists only the noted rows.
#[test]
fn note_changed_patches_the_rows_and_fn_lists_the_noted() {
    let (mut app, _daemon) = app(vec![received(1, "a@x"), received(2, "b@x")], vec![]);
    let mut archived = note("n1", "b@x", NoteState::HandedOff);
    archived.selector = Some("mp://work/Archive/b@x".to_string());
    assert_eq!(
        app.apply_event(&changed(11, &[archived])),
        crate::events::Applied::Rows
    );
    let states: Vec<Option<NoteState>> = app.emails.iter().map(|e| e.note).collect();
    assert_eq!(states, [None, Some(NoteState::HandedOff)]);
    assert_eq!(
        app.email_cache[0].as_ref().map(|c| c[1].note),
        Some(Some(NoteState::HandedOff)),
        "the cached list is the patched one"
    );
    assert!(app.email_cache[1].is_none(), "another mailbox reads again");

    press(&mut app, 'f');
    press(&mut app, 'N');
    assert!(app.noted_only);
    assert_eq!(app.visible.len(), 1);
    assert_eq!(app.status_message.as_deref(), Some("Noted only (1)"));
    // Its note cleared elsewhere, the row leaves the noted view.
    app.apply_event(&changed(12, &[]));
    assert!(app.visible.is_empty());
    press(&mut app, 'f');
    press(&mut app, 'N');
    assert_eq!(app.visible.len(), 2);
}

/// `N` lists every note; `d` drops one, `D` the done ones, `y` and `x`
/// queue the copy and the hand-off, Esc closes; an open list takes the list
/// a `note.changed` carries.
#[test]
fn the_notes_list_drops_copies_and_hands_off() {
    let (mut app, daemon) = app(
        vec![received(1, "a@x")],
        vec![
            note("n1", "a@x", NoteState::Open),
            note("n2", "b@x", NoteState::Done),
        ],
    );
    press(&mut app, 'N');
    let Overlay::Notes(overlay) = &app.overlay else {
        panic!("the notes list is not open");
    };
    assert_eq!(overlay.notes.len(), 2);
    assert_eq!(overlay.open_count(), 1);
    assert_eq!(crate::app::note_instruction(&overlay.notes[0]), "say yes");
    press(&mut app, 'y');
    assert!(matches!(
        app.pending_actions.back(),
        Some(Action::CopyNotesExport)
    ));
    press(&mut app, 'x');
    assert!(matches!(
        app.pending_actions.back(),
        Some(Action::HandOffNotes)
    ));
    press(&mut app, 'j');
    press(&mut app, 'd');
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some(("note.clear".to_string(), json!({"id": "n2"})))
    );
    press(&mut app, 'D');
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some(("note.clear_done".to_string(), json!({})))
    );
    app.apply_event(&changed(11, &[note("n1", "a@x", NoteState::Open)]));
    match &app.overlay {
        Overlay::Notes(overlay) => {
            assert_eq!(overlay.notes.len(), 1);
            assert_eq!(overlay.selected, 0);
        }
        _ => panic!("the list closed"),
    }
    key(&mut app, KeyCode::Esc);
    assert!(matches!(app.overlay, Overlay::None));
}

/// What the hand-off runs, standing in for the terminal: every start is
/// recorded in the daemon's call log as `launch`, every send to the running
/// agent as `send`, so the log orders them among the `note.*` calls; with
/// `fails` set the agent does not start, and `sends` is what each send
/// answers.
struct Launcher {
    calls: Calls,
    fails: Option<String>,
    copied: Vec<String>,
    env: crate::agent_launch::Env,
    space: Option<String>,
    sends: std::collections::VecDeque<Result<Outcome, SendError>>,
}

impl Launcher {
    fn new(daemon: &Daemon, fails: Option<&str>) -> Self {
        Launcher {
            calls: Arc::clone(&daemon.calls),
            fails: fails.map(str::to_string),
            copied: Vec::new(),
            env: crate::agent_launch::Env::default(),
            space: None,
            sends: Default::default(),
        }
    }

    /// The TUI in a pane of the Herdr app space `sp7`, the agent's sends
    /// answering `sends` in turn.
    fn in_herdr_app(daemon: &Daemon, sends: Vec<Result<Outcome, SendError>>) -> Self {
        Launcher {
            env: crate::agent_launch::Env {
                herdr_app: true,
                ..Default::default()
            },
            space: Some("sp7".to_string()),
            sends: sends.into(),
            ..Launcher::new(daemon, None)
        }
    }
}

impl crate::actions::Launcher for Launcher {
    fn env(&self) -> crate::agent_launch::Env {
        self.env
    }

    fn space(&mut self) -> Option<String> {
        self.space.clone()
    }

    fn send(
        &mut self,
        place: crate::agent_launch::Place,
        space: Option<&str>,
        agent: crate::actions::AgentSend<'_>,
    ) -> Result<Outcome, SendError> {
        self.calls.lock().unwrap().push((
            "send".to_string(),
            json!({
                "place": place.word(),
                "space": space,
                "program": agent.command.first(),
                "batch": agent.batch.file_name().map(|n| n.to_string_lossy().into_owned()),
            }),
        ));
        self.sends
            .pop_front()
            .expect("an answer scripted for the send")
    }

    fn copy(&mut self, text: &str) -> crate::clipboard::CopyOutcome {
        self.copied.push(text.to_string());
        crate::clipboard::CopyOutcome::System
    }

    fn start(
        &mut self,
        app: &mut App,
        launch: crate::agent_launch::Launch,
        _space: Option<&str>,
        started: &mut dyn FnMut(&mut App),
    ) -> anyhow::Result<Result<(), String>> {
        let argv = match launch {
            crate::agent_launch::Launch::Run(argv) => argv,
            crate::agent_launch::Launch::HerdrApp { argv, .. } => argv,
            other => panic!("a test launches tmux or the Herdr app, not {other:?}"),
        };
        self.calls
            .lock()
            .unwrap()
            .push(("launch".to_string(), json!(argv)));
        match &self.fails {
            Some(why) => Ok(Err(why.clone())),
            None => {
                started(app);
                Ok(Ok(()))
            }
        }
    }
}

/// The `note.*` calls and the launches, in order, from the first one on.
fn calls_and_launches(daemon: &Daemon) -> Vec<String> {
    daemon
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m.starts_with("note.") || m == "launch" || m == "send")
        .map(|(m, _)| m.clone())
        .collect()
}

/// Two open notes and a done one, the agent opened in a tmux pane from a
/// directory that exists, the batch files under a scratch data dir.
fn handing_off(open_in: mp_core::config::AgentOpenIn) -> (App, Daemon, tempfile::TempDir) {
    handing_off_notes(
        open_in,
        vec![
            note("n1", "a@x", NoteState::Open),
            note("n2", "b@x", NoteState::Done),
            note("n3", "c@x", NoteState::Open),
        ],
    )
}

/// `notes` in the daemon, the agent opened from a directory that exists.
fn handing_off_notes(
    open_in: mp_core::config::AgentOpenIn,
    notes: Vec<Note>,
) -> (App, Daemon, tempfile::TempDir) {
    let (mut app, daemon) = app(vec![received(1, "a@x")], notes);
    let cwd = tempfile::tempdir().expect("a scratch dir");
    app.global_config.agent.open_in = open_in;
    app.global_config.agent.cwd = cwd.path().display().to_string();
    (app, daemon, cwd)
}

/// `x`: `note.export`, then the launch, then `note.handoff` on exactly the
/// exported ids, only once the agent started; a launch that fails marks
/// nothing and says the notes stay open, and `open_in = "clipboard"`
/// starts no agent, so it copies the prompt and marks nothing, as the
/// desktop does.
#[test]
fn x_marks_the_exported_notes_handed_off_only_once_the_agent_started() {
    let _data = mp_core::config::test_env::TestDataDir::new();
    let (mut app, daemon, _cwd) = handing_off(mp_core::config::AgentOpenIn::Tmux);

    let mut failing = Launcher::new(&daemon, Some("tmux: no server running"));
    crate::actions::hand_off_with(&mut app, &mut failing).expect("no terminal error");
    assert_eq!(calls_and_launches(&daemon), ["note.export", "launch"]);
    assert_eq!(
        app.status_message.as_deref(),
        Some("Cannot start the agent: tmux: no server running; the notes stay open")
    );

    daemon.calls.lock().unwrap().clear();
    let mut starting = Launcher::new(&daemon, None);
    crate::actions::hand_off_with(&mut app, &mut starting).expect("no terminal error");
    assert_eq!(
        calls_and_launches(&daemon),
        ["note.export", "launch", "note.handoff"]
    );
    let log = daemon.calls.lock().unwrap().clone();
    let launched = &log.iter().find(|(m, _)| m == "launch").expect("a launch").1;
    assert_eq!(launched[0], "tmux", "{launched}");
    assert_eq!(
        log.last().cloned(),
        Some(("note.handoff".to_string(), json!({"ids": ["n1", "n3"]})))
    );
    assert_eq!(
        app.status_message.as_deref(),
        Some("Started the agent on 2 notes in a tmux pane")
    );
    assert!(starting.copied.is_empty(), "nothing goes to the clipboard");

    daemon.calls.lock().unwrap().clear();
    app.global_config.agent.open_in = mp_core::config::AgentOpenIn::Clipboard;
    let mut copying = Launcher::new(&daemon, None);
    crate::actions::hand_off_with(&mut app, &mut copying).expect("no terminal error");
    assert_eq!(calls_and_launches(&daemon), ["note.export"]);
    assert_eq!(copying.copied, [r#"I have notes ["n1", "n3"]"#]);
    assert_eq!(
        app.status_message.as_deref(),
        Some("Copied the prompt for 2 notes; open_in = clipboard starts no agent")
    );
}

/// In the Herdr app, `x` sends the open notes to the running agent: each
/// outcome that reaches it marks exactly the exported notes handed off and
/// says what happened; nothing is launched beside it.
#[test]
fn x_in_the_herdr_app_sends_to_the_running_agent() {
    let _data = mp_core::config::test_env::TestDataDir::new();
    let (mut app, daemon, _cwd) = handing_off(mp_core::config::AgentOpenIn::Auto);
    for (outcome, said) in [
        (Outcome::Sent, "Sent 2 notes to the agent"),
        (
            Outcome::Queued,
            "Queued 2 notes for the agent after its turn",
        ),
        (Outcome::Started, "Started the agent on 2 notes"),
        (
            Outcome::Steered,
            "Sent 2 notes into the agent's current turn",
        ),
    ] {
        daemon.calls.lock().unwrap().clear();
        let mut launcher = Launcher::in_herdr_app(&daemon, vec![Ok(outcome)]);
        crate::actions::hand_off_with(&mut app, &mut launcher).expect("no terminal error");
        assert_eq!(
            calls_and_launches(&daemon),
            ["note.export", "send", "note.handoff"],
            "{outcome:?}"
        );
        let log = daemon.calls.lock().unwrap().clone();
        let sent = &log.iter().find(|(m, _)| m == "send").expect("a send").1;
        assert_eq!(sent["place"], "the Herdr app", "{sent}");
        assert_eq!(sent["space"], "sp7", "{sent}");
        assert_eq!(sent["program"], "pi", "{sent}");
        assert!(
            sent["batch"]
                .as_str()
                .is_some_and(|b| b.starts_with("batch-")),
            "{sent}"
        );
        assert_eq!(
            log.last().cloned(),
            Some(("note.handoff".to_string(), json!({"ids": ["n1", "n3"]})))
        );
        assert_eq!(app.status_message.as_deref(), Some(said), "{outcome:?}");
    }
}

/// An agent waiting on a dialog, or a failed send, marks nothing and says
/// why; the notes stay open and no other agent starts.
#[test]
fn x_to_an_agent_that_cannot_take_the_notes_marks_nothing() {
    let _data = mp_core::config::test_env::TestDataDir::new();
    let (mut app, daemon, _cwd) = handing_off(mp_core::config::AgentOpenIn::Auto);
    let blocked = SendError::Blocked {
        terminal: "email".to_string(),
    };
    let mut launcher = Launcher::in_herdr_app(&daemon, vec![Err(blocked)]);
    crate::actions::hand_off_with(&mut app, &mut launcher).expect("no terminal error");
    assert_eq!(calls_and_launches(&daemon), ["note.export", "send"]);
    assert_eq!(
        app.status_message.as_deref(),
        Some(
            "Cannot send the notes: the agent in `email` is waiting for an answer; \
             answer it, then send again; the notes stay open"
        )
    );

    daemon.calls.lock().unwrap().clear();
    let failed = SendError::Hc("hc send exited 11: finished".to_string());
    let mut launcher = Launcher::in_herdr_app(&daemon, vec![Err(failed)]);
    crate::actions::hand_off_with(&mut app, &mut launcher).expect("no terminal error");
    assert_eq!(calls_and_launches(&daemon), ["note.export", "send"]);
    assert_eq!(
        app.status_message.as_deref(),
        Some("Cannot send the notes: hc send exited 11: finished; the notes stay open")
    );
}

/// A Herdr TUI pane routes too; a harness the routing does not take (or no
/// `hc`) falls back to a new agent where `open_in` puts it, as before.
#[test]
fn x_in_a_herdr_pane_routes_and_an_unroutable_agent_starts_anew() {
    let _data = mp_core::config::test_env::TestDataDir::new();
    let (mut app, daemon, _cwd) = handing_off(mp_core::config::AgentOpenIn::Herdr);
    let mut launcher = Launcher::new(&daemon, None);
    launcher.sends.push_back(Ok(Outcome::Sent));
    crate::actions::hand_off_with(&mut app, &mut launcher).expect("no terminal error");
    let log = daemon.calls.lock().unwrap().clone();
    let sent = &log.iter().find(|(m, _)| m == "send").expect("a send").1;
    assert_eq!(sent["place"], "a Herdr pane", "{sent}");
    assert_eq!(sent["space"], Value::Null, "{sent}");

    daemon.calls.lock().unwrap().clear();
    app.global_config.agent.open_in = mp_core::config::AgentOpenIn::Auto;
    let mut launcher = Launcher::in_herdr_app(&daemon, vec![Ok(Outcome::NotRoutable)]);
    crate::actions::hand_off_with(&mut app, &mut launcher).expect("no terminal error");
    assert_eq!(
        calls_and_launches(&daemon),
        ["note.export", "send", "launch", "note.handoff"]
    );
    assert_eq!(
        app.status_message.as_deref(),
        Some("Started the agent on 2 notes in the Herdr app")
    );
}

/// One open note is "1 note" in every line `x` leaves: each routed outcome,
/// a new agent where `open_in` puts it, and the clipboard.
#[test]
fn x_with_one_open_note_says_1_note() {
    let _data = mp_core::config::test_env::TestDataDir::new();
    let one = || vec![note("n1", "a@x", NoteState::Open)];
    let (mut app, daemon, _cwd) = handing_off_notes(mp_core::config::AgentOpenIn::Auto, one());
    for (outcome, said) in [
        (Outcome::Sent, "Sent 1 note to the agent"),
        (
            Outcome::Queued,
            "Queued 1 note for the agent after its turn",
        ),
        (Outcome::Started, "Started the agent on 1 note"),
        (
            Outcome::Steered,
            "Sent 1 note into the agent's current turn",
        ),
        (
            Outcome::NotRoutable,
            "Started the agent on 1 note in the Herdr app",
        ),
    ] {
        let mut launcher = Launcher::in_herdr_app(&daemon, vec![Ok(outcome)]);
        crate::actions::hand_off_with(&mut app, &mut launcher).expect("no terminal error");
        assert_eq!(app.status_message.as_deref(), Some(said), "{outcome:?}");
    }

    let (mut app, daemon, _cwd) = handing_off_notes(mp_core::config::AgentOpenIn::Tmux, one());
    crate::actions::hand_off_with(&mut app, &mut Launcher::new(&daemon, None))
        .expect("no terminal error");
    assert_eq!(
        app.status_message.as_deref(),
        Some("Started the agent on 1 note in a tmux pane")
    );

    app.global_config.agent.open_in = mp_core::config::AgentOpenIn::Clipboard;
    crate::actions::hand_off_with(&mut app, &mut Launcher::new(&daemon, None))
        .expect("no terminal error");
    assert_eq!(
        app.status_message.as_deref(),
        Some("Copied the prompt for 1 note; open_in = clipboard starts no agent")
    );
}

/// Send-now: Ctrl+S on the line typed over the list or in the notes list
/// saves the note, then queues the send `x` makes; a capital letter is only
/// text.
#[test]
fn send_now_saves_the_note_then_sends_the_open_notes() {
    let (mut app, daemon) = app(vec![received(1, "a@x")], vec![]);
    press(&mut app, 'n');
    typed(&mut app, "Summarize");
    app.handle_key(KeyEvent::new(
        KeyCode::Char('s'),
        crossterm::event::KeyModifiers::CONTROL,
    ));
    assert!(app.note_prompt.is_none());
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some((
            "note.set".to_string(),
            json!({"selector": "mp://work/inbox/a@x", "text": "Summarize"})
        ))
    );
    assert!(matches!(
        app.pending_actions.back(),
        Some(Action::HandOffNotes)
    ));

    app.pending_actions.clear();
    press(&mut app, 'N');
    press(&mut app, 'a');
    typed(&mut app, "ask Anna");
    app.handle_key(KeyEvent::new(
        KeyCode::Char('s'),
        crossterm::event::KeyModifiers::CONTROL,
    ));
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some((
            "note.set".to_string(),
            json!({"account": "work", "text": "ask Anna"})
        ))
    );
    assert!(matches!(
        app.pending_actions.back(),
        Some(Action::HandOffNotes)
    ));

    app.pending_actions.clear();
    press(&mut app, 'a');
    typed(&mut app, "only save");
    key(&mut app, KeyCode::Enter);
    assert!(
        !app.pending_actions
            .iter()
            .any(|a| matches!(a, Action::HandOffNotes)),
        "Enter saves without sending"
    );
}

/// `a` asks for a new email from the active account; `e` edits the cursor
/// note by its selector, its text pre-filled.
#[test]
fn the_notes_list_adds_a_new_email_note_and_edits_one() {
    let (mut app, daemon) = app(
        vec![received(1, "a@x")],
        vec![note("n1", "a@x", NoteState::Open)],
    );
    press(&mut app, 'N');
    press(&mut app, 'a');
    match &app.overlay {
        Overlay::Notes(overlay) => assert_eq!(
            overlay.prompt.as_ref().map(|p| &p.target),
            Some(&NoteTarget::NewEmail("work".to_string()))
        ),
        _ => panic!("the list closed"),
    }
    typed(&mut app, "ask Anna for the slides");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some((
            "note.set".to_string(),
            json!({"account": "work", "text": "ask Anna for the slides"})
        ))
    );
    press(&mut app, 'e');
    typed(&mut app, " now");
    key(&mut app, KeyCode::Enter);
    assert_eq!(
        calls(&daemon).last().cloned(),
        Some((
            "note.set".to_string(),
            json!({"selector": "mp://work/inbox/a@x", "text": "say yes now"})
        ))
    );
    assert!(
        matches!(app.overlay, Overlay::Notes(_)),
        "the list stays open"
    );
}

/// Enter on a note puts the list cursor on its mail and closes the list.
#[test]
fn enter_on_a_note_opens_its_mail() {
    let (mut app, _daemon) = app(
        vec![received(1, "a@x"), received(2, "b@x")],
        vec![note("n1", "b@x", NoteState::Open)],
    );
    press(&mut app, 'N');
    key(&mut app, KeyCode::Enter);
    assert!(matches!(app.overlay, Overlay::None));
    assert_eq!(app.list_index, 1);
    assert!(app.pending_select_selector.is_none());
}

/// The three new keys are in the help, under the words the website shows.
#[test]
fn the_keys_are_in_the_help() {
    let sections = crate::app::help_sections();
    let find = |title: &str, keys: &str| {
        sections
            .iter()
            .find(|(t, _)| *t == title)
            .and_then(|(_, rows)| rows.iter().find(|(k, _)| *k == keys))
            .map(|(_, d)| *d)
    };
    assert!(find("MESSAGE (list, headers, body)", "n").is_some());
    assert!(find("GLOBAL", "N").is_some());
    assert!(find("EMAIL LIST", "fN").is_some());
    assert_eq!(
        find("NOTES", "x"),
        Some("Send the open notes to the agent ([agent] open_in)")
    );
    assert_eq!(
        find("NOTES", "Ctrl+S"),
        Some("In the note prompt: save, then send the open notes to the agent")
    );
}

// ---------------------------------------------------------------------------
// The sidebar's agent notes (PERSO-429)
// ---------------------------------------------------------------------------

/// Two open, one handed off and three done notes of `work`, beside an open
/// note of `home` and an orphaned open note of `work`, neither of which the
/// sidebar of `work` counts.
fn tallied_notes() -> Vec<Note> {
    let mut home = note("h1", "h@x", NoteState::Open);
    home.account = "home".to_string();
    home.selector = Some("mp://home/inbox/h@x".to_string());
    let mut orphaned = note("o1", "o@x", NoteState::Open);
    orphaned.orphaned = true;
    vec![
        note("n1", "a@x", NoteState::Open),
        note("n2", "b@x", NoteState::Open),
        note("n3", "c@x", NoteState::HandedOff),
        note("n4", "d@x", NoteState::Done),
        note("n5", "e@x", NoteState::Done),
        note("n6", "f@x", NoteState::Done),
        home,
        orphaned,
    ]
}

fn counts(open: usize, handed_off: usize, done: usize) -> crate::app::NoteCounts {
    crate::app::NoteCounts {
        open,
        handed_off,
        done,
    }
}

/// A `note.changed` payload counts the active account's notes by state,
/// leaving out another account's note and an orphaned one.
#[test]
fn note_changed_counts_the_active_accounts_notes_by_state() {
    let (mut app, _daemon) = app(vec![], vec![]);
    assert_eq!(app.note_counts(), counts(0, 0, 0));
    app.apply_event(&changed(11, &tallied_notes()));
    assert_eq!(app.note_counts(), counts(2, 1, 3));
    // A later payload replaces the counts whole.
    app.apply_event(&changed(12, &[note("n4", "d@x", NoteState::Done)]));
    assert_eq!(app.note_counts(), counts(0, 0, 1));
}

/// The startup bootstrap counts what `note.list` answers, since the
/// snapshot carries no notes.
#[test]
fn the_startup_bootstrap_counts_the_notes_note_list_answers() {
    let (mut app, daemon) = app(vec![], tallied_notes());
    assert_eq!(app.note_counts(), counts(0, 0, 0));
    app.apply_startup_bootstrap(&Bootstrap {
        instance_id: INSTANCE.to_string(),
        revision: 10,
        ..Default::default()
    });
    assert_eq!(app.note_counts(), counts(2, 1, 3));
    assert_eq!(calls(&daemon), [("note.list".to_string(), json!({}))]);
}

/// An account switch shows the new account's counts, and switching back the
/// first account's again.
#[test]
fn an_account_switch_recounts_the_notes() {
    let (mut app, _daemon) = app(vec![], vec![]);
    app.accounts
        .push(crate::app::AccountState::for_tests("home"));
    app.apply_event(&changed(11, &tallied_notes()));
    assert_eq!(app.note_counts(), counts(2, 1, 3));
    app.switch_account(1);
    assert_eq!(app.account_config.name, "home");
    assert_eq!(app.note_counts(), counts(1, 0, 0));
    app.switch_account(0);
    assert_eq!(app.note_counts(), counts(2, 1, 3));
}
