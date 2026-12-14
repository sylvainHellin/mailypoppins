//! Notes on mail for the coding agent (PERSO-315): the `n` prompt, the `N`
//! list, the row glyph and the reading pane's band, all over the daemon's
//! `note.*` family.
//!
//! The daemon keeps every note and renders the batch prompt; this module asks
//! it and draws what it answers. A note is a line of free text, the
//! instruction the agent reads. A row's glyph rides on the listing (`note` on every
//! row), and `note.changed` carries the whole list, which patches the rows,
//! refreshes an open `N` list and drops the reading pane's band memo.

use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::json;

use mp_protocol::note::{
    Note, NoteCleared, NoteListing, NoteLookup, NoteState, METHOD_NOTE_CLEAR,
    METHOD_NOTE_CLEAR_DONE, METHOD_NOTE_GET, METHOD_NOTE_LIST, METHOD_NOTE_SET,
    METHOD_NOTE_SET_MANY,
};

use super::{App, EmailEntry, Focus, MailboxKind, Overlay, StatusLevel, View};

// ---------------------------------------------------------------------------
// The prompt
// ---------------------------------------------------------------------------

/// What a note prompt sets its note on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoteTarget {
    /// The cursor row or the `v`-selected rows, by the selectors the listing
    /// carried: one is `note.set`, several are `note.set_many`.
    Rows(Vec<String>),
    /// A note already set, by its id: an edit from the notes list, which is
    /// how a note asking for a new email is reached at all.
    Id(String),
    /// A new note asking for a new email from this account (`a` in the
    /// notes list).
    NewEmail(String),
}

/// What one key did to a note prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotePromptOutcome {
    /// The prompt is still open.
    Pending,
    /// Esc: nothing is written.
    Cancel,
    /// Write the note, then, with `send`, send the open notes to the agent
    /// as `x` does (PERSO-428).
    Save { text: String, send: bool },
    /// Remove the note the mail has: Enter on an empty line.
    Clear,
    /// A key the prompt refuses, with the sentence that says why; the prompt
    /// stays open.
    Refused(String),
}

/// The one-line note prompt over the list (`n`), or over the notes list
/// (`a`, `e`): a line of free text, the instruction the agent reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotePrompt {
    pub target: NoteTarget,
    /// The note the target already has, read with `note.get` (or taken from
    /// the notes list), `None` for unnoted mail and for a selection.
    pub existing: Option<Note>,
    /// The line being typed.
    pub text: String,
}

impl NotePrompt {
    /// A prompt on `target`. A note still open or handed off opens on its
    /// text, pre-filled for editing; a done note opens on an empty line, its
    /// result shown beside it, so what is typed is a new instruction.
    pub fn new(target: NoteTarget, existing: Option<Note>) -> Self {
        let text = match &existing {
            Some(note) if note.state != NoteState::Done => note.text.clone(),
            _ => String::new(),
        };
        NotePrompt {
            target,
            existing,
            text,
        }
    }

    /// One key: Enter saves the line, Ctrl+S saves it and sends the open
    /// notes, Esc cancels. Enter on an empty line clears the note the mail
    /// has and is refused when it has none; Backspace on an empty line does
    /// nothing, so holding it on a pre-filled line never deletes the note.
    pub fn key(&mut self, key: KeyEvent) -> NotePromptOutcome {
        if key.code == KeyCode::Esc {
            return NotePromptOutcome::Cancel;
        }
        // Ctrl+S saves and sends: the TUI asks the terminal for no keyboard
        // enhancement, so Ctrl+Enter would read as a plain Enter.
        let send_now = key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('s' | 'S'));
        if key.modifiers.contains(KeyModifiers::CONTROL) && !send_now {
            return NotePromptOutcome::Pending;
        }
        match key.code {
            _ if send_now || key.code == KeyCode::Enter => {
                let line = self.text.trim().to_string();
                match (line.is_empty(), self.existing.is_some(), send_now) {
                    (false, _, send) => NotePromptOutcome::Save { text: line, send },
                    (true, true, false) => NotePromptOutcome::Clear,
                    (true, true, true) => NotePromptOutcome::Refused(
                        "Type the instruction to send; an empty Enter clears the note".to_string(),
                    ),
                    (true, false, _) => NotePromptOutcome::Refused(
                        "Type the instruction, or Esc to cancel".to_string(),
                    ),
                }
            }
            KeyCode::Backspace => {
                self.text.pop();
                NotePromptOutcome::Pending
            }
            KeyCode::Char(c) => {
                self.text.push(c);
                NotePromptOutcome::Pending
            }
            _ => NotePromptOutcome::Pending,
        }
    }

    /// What the line shows after the text: a done note's result, then the
    /// keys that end the line, and on noted mail that an empty Enter clears.
    pub fn hint(&self) -> String {
        self.hint_within(usize::MAX)
    }

    /// [`Self::hint`] in at most `room` cells: the keys first, then the
    /// empty-Enter clear, then the done note's result, cut to what is left
    /// (a list pane beside the reader, which shows the result in its band,
    /// is too narrow for all three); empty when even the keys do not fit.
    pub fn hint_within(&self, room: usize) -> String {
        const KEYS: &str = "Enter save  Ctrl+S save and send";
        const CLEARS: &str = "empty Enter clears";
        const GAP: usize = 2;
        let width = |s: &str| s.chars().count();
        if width(KEYS) > room {
            return String::new();
        }
        let mut left = room - width(KEYS);
        let clears = self.existing.is_some() && width(CLEARS) + GAP <= left;
        if clears {
            left -= width(CLEARS) + GAP;
        }
        let result = self
            .existing
            .as_ref()
            .filter(|n| n.state == NoteState::Done)
            .map(|note| format!("done: {}", note.result.as_deref().unwrap_or("(no result)")))
            .and_then(|result| {
                // A result cut below a dozen cells says nothing.
                let fits = left.saturating_sub(GAP);
                if width(&result) <= fits {
                    Some(result)
                } else if fits >= 12 {
                    let cut: String = result.chars().take(fits - 1).collect();
                    Some(format!("{cut}\u{2026}"))
                } else {
                    None
                }
            });
        let mut parts: Vec<String> = Vec::new();
        parts.extend(result);
        parts.push(KEYS.to_string());
        if clears {
            parts.push(CLEARS.to_string());
        }
        parts.join("  ")
    }
}

// ---------------------------------------------------------------------------
// The notes list overlay
// ---------------------------------------------------------------------------

/// The notes of every account (`N`), as `note.list` last answered or the
/// last `note.changed` carried, newest first, with the cursor and the prompt
/// `a` and `e` open over it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotesOverlay {
    pub notes: Vec<Note>,
    pub selected: usize,
    pub prompt: Option<NotePrompt>,
}

impl NotesOverlay {
    /// Take a new list, keeping the cursor on its note when it is still
    /// there, else in range.
    pub fn apply(&mut self, notes: Vec<Note>) {
        let kept = self
            .selected_note()
            .and_then(|old| notes.iter().position(|note| note.id == old.id));
        self.notes = notes;
        self.selected = kept.unwrap_or(self.selected.min(self.notes.len().saturating_sub(1)));
    }

    /// The note under the cursor, `None` on an empty list.
    pub fn selected_note(&self) -> Option<&Note> {
        self.notes.get(self.selected)
    }

    /// How many notes are open, the ones `x` sends to the agent.
    pub fn open_count(&self) -> usize {
        self.notes
            .iter()
            .filter(|note| note.state == NoteState::Open)
            .count()
    }
}

// ---------------------------------------------------------------------------
// The sidebar's counts
// ---------------------------------------------------------------------------

/// How many of an account's notes stand in each state, the sidebar's agent
/// notes (PERSO-429). An orphaned note is left out: what it was on is gone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoteCounts {
    pub open: usize,
    pub handed_off: usize,
    pub done: usize,
}

impl NoteCounts {
    /// No note in any state, which hides the section.
    pub fn is_empty(&self) -> bool {
        self.open + self.handed_off + self.done == 0
    }
}

/// Every account's [`NoteCounts`] among `notes`, by account name.
fn tally(notes: &[Note]) -> HashMap<String, NoteCounts> {
    let mut tally: HashMap<String, NoteCounts> = HashMap::new();
    for note in notes.iter().filter(|note| !note.orphaned) {
        let counts = tally.entry(note.account.clone()).or_default();
        match note.state {
            NoteState::Open => counts.open += 1,
            NoteState::HandedOff => counts.handed_off += 1,
            NoteState::Done => counts.done += 1,
        }
    }
    tally
}

/// The words a note's instruction reads as: its text, or a placeholder for
/// a note set while notes had presets (PERSO-443) with no text of its own.
pub fn note_instruction(note: &Note) -> String {
    match note.text.trim() {
        "" => "(no instruction)".to_string(),
        text => text.to_string(),
    }
}

// ---------------------------------------------------------------------------
// The reading pane's band
// ---------------------------------------------------------------------------

/// The note the reading pane shows above the body (PERSO-315), memoised by
/// the cursor row's selector and the notes epoch, so a frame on an unchanged
/// cursor costs nothing and a `note.changed` reads it again.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewNote {
    key: Option<(String, u64)>,
    /// The note on the cursor row, `None` when it has none.
    pub note: Option<Note>,
    /// The key a preview read on its way asked the note for, with
    /// `message.get`'s `note: true` (D4): the band waits for that answer
    /// rather than sending a `note.get` of its own.
    asked: Option<(String, u64)>,
}

impl PreviewNote {
    /// Mark `key` as asked by a preview read on its way, so the band waits
    /// for that read rather than sending a `note.get`.
    pub(crate) fn ask(&mut self, key: Option<(String, u64)>) {
        if key.is_some() {
            self.asked = key;
        }
    }
}

// ---------------------------------------------------------------------------
// The rows
// ---------------------------------------------------------------------------

/// The state of the note on `entry`, a row of `account`, among `notes`: a
/// draft by its id, a message by the Message-ID its selector's key is, in
/// any mailbox, as the daemon holds a note.
pub fn note_state_of(entry: &EmailEntry, account: &str, notes: &[Note]) -> Option<NoteState> {
    let mine = notes.iter().filter(|note| note.account == account);
    if let Some(id) = entry.draft_id.as_deref() {
        return mine
            .filter(|note| note.draft_id.as_deref() == Some(id))
            .map(|note| note.state)
            .next();
    }
    let key = mp_core::selector::parse(entry.selector.as_deref()?)
        .ok()?
        .key;
    mine.filter(|note| {
        note.message_id
            .as_deref()
            .is_some_and(|id| mp_core::selector::message_key(id) == key)
    })
    .map(|note| note.state)
    .next()
}

impl App {
    // -----------------------------------------------------------------
    // Daemon reads
    // -----------------------------------------------------------------

    /// The daemon's `note.get` on one selector.
    pub(crate) fn note_on(&self, selector: &str) -> Result<Option<Note>, String> {
        let answer = self.daemon_call(METHOD_NOTE_GET, json!({ "selector": selector }))?;
        serde_json::from_value::<NoteLookup>(answer)
            .map(|answer| answer.note)
            .map_err(|e| format!("reading note.get: {e}"))
    }

    /// The daemon's `note.list`, every note of every account.
    pub(crate) fn note_listing(&self) -> Result<Vec<Note>, String> {
        let answer = self.daemon_call(METHOD_NOTE_LIST, json!({}))?;
        serde_json::from_value::<NoteListing>(answer)
            .map(|answer| answer.notes)
            .map_err(|e| format!("reading note.list: {e}"))
    }

    // -----------------------------------------------------------------
    // The sidebar's counts
    // -----------------------------------------------------------------

    /// The active account's notes counted by state (PERSO-429).
    pub fn note_counts(&self) -> NoteCounts {
        self.note_tally
            .get(&self.account_config.name)
            .copied()
            .unwrap_or_default()
    }

    /// Count the notes `note.list` answers, as the startup bootstrap does.
    /// A daemon that cannot answer leaves the counts as they were: the next
    /// `note.changed` carries the whole list again.
    pub(crate) fn load_note_counts(&mut self) {
        match self.note_listing() {
            Ok(notes) => self.note_tally = tally(&notes),
            Err(e) => log::warn!("[notes] counting the notes: {e}"),
        }
    }

    // -----------------------------------------------------------------
    // note.changed
    // -----------------------------------------------------------------

    /// A `note.changed` from any client, or the agent's `mp notes done`:
    /// the whole list. An open notes list takes it, the reading pane reads
    /// its band again, and the rows' glyphs follow.
    ///
    /// A flat list and the Drafts list are patched in place from the list.
    /// A conversation list is re-streamed, since a header carries the most
    /// pressing note among members it does not list. The lists cached for
    /// other mailboxes and parked accounts are dropped, read again on their
    /// next show; the answer says whether the open list moved.
    pub fn apply_notes(&mut self, notes: Vec<Note>) -> bool {
        self.notes_epoch = self.notes_epoch.wrapping_add(1);
        self.note_tally = tally(&notes);
        if let Overlay::Notes(overlay) = &mut self.overlay {
            overlay.apply(notes.clone());
        }
        let active = self.active_account;
        for index in 0..self.accounts.len() {
            if index != active {
                self.invalidate_all_caches_on(index);
            }
        }
        for idx in 0..self.email_cache.len() {
            if idx != self.active_mailbox {
                self.invalidate_cache_idx(idx);
            }
        }
        if self.conversation_mode() {
            self.request_restream();
            return true;
        }
        let account = self.account_config.name.clone();
        let moved = self.emails.iter().any(|entry| {
            entry.key().is_some() && entry.note != note_state_of(entry, &account, &notes)
        });
        if moved {
            self.with_emails_mut(|entries| {
                for entry in entries.iter_mut().filter(|entry| entry.key().is_some()) {
                    entry.note = note_state_of(entry, &account, &notes);
                }
            });
            if self.noted_only {
                let anchor = self.cursor_anchor();
                let fallback = self.list_index;
                self.rebuild_visible();
                self.restore_cursor(anchor, fallback);
            }
        }
        moved
    }

    /// Refresh the reading pane's band memo for the cursor row: one
    /// `note.get` when the row has a note and the
    /// memo answers for another row or an older list, nothing otherwise.
    ///
    /// A preview read that asked for the note (see
    /// [`Self::preview_note_to_ask`]) answers it instead, so the band waits
    /// for that read; an answer without the note, an older daemon's or a
    /// refused read, leaves the memo stale and this sends the `note.get`.
    pub fn refresh_preview_note(&mut self) {
        let key = self.wanted_note_key();
        if key == self.preview_note.key {
            return;
        }
        if key.is_some() && key == self.preview_note.asked {
            return;
        }
        let note = match &key {
            Some((selector, _)) => self.note_on(selector).unwrap_or_else(|e| {
                log::warn!("[notes] reading the note on {selector}: {e}");
                None
            }),
            None => None,
        };
        self.preview_note = PreviewNote {
            key,
            note,
            asked: None,
        };
    }

    /// The band memo's key for the cursor row: its selector and the notes
    /// epoch when the row has a note, `None` otherwise.
    fn wanted_note_key(&self) -> Option<(String, u64)> {
        self.selected_email()
            .filter(|entry| entry.note.is_some())
            .and_then(|entry| entry.selector.clone())
            .map(|selector| (selector, self.notes_epoch))
    }

    /// The key a preview read about to be sent should ask the note for,
    /// with `message.get`'s `note: true`: the cursor row's when it has a
    /// note the memo does not hold (D4). The read marks it with
    /// [`PreviewNote::ask`] once sent, and the band waits for its answer.
    pub(crate) fn preview_note_to_ask(&self) -> Option<(String, u64)> {
        self.wanted_note_key()
            .filter(|key| self.preview_note.key.as_ref() != Some(key))
    }

    /// Land the note a preview read asked for under `asked`: the band for
    /// the cursor row when the answer carries it and the row is still the
    /// one asked about. An answer without the note stops the wait, so the
    /// next frame's [`Self::refresh_preview_note`] asks `note.get`.
    pub(crate) fn land_preview_note(
        &mut self,
        asked: Option<(String, u64)>,
        preview: Option<&mp_client::queries::MessagePreview>,
    ) {
        let Some(asked) = asked else { return };
        if self.preview_note.asked.as_ref() == Some(&asked) {
            self.preview_note.asked = None;
        }
        if self.wanted_note_key().as_ref() != Some(&asked) {
            return;
        }
        let Some(note) = preview.and_then(|preview| preview.note.clone()) else {
            return;
        };
        self.preview_note = PreviewNote {
            key: Some(asked),
            note,
            asked: None,
        };
    }

    /// Park `note` as the reading pane's band for the cursor row, as
    /// [`Self::refresh_preview_note`] would have left it: the frozen
    /// fixtures have no daemon to ask.
    #[cfg(any(test, feature = "test-support"))]
    pub fn prime_preview_note(&mut self, note: Note) {
        let key = self
            .selected_email()
            .and_then(|entry| entry.selector.clone())
            .map(|selector| (selector, self.notes_epoch));
        self.preview_note = PreviewNote {
            key,
            note: Some(note),
            asked: None,
        };
    }

    // -----------------------------------------------------------------
    // n: the prompt over the list
    // -----------------------------------------------------------------

    /// The selectors `n` sets a note on: the selected rows when there is a
    /// selection, a conversation header standing for its members by the
    /// selector of its latest, else the cursor row.
    fn note_selectors(&self) -> Vec<String> {
        if self.selection.is_empty() {
            return self
                .selected_email()
                .and_then(|entry| entry.selector.clone())
                .into_iter()
                .collect();
        }
        let mut selectors: Vec<String> = Vec::new();
        for entry in self.emails.iter() {
            let picked = self.is_selected(entry)
                || entry.header().is_some_and(|header| {
                    header
                        .member_ids
                        .iter()
                        .any(|m| self.selection.contains(&super::EntryKey::Msg(*m)))
                });
            if let Some(selector) = entry.selector.clone().filter(|_| picked) {
                if !selectors.contains(&selector) {
                    selectors.push(selector);
                }
            }
        }
        selectors
    }

    /// `n`: the note prompt on the cursor row or the selection. One noted
    /// target, the cursor row or a selection of one, is read with
    /// `note.get` so the prompt can edit or clear what it has.
    pub(crate) fn open_note_prompt(&mut self) {
        if self.view != View::Mail {
            return;
        }
        let selectors = self.note_selectors();
        if selectors.is_empty() {
            self.set_status_level(
                "This row has no selector to set a note on".to_string(),
                StatusLevel::Warning,
            );
            return;
        }
        let noted = |selector: &str| {
            self.emails
                .iter()
                .any(|entry| entry.selector.as_deref() == Some(selector) && entry.note.is_some())
        };
        let existing = match selectors.as_slice() {
            [one] if noted(one) => match self.note_on(one) {
                Ok(note) => note,
                Err(e) => {
                    self.set_status_level(format!("Cannot read the note: {e}"), StatusLevel::Error);
                    return;
                }
            },
            _ => None,
        };
        self.note_prompt = Some(NotePrompt::new(NoteTarget::Rows(selectors), existing));
    }

    /// A key while the list's note prompt is open.
    pub(crate) fn handle_note_prompt_key(&mut self, key: KeyEvent) {
        let Some(prompt) = self.note_prompt.as_mut() else {
            return;
        };
        let outcome = prompt.key(key);
        let prompt = prompt.clone();
        if !matches!(
            outcome,
            NotePromptOutcome::Pending | NotePromptOutcome::Refused(_)
        ) {
            self.note_prompt = None;
        }
        self.land_prompt(outcome, &prompt);
    }

    /// What a prompt's key asked for, once the prompt that is over is
    /// closed: the write, the clear, or the sentence of a refusal.
    fn land_prompt(&mut self, outcome: NotePromptOutcome, prompt: &NotePrompt) {
        match outcome {
            NotePromptOutcome::Pending | NotePromptOutcome::Cancel => {}
            NotePromptOutcome::Refused(why) => self.set_status_level(why, StatusLevel::Warning),
            NotePromptOutcome::Save { text, send } => {
                if self.save_note(&prompt.target, &text) && send {
                    self.push_action(super::Action::HandOffNotes);
                }
            }
            NotePromptOutcome::Clear => {
                if let Some(note) = &prompt.existing {
                    self.clear_note(note);
                }
            }
        }
    }

    /// Write a note: `note.set` on one selector, an id or a new email,
    /// `note.set_many` on several selectors. The rows follow with the
    /// `note.changed` the write publishes; the status line says what was
    /// written, or why not. True once the daemon took the note.
    pub(crate) fn save_note(&mut self, target: &NoteTarget, text: &str) -> bool {
        let mut params = json!({ "text": text });
        let (method, what) = match target {
            NoteTarget::Rows(selectors) if selectors.len() == 1 => {
                params["selector"] = json!(selectors[0]);
                (METHOD_NOTE_SET, "Note set".to_string())
            }
            NoteTarget::Rows(selectors) => {
                params["selectors"] = json!(selectors);
                (
                    METHOD_NOTE_SET_MANY,
                    format!("Note set on {} messages", selectors.len()),
                )
            }
            NoteTarget::Id(id) => {
                params["id"] = json!(id);
                (METHOD_NOTE_SET, "Note saved".to_string())
            }
            NoteTarget::NewEmail(account) => {
                params["account"] = json!(account);
                (
                    METHOD_NOTE_SET,
                    format!("Note for a new email from {account}"),
                )
            }
        };
        match self.daemon_call(method, params) {
            Ok(_) => {
                self.set_status_level(what, StatusLevel::Success);
                true
            }
            Err(e) => {
                self.set_status_level(format!("Cannot set the note: {e}"), StatusLevel::Error);
                false
            }
        }
    }

    /// `note.clear` on one note, by its id.
    pub(crate) fn clear_note(&mut self, note: &Note) {
        let cleared = self
            .daemon_call(METHOD_NOTE_CLEAR, json!({ "id": note.id }))
            .and_then(|answer| {
                serde_json::from_value::<NoteCleared>(answer)
                    .map_err(|e| format!("reading note.clear: {e}"))
            });
        match cleared {
            Ok(_) => self.set_status("Note cleared".to_string()),
            Err(e) => {
                self.set_status_level(format!("Cannot clear the note: {e}"), StatusLevel::Error)
            }
        }
    }

    // -----------------------------------------------------------------
    // N: the notes list
    // -----------------------------------------------------------------

    /// `N`: every note of every account, read from the daemon.
    pub(crate) fn open_notes(&mut self) {
        match self.note_listing() {
            Ok(notes) => {
                let mut overlay = NotesOverlay::default();
                overlay.apply(notes);
                self.overlay = Overlay::Notes(Box::new(overlay));
            }
            Err(e) => {
                self.set_status_level(format!("Cannot list the notes: {e}"), StatusLevel::Error)
            }
        }
    }

    /// A key in the notes list: `j`/`k` move, Enter opens the mail, `a`
    /// adds a note for a new email, `e` edits, `d` drops, `D` clears every
    /// done note, `y` copies the batch prompt, `x` sends the open notes to
    /// the agent, Esc or `q` closes. While `a` or `e` has its prompt open,
    /// every key is the prompt's.
    pub(crate) fn handle_notes_key(&mut self, key: KeyEvent) {
        let Overlay::Notes(overlay) = &mut self.overlay else {
            return;
        };
        if let Some(prompt) = overlay.prompt.as_mut() {
            let outcome = prompt.key(key);
            let prompt = prompt.clone();
            if !matches!(
                outcome,
                NotePromptOutcome::Pending | NotePromptOutcome::Refused(_)
            ) {
                overlay.prompt = None;
            }
            self.land_prompt(outcome, &prompt);
            return;
        }
        let selected = overlay.selected_note().cloned();
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                if overlay.selected + 1 < overlay.notes.len() {
                    overlay.selected += 1;
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                overlay.selected = overlay.selected.saturating_sub(1);
            }
            KeyCode::Enter => match selected {
                Some(note) if note.selector.is_none() => self.edit_listed_note(note),
                Some(note) => self.open_noted_mail(&note),
                None => {}
            },
            KeyCode::Char('a') => {
                let account = self.account_config.name.clone();
                self.open_listed_prompt(NoteTarget::NewEmail(account), None);
            }
            KeyCode::Char('e') => {
                if let Some(note) = selected {
                    self.edit_listed_note(note);
                }
            }
            KeyCode::Char('d') => match selected {
                Some(note) => self.clear_note(&note),
                None => self.set_status("No note to drop".to_string()),
            },
            KeyCode::Char('D') => self.clear_done_notes(),
            KeyCode::Char('y') => self.push_action(super::Action::CopyNotesExport),
            KeyCode::Char('x') => self.push_action(super::Action::HandOffNotes),
            KeyCode::Esc | KeyCode::Char('q') => self.close_overlay(),
            _ => {}
        }
    }

    /// `e` (and Enter on a note for a new email): the prompt on the note,
    /// pre-filled. A note on mail is addressed by its selector; a note for a
    /// new email has only its id.
    fn edit_listed_note(&mut self, note: Note) {
        let target = match &note.selector {
            Some(selector) => NoteTarget::Rows(vec![selector.clone()]),
            None => NoteTarget::Id(note.id.clone()),
        };
        self.open_listed_prompt(target, Some(note));
    }

    /// Open the prompt over the notes list.
    fn open_listed_prompt(&mut self, target: NoteTarget, existing: Option<Note>) {
        if let Overlay::Notes(overlay) = &mut self.overlay {
            overlay.prompt = Some(NotePrompt::new(target, existing));
        }
    }

    /// `D`: `note.clear_done`.
    fn clear_done_notes(&mut self) {
        let cleared = self
            .daemon_call(METHOD_NOTE_CLEAR_DONE, json!({}))
            .and_then(|answer| {
                serde_json::from_value::<NoteCleared>(answer)
                    .map_err(|e| format!("reading note.clear_done: {e}"))
            });
        match cleared {
            Ok(cleared) => self.set_status(format!("Cleared {} done notes", cleared.removed)),
            Err(e) => self.set_status_level(
                format!("Cannot clear the done notes: {e}"),
                StatusLevel::Error,
            ),
        }
    }

    /// Enter on a note: its mail in the list, in its account and the mailbox
    /// its selector names, the cursor placed once the list holds it.
    fn open_noted_mail(&mut self, note: &Note) {
        let Some(selector) = note.selector.clone() else {
            return;
        };
        if note.orphaned {
            self.set_status_level(
                "That note's mail is gone; d drops the note".to_string(),
                StatusLevel::Warning,
            );
            return;
        }
        let Some(mailbox) = mp_core::selector::parse(&selector)
            .ok()
            .and_then(|parts| parts.mailbox)
        else {
            self.set_status(format!("{selector} names no mailbox"));
            return;
        };
        let Some(account) = self
            .accounts
            .iter()
            .position(|acct| acct.account_config.name == note.account)
        else {
            self.set_status(format!("{} is not a configured account", note.account));
            return;
        };
        self.close_overlay();
        self.switch_view(View::Mail);
        self.switch_account(account);
        let idx = if mailbox == mp_core::selector::DRAFTS_MAILBOX {
            self.find_mailbox_by_kind(MailboxKind::Drafts)
        } else {
            self.mailboxes
                .iter()
                .position(|mb| super::mailbox_key(mb) == mailbox)
        };
        let Some(idx) = idx else {
            self.set_status(format!("{mailbox} is not in the sidebar"));
            return;
        };
        self.pending_select_selector = Some(selector);
        self.focus = Focus::List;
        if idx == self.active_mailbox {
            self.consume_pending_select();
        } else {
            self.sidebar_index = idx;
            self.switch_mailbox(idx);
        }
    }

    /// Whether `entry` is the row `selector` names: the same string, or the
    /// same account and key, which is the message in another copy.
    pub(crate) fn row_is_selector(entry: &EmailEntry, selector: &str) -> bool {
        let Some(own) = entry.selector.as_deref() else {
            return false;
        };
        if own == selector {
            return true;
        }
        match (
            mp_core::selector::parse(own),
            mp_core::selector::parse(selector),
        ) {
            (Ok(own), Ok(wanted)) => own.account == wanted.account && own.key == wanted.key,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn prompt(existing: Option<Note>) -> NotePrompt {
        NotePrompt::new(
            NoteTarget::Rows(vec!["mp://work/INBOX/a@x".to_string()]),
            existing,
        )
    }

    fn note(state: NoteState) -> Note {
        Note {
            id: "n1abcdef".to_string(),
            selector: Some("mp://work/INBOX/a@x".to_string()),
            account: "work".to_string(),
            message_id: Some("a@x".to_string()),
            draft_id: None,
            text: "say yes".to_string(),
            state,
            result: (state == NoteState::Done).then(|| "Drafted".to_string()),
            created: String::new(),
            updated: String::new(),
            from: String::new(),
            to: String::new(),
            subject: String::new(),
            orphaned: false,
        }
    }

    /// A new note opens on an empty line; typed words save on Enter, the
    /// line trimmed.
    #[test]
    fn a_new_note_saves_its_text_on_enter() {
        let mut p = prompt(None);
        assert_eq!(p.text, "");
        for c in "say yes ".chars() {
            assert_eq!(p.key(key(KeyCode::Char(c))), NotePromptOutcome::Pending);
        }
        assert_eq!(
            p.key(key(KeyCode::Enter)),
            NotePromptOutcome::Save {
                text: "say yes".to_string(),
                send: false
            }
        );
    }

    /// Enter on an empty line of unnoted mail is refused with a sentence;
    /// Esc cancels.
    #[test]
    fn an_empty_enter_on_unnoted_mail_is_refused() {
        let mut p = prompt(None);
        assert!(matches!(
            p.key(key(KeyCode::Enter)),
            NotePromptOutcome::Refused(why) if !why.is_empty()
        ));
        assert_eq!(p.key(key(KeyCode::Esc)), NotePromptOutcome::Cancel);
    }

    /// An open note opens on its text for editing; emptied, an Enter clears
    /// it, and Backspace on the empty line does nothing.
    #[test]
    fn an_open_note_is_pre_filled_and_an_empty_enter_clears_it() {
        let mut p = prompt(Some(note(NoteState::Open)));
        assert_eq!(p.text, "say yes");
        for _ in 0.."say yes".len() + 3 {
            assert_eq!(p.key(key(KeyCode::Backspace)), NotePromptOutcome::Pending);
        }
        assert_eq!(p.text, "");
        assert_eq!(p.key(key(KeyCode::Enter)), NotePromptOutcome::Clear);
    }

    /// A done note opens on an empty line with its result in the hint, so
    /// what is typed is a new instruction.
    #[test]
    fn a_done_note_shows_its_result_and_takes_a_new_instruction() {
        let mut p = prompt(Some(note(NoteState::Done)));
        assert_eq!(p.text, "");
        assert!(
            p.hint().starts_with("done: Drafted  Enter save"),
            "{}",
            p.hint()
        );
        assert!(p.hint().contains("empty Enter clears"), "{}", p.hint());
        p.key(key(KeyCode::Char('x')));
        assert_eq!(
            p.key(key(KeyCode::Enter)),
            NotePromptOutcome::Save {
                text: "x".to_string(),
                send: false
            }
        );
    }

    /// The hint names Enter and Ctrl+S, and the empty-Enter clear only on
    /// noted mail.
    #[test]
    fn the_hint_names_the_keys() {
        assert_eq!(prompt(None).hint(), "Enter save  Ctrl+S save and send");
        assert_eq!(
            prompt(Some(note(NoteState::Open))).hint(),
            "Enter save  Ctrl+S save and send  empty Enter clears"
        );
    }

    /// In a narrow line the keys come first, then the clear, then the
    /// result, cut; below the keys' width nothing shows.
    #[test]
    fn a_narrow_hint_keeps_the_keys_first() {
        let done = prompt(Some(note(NoteState::Done)));
        assert_eq!(done.hint_within(40), "Enter save  Ctrl+S save and send");
        assert_eq!(
            done.hint_within(52),
            "Enter save  Ctrl+S save and send  empty Enter clears"
        );
        assert_eq!(
            done.hint_within(66),
            "done: Draft\u{2026}  Enter save  Ctrl+S save and send  empty Enter clears"
        );
        assert_eq!(done.hint_within(20), "");
    }

    fn ctrl_s() -> KeyEvent {
        KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL)
    }

    /// Ctrl+S saves the line and asks for the send; an empty line is
    /// refused, never sent as a clear; other control keys do nothing.
    #[test]
    fn ctrl_s_saves_the_line_and_sends() {
        let mut p = prompt(None);
        assert!(matches!(p.key(ctrl_s()), NotePromptOutcome::Refused(_)));
        let mut p = prompt(Some(note(NoteState::Open)));
        p.text.clear();
        assert!(matches!(p.key(ctrl_s()), NotePromptOutcome::Refused(_)));
        p.key(key(KeyCode::Char('x')));
        assert_eq!(
            p.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
            NotePromptOutcome::Pending
        );
        assert_eq!(
            p.key(ctrl_s()),
            NotePromptOutcome::Save {
                text: "x".to_string(),
                send: true
            }
        );
    }

    /// A row's state is its note's: a draft by id, a message by the key of
    /// its selector in any mailbox, only in its own account.
    #[test]
    fn a_rows_note_is_found_by_its_draft_id_or_its_message_key() {
        let mut open = note(NoteState::Open);
        open.message_id = Some("<a@x>".to_string());
        let mut draft = note(NoteState::HandedOff);
        draft.message_id = None;
        draft.draft_id = Some("d1".to_string());
        let notes = vec![open, draft];
        let mut row = EmailEntry {
            selector: Some("mp://work/Archive/a@x/7".to_string()),
            ..crate::app::entry_from_skip(mp_protocol::draft::DraftSkip {
                path: "x.md".to_string(),
                error: String::new(),
            })
        };
        assert_eq!(note_state_of(&row, "work", &notes), Some(NoteState::Open));
        assert_eq!(note_state_of(&row, "home", &notes), None);
        row.draft_id = Some("d1".to_string());
        assert_eq!(
            note_state_of(&row, "work", &notes),
            Some(NoteState::HandedOff)
        );
    }
}
