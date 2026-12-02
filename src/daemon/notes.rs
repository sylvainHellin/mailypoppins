//! The notes on mail (PERSO-315): one file the daemon keeps for every
//! account, and the batch prompt it renders from them.
//!
//! # The file
//!
//! A note is a short instruction the user attached to a received message, to
//! a draft, or to nothing, which asks for a new email; `mp_protocol::note`
//! is its wire shape. Every note lives in `<data_dir>/notes.json` ([`path`]):
//! the user typed it, so it may not live only in a store the daemon drops and
//! rebuilds, and `config.toml` is the user's file, which the daemon never
//! writes. The file is replaced atomically, private to the user, the way the
//! blocked senders are ([`super::senders`]), and a file that does not parse
//! is an error rather than an empty list, so a broken file is never
//! overwritten with one.
//!
//! A note on mail is held by what it is on ([`NoteKey`]): a received message
//! by its account and Message-ID, whatever mailbox holds it, so a note follows
//! its message into the archive and every copy carries it; a draft by its
//! id, the two namespaces kept apart. The mailbox the note was set in is kept
//! beside the key as a hint for the selector an answer prints, never as part
//! of the key. At most one note is on a key: setting another replaces its
//! preset and text and opens it again. When a draft is sent, its note moves
//! onto the Message-ID it went out with ([`follow_sent_draft`]).
//!
//! A note keeps a snapshot of the `From`, the `To` and the subject taken when
//! it was set, so the list and the batch prompt render with no store read and
//! outlive a rebuilt store. A note whose mail is gone stays where it is; the
//! answers mark it orphaned, and only a clear removes it.
//!
//! # Order
//!
//! The file holds the notes in the order they were first set, so newest
//! first is the file read backwards; a note set again keeps its place.
//!
//! # Two machines
//!
//! The file is each machine's copy of an account's notes, which the two
//! machines exchange through a folder on the account's server (PERSO-373).
//! A cleared note leaves a tombstone in the file ([`Tombstone`]), kept for
//! [`TOMBSTONE_DAYS`] and until the folder held it, so the other machine's
//! copy does not bring it back; a note the folder held once and no longer
//! holds was cleared there and is dropped here.
//! [`sync_account`] merges the folder's versions note by note, by id: the
//! later change wins ([`Stamp`]), a note new to the file goes where its
//! `created` puts it, and of two notes the machines each set on one message
//! the later stays. [`versions`] answers what the folder is brought up to.
//!
//! Every read-modify-write holds one lock ([`LOCK`]), so two clients setting
//! notes at once never drop one of them. A writer hands its caller's
//! `publish` the list it wrote while it still holds the lock, so the lists
//! the callers publish as `note.changed` leave in the order the file changed
//! and the last one a client hears is the file as it is.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Context;
use log::warn;
use serde::{Deserialize, Serialize};

use mp_protocol::note::{Note, NotePreset, NoteState};

use crate::selector::{MessageRowRef, Selector};

/// The file name of the notes under the data directory.
pub const NOTES_FILE: &str = "notes.json";

/// Serialises every read-modify-write of the file in the process.
static LOCK: Mutex<()> = Mutex::new(());

fn locked() -> std::sync::MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `<data_dir>/notes.json`.
pub fn path() -> PathBuf {
    crate::config::mailypoppins_data_dir().join(NOTES_FILE)
}

/// Why a notes call did not go through.
#[derive(Debug)]
pub enum NotesError {
    /// The caller named something that is not there; one sentence it shows.
    Refused(String),
    /// The file could not be read or written.
    File(anyhow::Error),
}

impl From<anyhow::Error> for NotesError {
    fn from(error: anyhow::Error) -> Self {
        NotesError::File(error)
    }
}

type Result<T> = std::result::Result<T, NotesError>;

/// The file as it lies on disk.
#[derive(Debug, Default, Serialize, Deserialize)]
struct NotesFile {
    #[serde(default)]
    notes: Vec<Stored>,
    /// The notes cleared in the last [`TOMBSTONE_DAYS`], so a merge with the
    /// other machine's copy does not bring them back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cleared: Vec<Tombstone>,
    /// The stamp of the newest version of each note and tombstone the
    /// account's notes folder has held, by id: a note or tombstone the
    /// folder held and no longer holds went on the other machine unless the
    /// file holds a later version the folder never had, and a tombstone is
    /// pruned only once the folder held it ([`sync_account`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    seen: BTreeMap<String, Stamp>,
    /// The identity of the folder each account's stamps in `seen` came
    /// from ([`Folder::identity`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    folders: BTreeMap<String, String>,
    /// The note messages a Graph append created and left in Drafts, by the
    /// version's `Message-ID` ([`LeftInDrafts`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    left_in_drafts: BTreeMap<String, LeftInDrafts>,
}

/// A note's message a Graph append created in Drafts and could neither move
/// into the notes folder nor remove again: its Graph id and the `changeKey`
/// it had then, which any change made to it in Drafts since moves, so the
/// next append moves it only while it is the message mp created
/// ([`crate::notes_sync::folder::GraphNotesFolder`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftInDrafts {
    pub id: String,
    pub change_key: String,
}

impl NotesFile {
    /// The version the file holds of the note `id`.
    fn version(&self, id: &str) -> Option<Version> {
        self.notes
            .iter()
            .find(|note| note.id == id)
            .map(|note| Version::Note(Box::new(note.clone())))
            .or_else(|| {
                self.cleared
                    .iter()
                    .find(|tomb| tomb.id == id)
                    .cloned()
                    .map(Version::Cleared)
            })
    }

    /// Whether a note or a tombstone has the id.
    fn holds(&self, id: &str) -> bool {
        self.notes.iter().any(|note| note.id == id) || self.cleared.iter().any(|t| t.id == id)
    }

    /// Put `version` in place of what the file holds of its note: a note
    /// replaced keeps its place, a note new to the file goes where its
    /// `created` puts it among the others.
    fn put(&mut self, version: Version) {
        match version {
            Version::Note(note) => {
                self.cleared.retain(|tomb| tomb.id != note.id);
                if let Some(held) = self.notes.iter_mut().find(|held| held.id == note.id) {
                    *held = *note;
                } else {
                    let at = instant(&note.created);
                    let index = self
                        .notes
                        .iter()
                        .position(|held| instant(&held.created) > at)
                        .unwrap_or(self.notes.len());
                    self.notes.insert(index, *note);
                }
            }
            Version::Cleared(tomb) => {
                self.notes.retain(|note| note.id != tomb.id);
                match self.cleared.iter_mut().find(|held| held.id == tomb.id) {
                    Some(held) => *held = tomb,
                    None => self.cleared.push(tomb),
                }
            }
        }
    }

    /// Clear the note at `index`, leaving its tombstone at `now`, one write
    /// after the note's.
    fn bury(&mut self, index: usize, now: &str) {
        let note = self.notes.remove(index);
        self.cleared.retain(|tomb| tomb.id != note.id);
        self.cleared.push(Tombstone {
            id: note.id,
            account: note.account,
            cleared: now.to_string(),
            clock: note.clock.tick(now),
        });
    }

    /// Keep one note per message or draft: of two notes on one key, the two
    /// machines' each set on it, the one with the later stamp stays and the
    /// other is cleared at the winner's time, which its copy on the other
    /// machine loses to. Answers whether one went.
    fn one_note_per_key(&mut self) -> bool {
        let mut changed = false;
        loop {
            let pair = self.notes.iter().enumerate().find_map(|(i, note)| {
                let on = note.on.as_ref()?;
                let j = self.notes[i + 1..]
                    .iter()
                    .position(|other| other.on.as_ref() == Some(on))?;
                Some((i, i + 1 + j))
            });
            let Some((i, j)) = pair else {
                return changed;
            };
            let stamp = |index: usize| Version::Note(Box::new(self.notes[index].clone())).stamp();
            let (loser, winner) = if stamp(i) > stamp(j) { (j, i) } else { (i, j) };
            let at = self.notes[winner].updated.clone();
            self.bury(loser, &at);
            changed = true;
        }
    }

    /// Drop the tombstones cleared before `cutoff` that the folder has
    /// held, answering whether one went. One the folder never held stays
    /// until a pass puts it there, else the note's older version in the
    /// folder would come back.
    fn prune(&mut self, cutoff: i64) -> bool {
        let before = self.cleared.len();
        let seen = &self.seen;
        self.cleared.retain(|tomb| {
            let stamp = Version::Cleared(tomb.clone()).stamp();
            instant(&tomb.cleared) >= cutoff || seen.get(&tomb.id).is_none_or(|s| *s < stamp)
        });
        self.forget_gone();
        self.cleared.len() != before
    }

    /// Meet `account`'s notes folder `folder`: one the pass created, or
    /// another than the one the file last met, held none of the file's
    /// versions, so the stamps `seen` holds of the account's notes are
    /// forgotten, and the pass drops none of them and pushes them all.
    /// Answers whether the file changed.
    fn meet(&mut self, account: &str, folder: &Folder<'_>) -> bool {
        let known = self.folders.get(account).map(String::as_str) == Some(folder.identity);
        if known && !folder.created {
            return false;
        }
        let before = self.seen.len();
        for version in self.of_account(account) {
            self.seen.remove(version.id());
        }
        self.folders
            .insert(account.to_string(), folder.identity.to_string());
        !known || self.seen.len() != before
    }

    /// Note that the folder holds `held`, the best stamp of each note of
    /// `account` it has a version of, read or not. Answers whether a stamp
    /// in `seen` moved.
    fn mark_seen(&mut self, account: &str, held: &HashMap<String, Stamp>) -> bool {
        let mut changed = false;
        for version in self.of_account(account) {
            let Some(best) = held.get(version.id()) else {
                continue;
            };
            if self.seen.get(version.id()).is_none_or(|seen| seen < best) {
                self.seen.insert(version.id().to_string(), best.clone());
                changed = true;
            }
        }
        changed
    }

    /// Drop each note and tombstone of `account` the folder held and no
    /// longer holds, when the file holds no later version than the folder
    /// did: the other machine cleared it and its tombstone went after 30
    /// days, so pushing it again would bring it back. A version written
    /// here since stays, and the pass pushes it. Answers whether one went.
    fn drop_gone(&mut self, account: &str, held: &HashMap<String, Stamp>) -> bool {
        let gone: Vec<String> = self
            .of_account(account)
            .iter()
            .filter(|version| !held.contains_key(version.id()))
            .filter(|version| {
                self.seen
                    .get(version.id())
                    .is_some_and(|seen| version.stamp() <= *seen)
            })
            .map(|version| version.id().to_string())
            .collect();
        self.notes.retain(|note| !gone.contains(&note.id));
        self.cleared.retain(|tomb| !gone.contains(&tomb.id));
        self.forget_gone();
        !gone.is_empty()
    }

    /// Keep in [`NotesFile::seen`] only the ids the file still holds.
    fn forget_gone(&mut self) {
        let mut seen = std::mem::take(&mut self.seen);
        seen.retain(|id, _| self.holds(id));
        self.seen = seen;
    }

    /// Every version of `account`'s notes: its notes, then its tombstones.
    fn of_account(&self, account: &str) -> Vec<Version> {
        let notes = self
            .notes
            .iter()
            .filter(|note| note.account == account)
            .map(|note| Version::Note(Box::new(note.clone())));
        let cleared = self
            .cleared
            .iter()
            .filter(|tomb| tomb.account == account)
            .cloned()
            .map(Version::Cleared);
        notes.chain(cleared).collect()
    }
}

/// How long a tombstone is kept: long enough for the other machine to have
/// synced the clear, short enough that the file does not grow for ever.
pub const TOMBSTONE_DAYS: i64 = 30;

/// A cleared note: its id, its account, when it was cleared, RFC 3339 in
/// UTC, and the clear's [`Clock`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub id: String,
    pub account: String,
    pub cleared: String,
    #[serde(default)]
    pub clock: Clock,
}

/// What a machine holds of one note: the note, or the tombstone of a note it
/// cleared. The two machines merge versions note by note, by id, the one
/// with the later [`Stamp`] winning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Version {
    Note(Box<Stored>),
    Cleared(Tombstone),
}

/// Where a write falls among a note's writes, a hybrid logical clock: `ms`
/// is the write's time in milliseconds since the epoch, or the clock of the
/// version it changed when that is later, and `n` counts the writes made
/// at that `ms`. The later write is the greater, on whichever machine it
/// was made: two writes in one second still follow each other, and a
/// machine whose clock runs behind still writes after the version it
/// changed, while two machines' writes of one note go by their times
/// rather than by how many each made.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Clock {
    pub ms: i64,
    pub n: u64,
}

impl Clock {
    /// The clock of the first write of a note, at `now`, RFC 3339.
    pub fn at(now: &str) -> Clock {
        Clock {
            ms: instant_ms(now),
            n: 0,
        }
    }

    /// The clock of a write made at `now` on the version at `self`.
    pub fn tick(self, now: &str) -> Clock {
        let ms = instant_ms(now).max(self.ms);
        Clock {
            ms,
            n: if ms == self.ms { self.n + 1 } else { 0 },
        }
    }
}

/// How two versions of one note compare: the later [`Clock`] first. Two
/// writes with one clock, which the two machines made each unaware of the
/// other's, go to a tombstone, then to the content's fingerprint, so the
/// tie ends the same way on both machines. Two versions with one stamp are
/// the same version.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Stamp {
    pub clock: Clock,
    pub cleared: bool,
    pub fingerprint: String,
}

impl Version {
    pub fn id(&self) -> &str {
        match self {
            Version::Note(note) => &note.id,
            Version::Cleared(tomb) => &tomb.id,
        }
    }

    pub fn account(&self) -> &str {
        match self {
            Version::Note(note) => &note.account,
            Version::Cleared(tomb) => &tomb.account,
        }
    }

    /// When the version was made: the note's `updated`, or the clear.
    pub fn at(&self) -> &str {
        match self {
            Version::Note(note) => &note.updated,
            Version::Cleared(tomb) => &tomb.cleared,
        }
    }

    /// The version's place among the note's writes.
    pub fn clock(&self) -> Clock {
        match self {
            Version::Note(note) => note.clock,
            Version::Cleared(tomb) => tomb.clock,
        }
    }

    pub fn stamp(&self) -> Stamp {
        Stamp {
            clock: self.clock(),
            cleared: matches!(self, Version::Cleared(_)),
            fingerprint: self.fingerprint(),
        }
    }

    /// The first 16 hex digits of the SHA-256 of what the version says on
    /// both machines alike: everything but what the note is on and the
    /// mailbox hint, which a draft's note words differently on each.
    pub fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let value = match self {
            Version::Note(note) => serde_json::json!([
                note.id,
                note.account,
                note.preset,
                note.text,
                note.state.as_str(),
                note.result,
                note.created,
                note.updated,
                note.from,
                note.to,
                note.subject,
            ]),
            Version::Cleared(tomb) => serde_json::json!([tomb.id, tomb.account, tomb.cleared]),
        };
        Sha256::digest(value.to_string().as_bytes())
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// `at`, an RFC 3339 time, in seconds since the epoch; a time that does not
/// parse is the earliest there is, so any real change beats it.
pub fn instant(at: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(at)
        .map(|t| t.timestamp())
        .unwrap_or(i64::MIN)
}

/// `at`, an RFC 3339 time, in milliseconds since the epoch, the earliest
/// there is when it does not parse.
pub fn instant_ms(at: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(at)
        .map(|t| t.timestamp_millis())
        .unwrap_or(i64::MIN)
}

/// What a note on mail is on: a received message or a draft, in namespaces
/// of their own.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NoteKey {
    /// A received message, by its Message-ID in the `message_key` form,
    /// without angle brackets.
    Message { account: String, message_id: String },
    /// A draft, by its id.
    Draft { account: String, id: String },
}

impl NoteKey {
    /// The key of the message `message_id` names, in either form.
    pub fn message(account: &str, message_id: &str) -> NoteKey {
        NoteKey::Message {
            account: account.to_string(),
            message_id: crate::selector::message_key(message_id).to_string(),
        }
    }

    /// The key of the draft `id`.
    pub fn draft(account: &str, id: &str) -> NoteKey {
        NoteKey::Draft {
            account: account.to_string(),
            id: id.to_string(),
        }
    }

    /// The account the mail is in.
    pub fn account(&self) -> &str {
        match self {
            NoteKey::Message { account, .. } | NoteKey::Draft { account, .. } => account,
        }
    }
}

impl std::fmt::Display for NoteKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NoteKey::Message {
                account,
                message_id,
            } => write!(f, "the message {message_id} of {account}"),
            NoteKey::Draft { account, id } => write!(f, "the draft {id} of {account}"),
        }
    }
}

/// One note as the file holds it: the wire [`Note`] without `orphaned`,
/// which is decided at every answer and never stored, and with what it is on
/// in place of the selector, which an answer decides too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    pub id: String,
    /// What the note is on; absent for a note asking for a new email.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<NoteKey>,
    /// The mailbox a message note was set in: the hint for the selector an
    /// answer prints, never part of the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox: Option<String>,
    pub account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default)]
    pub text: String,
    pub state: NoteState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    pub created: String,
    /// When the note was last written, for display; the merge orders writes
    /// by `clock`.
    pub updated: String,
    /// The last write's place among the note's writes, on either machine.
    #[serde(default)]
    pub clock: Clock,
    #[serde(default)]
    pub from: String,
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub subject: String,
}

impl Stored {
    /// The note on the wire, its selector the one the hint names: the copy
    /// in the mailbox the note was set in, which an answer replaces with a
    /// copy the store still holds.
    fn to_wire(&self) -> Note {
        let (selector, message_id, draft_id) = match &self.on {
            Some(NoteKey::Message {
                account,
                message_id,
            }) => (
                Some(hinted_selector(
                    account,
                    self.mailbox.as_deref(),
                    message_id,
                )),
                Some(message_id.clone()),
                None,
            ),
            Some(NoteKey::Draft { account, id }) => (
                Some(Selector::for_draft(account, id).to_string()),
                None,
                Some(id.clone()),
            ),
            None => (None, None, None),
        };
        Note {
            id: self.id.clone(),
            selector,
            account: self.account.clone(),
            message_id,
            draft_id,
            preset: self.preset.clone(),
            text: self.text.clone(),
            state: self.state,
            result: self.result.clone(),
            created: self.created.clone(),
            updated: self.updated.clone(),
            from: self.from.clone(),
            to: self.to.clone(),
            subject: self.subject.clone(),
            orphaned: false,
        }
    }

    /// Set the note's instruction again and open it: with `keep`, a field
    /// `content` leaves out keeps its stored value, else it is cleared.
    fn reset(&mut self, content: &Content, keep: bool) {
        match (&content.preset, keep) {
            (Some(preset), _) => self.preset = Some(preset.clone()),
            (None, true) => {}
            (None, false) => self.preset = None,
        }
        match (&content.text, keep) {
            (Some(text), _) => self.text = text.clone(),
            (None, true) => {}
            (None, false) => self.text.clear(),
        }
        self.state = NoteState::Open;
        self.result = None;
    }

    /// Make what changed since the note was `before` a write at `now`,
    /// answering whether anything did: a write that changes nothing is no
    /// new version, which the other machine would take as one.
    fn written(&mut self, before: &Stored, now: &str) -> bool {
        if self == before {
            return false;
        }
        self.updated = now.to_string();
        self.clock = self.clock.tick(now);
        true
    }
}

/// The file at `path`, in the order the notes were set; an absent file holds
/// none.
fn read(path: &Path) -> anyhow::Result<NotesFile> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let mut file: NotesFile = serde_json::from_slice(&bytes)
                .with_context(|| format!("{} is not a notes file", path.display()))?;
            // A note written before notes synced has no clock: its time is one.
            for note in &mut file.notes {
                if note.clock == Clock::default() {
                    note.clock = Clock::at(&note.updated);
                }
            }
            Ok(file)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(NotesFile::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Replace the file at `path` atomically, private to the user.
fn write(path: &Path, file: &NotesFile) -> anyhow::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let bytes = serde_json::to_vec_pretty(file).context("serialising the notes")?;
    let parent = path
        .parent()
        .context("the notes file has no parent directory")?;
    crate::config::create_private_dir_all(parent)
        .with_context(|| format!("creating {}", parent.display()))?;
    let tmp = path.with_extension("json.tmp");
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("opening {}", tmp.display()))?;
    out.write_all(&bytes)
        .and_then(|()| out.sync_all())
        .with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))?;
    Ok(())
}

/// Every note at `path`, newest first, none of them marked orphaned yet.
pub fn load(path: &Path) -> anyhow::Result<Vec<Note>> {
    Ok(listing(&read(path)?))
}

/// Every note `file` holds, newest first.
fn listing(file: &NotesFile) -> Vec<Note> {
    file.notes.iter().rev().map(Stored::to_wire).collect()
}

/// What a writer is handed to announce the list it wrote: called once per
/// write, with every note newest first, while the lock is held.
pub type Publish<'a> = &'a mut dyn FnMut(Vec<Note>);

/// Replace the file at `path` with `file` and hand `publish` what it now
/// holds, both inside the caller's turn of the lock.
fn commit(path: &Path, file: &NotesFile, publish: Publish<'_>) -> anyhow::Result<()> {
    write(path, file)?;
    publish(listing(file));
    Ok(())
}

/// The instruction a set gives a note: a field left out is none on a note
/// set on mail or for a new email, and keeps the stored value on a note set
/// again by its id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Content {
    /// The key of a configured preset, checked by the caller.
    pub preset: Option<String>,
    /// What the user typed.
    pub text: Option<String>,
}

/// The selector the hint names for a message note: the full
/// `mp://<account>/<mailbox>/<key>`, never the elided form, which a message
/// held in several mailboxes does not resolve.
pub fn hinted_selector(account: &str, mailbox: Option<&str>, message_id: &str) -> String {
    Selector::new(account, mailbox.unwrap_or("inbox"), message_id).to_string()
}

/// What a `set` puts a note on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A message or a draft, with the mailbox a message was found in and the
    /// snapshot of its headers.
    Mail {
        on: NoteKey,
        mailbox: Option<String>,
        from: String,
        to: String,
        subject: String,
    },
    /// A new email from `account`: always a note of its own.
    NewEmail { account: String },
    /// The note with this id, whatever it is on.
    Id(String),
}

impl Target {
    /// What the target puts its note on, `None` for a new email or an id.
    pub fn on(&self) -> Option<&NoteKey> {
        match self {
            Target::Mail { on, .. } => Some(on),
            Target::NewEmail { .. } | Target::Id(_) => None,
        }
    }
}

/// How a caller names one note it closes or clears.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    Id(String),
    /// The note on a message or a draft.
    On(NoteKey),
}

impl Key {
    fn names(&self, note: &Stored) -> bool {
        match self {
            Key::Id(id) => note.id == *id,
            Key::On(on) => note.on.as_ref() == Some(on),
        }
    }

    /// The refusal of a key no note answers to.
    fn missing(&self) -> NotesError {
        NotesError::Refused(match self {
            Key::Id(id) => format!("no note has the id {id}"),
            Key::On(on) => format!("no note is on {on}"),
        })
    }
}

/// Set `content` on each of `targets`, in one write, and answer the notes
/// set, in the order of `targets`.
///
/// A target that already has a note replaces its preset and text and opens it
/// again, keeping its id and its place; a [`Target::Mail`] also takes the
/// snapshot again, and a [`Target::Id`] keeps the preset or the text
/// `content` leaves out. An id no note has, and a note left with neither a
/// preset nor a text, are refused and nothing is written.
pub fn set(
    path: &Path,
    targets: &[Target],
    content: &Content,
    now: &str,
    publish: Publish<'_>,
) -> Result<Vec<Note>> {
    let _turn = locked();
    let mut file = read(path)?;
    let mut set = Vec::with_capacity(targets.len());
    let mut changed = false;
    for target in targets {
        let at = match target {
            Target::Id(id) => Some(
                file.notes
                    .iter()
                    .position(|note| note.id == *id)
                    .ok_or_else(|| Key::Id(id.clone()).missing())?,
            ),
            Target::Mail { on, .. } => file
                .notes
                .iter()
                .position(|note| note.on.as_ref() == Some(on)),
            Target::NewEmail { .. } => None,
        };
        let index = match at {
            Some(index) => {
                let note = &mut file.notes[index];
                let before = note.clone();
                note.reset(content, matches!(target, Target::Id(_)));
                if let Target::Mail {
                    mailbox,
                    from,
                    to,
                    subject,
                    ..
                } = target
                {
                    note.mailbox = mailbox.clone();
                    note.from = from.clone();
                    note.to = to.clone();
                    note.subject = subject.clone();
                }
                changed |= note.written(&before, now);
                index
            }
            None => {
                let id = mint_id(|id| file.holds(id));
                let (on, mailbox, account, from, to, subject) = match target {
                    Target::Mail {
                        on,
                        mailbox,
                        from,
                        to,
                        subject,
                    } => (
                        Some(on.clone()),
                        mailbox.clone(),
                        on.account().to_string(),
                        from.clone(),
                        to.clone(),
                        subject.clone(),
                    ),
                    Target::NewEmail { account } => (
                        None,
                        None,
                        account.clone(),
                        String::new(),
                        String::new(),
                        String::new(),
                    ),
                    Target::Id(_) => unreachable!("an id target is found or refused above"),
                };
                file.notes.push(Stored {
                    id,
                    on,
                    mailbox,
                    account,
                    preset: content.preset.clone(),
                    text: content.text.clone().unwrap_or_default(),
                    state: NoteState::Open,
                    result: None,
                    created: now.to_string(),
                    updated: now.to_string(),
                    clock: Clock::at(now),
                    from,
                    to,
                    subject,
                });
                changed = true;
                file.notes.len() - 1
            }
        };
        let note = &file.notes[index];
        if note.preset.is_none() && note.text.trim().is_empty() {
            return Err(NotesError::Refused(
                "a note needs a preset or a text".to_string(),
            ));
        }
        set.push(index);
    }
    if changed {
        commit(path, &file, publish)?;
    }
    Ok(set
        .into_iter()
        .map(|index| file.notes[index].to_wire())
        .collect())
}

/// Close the note `key` names with `result`, whatever its state.
pub fn done(path: &Path, key: &Key, result: &str, now: &str, publish: Publish<'_>) -> Result<Note> {
    let _turn = locked();
    let mut file = read(path)?;
    let note = file
        .notes
        .iter_mut()
        .find(|note| key.names(note))
        .ok_or_else(|| key.missing())?;
    let before = note.clone();
    note.state = NoteState::Done;
    note.result = Some(result.to_string());
    let changed = note.written(&before, now);
    let closed = note.to_wire();
    if changed {
        commit(path, &file, publish)?;
    }
    Ok(closed)
}

/// Move the note on the draft `draft_id` of `account` onto the message the
/// draft went out as, `message_id` in either form, so the note and its result
/// follow the mail into Sent rather than being orphaned with the retired
/// draft. The note keeps its id, its state, its result and its snapshot, and
/// takes the Sent mailbox as its hint. Answers whether a note moved; a draft
/// with no note writes nothing.
pub fn follow_sent_draft(
    path: &Path,
    account: &str,
    draft_id: &str,
    message_id: &str,
    now: &str,
    publish: Publish<'_>,
) -> Result<bool> {
    let _turn = locked();
    let mut file = read(path)?;
    let draft = NoteKey::draft(account, draft_id);
    let Some(note) = file
        .notes
        .iter_mut()
        .find(|note| note.on.as_ref() == Some(&draft))
    else {
        return Ok(false);
    };
    note.on = Some(NoteKey::message(account, message_id));
    note.mailbox = Some(crate::catalogue::FolderRole::Sent.as_str().to_string());
    note.updated = now.to_string();
    note.clock = note.clock.tick(now);
    commit(path, &file, publish)?;
    Ok(true)
}

/// Who hears a change the notes file takes outside a `note.*` call: the
/// `note.*` family installs it when it is registered ([`listen`]), so a send
/// that moves a draft's note publishes `note.changed` as a `note.*` writer
/// does, under the lock.
type Listener = Arc<dyn Fn(Vec<Note>) + Send + Sync>;

static LISTENER: Mutex<Option<Listener>> = Mutex::new(None);

/// Install the process's [`Listener`], replacing any before it.
pub fn listen(listener: Listener) {
    *LISTENER.lock().unwrap_or_else(|p| p.into_inner()) = Some(listener);
}

/// A [`Publish`] for a change outside a `note.*` call: it hands the list to
/// the process's [`Listener`], when one is installed.
pub fn listener() -> impl FnMut(Vec<Note>) {
    let listener = LISTENER.lock().unwrap_or_else(|p| p.into_inner()).clone();
    move |notes| {
        if let Some(listener) = &listener {
            listener(notes);
        }
    }
}

/// What every send calls once `draft` went out as `message_id` from
/// `account`, beside the voice snapshot's record: the draft's note, if it has
/// one, moves onto the message ([`follow_sent_draft`]) and the listener hears
/// the list. Best effort and logged, as the message is out either way; a
/// draft with no frontmatter id has no note.
pub fn draft_sent(account: &str, draft: &crate::types::EmailDraft, message_id: &str) {
    let Some(id) = draft
        .frontmatter
        .id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return;
    };
    let moved = follow_sent_draft(&path(), account, id, message_id, &now(), &mut listener());
    if let Err(error) = moved {
        let why = match error {
            NotesError::Refused(why) => why,
            NotesError::File(e) => format!("{e:#}"),
        };
        warn!("[notes] the draft {id} of {account} was sent but its note stayed on it: {why}");
    }
}

/// Remove the note `key` names, leaving its tombstone at `now`, answering how
/// many went: `0` when none answers to it, which writes nothing.
pub fn clear(path: &Path, key: &Key, now: &str, publish: Publish<'_>) -> Result<u64> {
    remove(path, |note| key.names(note), now, publish)
}

/// Remove every done note, leaving their tombstones at `now`, answering how
/// many went.
pub fn clear_done(path: &Path, now: &str, publish: Publish<'_>) -> Result<u64> {
    remove(path, |note| note.state == NoteState::Done, now, publish)
}

fn remove(
    path: &Path,
    gone: impl Fn(&Stored) -> bool,
    now: &str,
    publish: Publish<'_>,
) -> Result<u64> {
    let _turn = locked();
    let mut file = read(path)?;
    let mut removed = 0;
    let mut index = 0;
    while index < file.notes.len() {
        if gone(&file.notes[index]) {
            file.bury(index, now);
            removed += 1;
        } else {
            index += 1;
        }
    }
    if removed > 0 {
        commit(path, &file, publish)?;
    }
    Ok(removed)
}

/// Every version the file at `path` holds of `account`'s notes: what the
/// account's notes folder is brought up to.
pub fn versions(path: &Path, account: &str) -> anyhow::Result<Vec<Version>> {
    let _turn = locked();
    Ok(read(path)?.of_account(account))
}

/// The message this machine left in Drafts under `message_id`, if any.
pub fn left_in_drafts(path: &Path, message_id: &str) -> anyhow::Result<Option<LeftInDrafts>> {
    let _turn = locked();
    Ok(read(path)?.left_in_drafts.remove(message_id))
}

/// Record `left` as the message left in Drafts under `message_id`, or
/// forget it with `None`; a record that does not change is not written.
pub fn leave_in_drafts(
    path: &Path,
    message_id: &str,
    left: Option<LeftInDrafts>,
) -> anyhow::Result<()> {
    let _turn = locked();
    let mut file = read(path)?;
    let before = match left {
        Some(left) => {
            file.left_in_drafts
                .insert(message_id.to_string(), left.clone())
                == Some(left)
        }
        None => file.left_in_drafts.remove(message_id).is_none(),
    };
    if !before {
        write(path, &file)?;
    }
    Ok(())
}

/// What a pass read of an account's notes folder.
pub struct Folder<'a> {
    /// Which folder it is: the IMAP mailbox with its UIDVALIDITY, or the
    /// Graph folder id. Another than the one the file last met is a folder
    /// that held none of the file's versions.
    pub identity: &'a str,
    /// Whether the pass created it, which makes it new whatever its identity.
    pub created: bool,
    /// The versions read from it.
    pub versions: &'a [Version],
    /// The best stamp of each note it has a version of, read or not.
    pub held: &'a HashMap<String, Stamp>,
}

/// Merge `folder.versions`, the versions read from `account`'s notes
/// folder, into the file at `path`, note by note: a version with a later
/// [`Stamp`] than the file's replaces it, a note the file lacks is added,
/// and two notes left on one message or draft keep the later. A note or
/// tombstone the folder held and no longer holds is dropped, as the other
/// machine cleared it and its tombstone went, unless the file holds a later
/// version than the folder had, which the pass pushes again; a folder the
/// file has not met drops nothing ([`Folder::identity`]). A tombstone older
/// than [`TOMBSTONE_DAYS`] before `now` is dropped once the folder held it.
/// Versions of another account are not this folder's. `publish` hears the
/// list once when the merge changed it; a merge that brings nothing new
/// writes nothing. Answers every note, newest first.
pub fn sync_account(
    path: &Path,
    account: &str,
    folder: &Folder<'_>,
    now: &str,
    publish: Publish<'_>,
) -> Result<Vec<Note>> {
    let _turn = locked();
    let mut file = read(path)?;
    let cutoff = instant(now).saturating_sub(TOMBSTONE_DAYS * 24 * 60 * 60);
    let before = file.notes.clone();
    let held = folder.held;
    let mut changed = file.meet(account, folder);
    for version in folder.versions.iter().filter(|v| v.account() == account) {
        let newer = file
            .version(version.id())
            .is_none_or(|held| version.stamp() > held.stamp());
        if newer {
            file.put(version.clone());
            changed = true;
        }
    }
    changed |= file.mark_seen(account, held);
    changed |= file.drop_gone(account, held);
    changed |= file.one_note_per_key();
    changed |= file.prune(cutoff);
    if file.notes != before {
        commit(path, &file, publish)?;
    } else if changed {
        write(path, &file)?;
    }
    Ok(listing(&file))
}

/// Note that `account`'s notes folder now holds `appended`, the stamps of
/// the versions a pass appended to it, so a later pass that finds one gone
/// knows the other machine removed it ([`sync_account`]).
pub fn appended(path: &Path, account: &str, appended: &HashMap<String, Stamp>) -> Result<()> {
    let _turn = locked();
    let mut file = read(path)?;
    if file.mark_seen(account, appended) {
        write(path, &file)?;
    }
    Ok(())
}

/// The notes a batch prompt numbers: the ones `ids` names, in any state and
/// in list order, or every open note when it names none. An id no note has
/// is refused.
pub fn select(notes: &[Note], ids: Option<&[String]>) -> Result<Vec<Note>> {
    let Some(ids) = ids else {
        return Ok(notes
            .iter()
            .filter(|note| note.state == NoteState::Open)
            .cloned()
            .collect());
    };
    if let Some(unknown) = ids.iter().find(|id| !notes.iter().any(|n| n.id == **id)) {
        return Err(Key::Id(unknown.clone()).missing());
    }
    Ok(notes
        .iter()
        .filter(|note| ids.contains(&note.id))
        .cloned()
        .collect())
}

/// The notes [`select`] picks out of the file, and every open one among them
/// marked handed off, in one write: what `note.handoff` renders the prompt
/// from. The answer is the notes newest first, the marks applied, and
/// whether any was open, which is whether the file changed.
pub fn hand_off(
    path: &Path,
    ids: Option<&[String]>,
    now: &str,
    publish: Publish<'_>,
) -> Result<(Vec<Note>, bool)> {
    let _turn = locked();
    let mut file = read(path)?;
    let listed = listing(&file);
    let picked: Vec<String> = select(&listed, ids)?
        .into_iter()
        .map(|note| note.id)
        .collect();
    let mut changed = false;
    for note in file.notes.iter_mut() {
        if picked.contains(&note.id) && note.state == NoteState::Open {
            note.state = NoteState::HandedOff;
            note.updated = now.to_string();
            note.clock = note.clock.tick(now);
            changed = true;
        }
    }
    if changed {
        commit(path, &file, publish)?;
    }
    let given = file
        .notes
        .iter()
        .rev()
        .filter(|note| picked.contains(&note.id))
        .map(Stored::to_wire)
        .collect();
    Ok((given, changed))
}

/// Now, as a note's `created` and `updated` spell it: RFC 3339 in UTC, to the
/// millisecond, the precision of its [`Clock`].
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// A fresh note id: eight characters, a letter first so it never reads as a
/// number, and none `taken` already.
fn mint_id(taken: impl Fn(&str) -> bool) -> String {
    loop {
        let n = rand::random::<u32>();
        let first = b"abcdef"[(n >> 28) as usize % 6] as char;
        let id = format!("{first}{:07x}", n & 0x0fff_ffff);
        if !taken(&id) {
            return id;
        }
    }
}

/// The batch prompt for `notes`, in their order: what `note.export` and
/// `note.handoff` answer, rendered here alone so every client hands an agent
/// the same text. `""` for no notes.
///
/// A preset note reads `<label>: <instruction>` from `presets`, the
/// configuration's, followed by the user's text; a preset the configuration
/// no longer has is named by its key.
pub fn render(notes: &[Note], presets: &[NotePreset]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    out.push_str(&match notes.len() {
        1 => "I have a note on one email.\n".to_string(),
        n => format!("I have notes on {n} emails.\n"),
    });
    out.push_str(
        "Read each with `mp show <selector>` (a draft: `mp path <selector>` gives its file), \
         carry out the instruction, and close it with \
         `mp notes done <selector> --result \"...\"`.\n\
         To answer an email, write the draft with `mp reply <selector> --body-file -` \
         (`--all` to reply to all); to pass one on, with \
         `mp forward <selector> --body-file -`, then add the recipients in the file \
         `mp path` gives for the draft it prints.\n\
         A note without a selector asks for a new email: write it as its item says, then \
         close it with `mp notes done --id <id> --result \"...\"`.\n\
         Never send or approve anything.\n\n",
    );
    for (index, note) in notes.iter().enumerate() {
        let mut lines: Vec<String> = Vec::new();
        match &note.selector {
            Some(selector) => {
                lines.push(selector.clone());
                lines.push(headline(note));
                if note.orphaned {
                    lines.push(
                        "This selector names nothing any more; find the mail with `mp search`, \
                         or report that as the result."
                            .to_string(),
                    );
                }
            }
            None => {
                lines.push(format!(
                    "New email from account {} (note {})",
                    note.account, note.id
                ));
                lines.push(format!(
                    "Write it with `mp -A {} new <name> --to <address> --subject \"...\" \
                     --body-file -`.",
                    note.account
                ));
            }
        }
        if let Some(key) = &note.preset {
            lines.push(match presets.iter().find(|preset| preset.key == *key) {
                Some(preset) => format!("{}: {}", preset.label, preset.instruction),
                None => format!("Preset {key}, which the configuration no longer has."),
            });
        }
        lines.extend(note.text.lines().map(str::to_string));
        let number = format!("{}. ", index + 1);
        let indent = " ".repeat(number.len());
        for (at, line) in lines.iter().enumerate() {
            let lead = if at == 0 { &number } else { &indent };
            out.push_str(lead);
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// The line under a selector: who the mail is from, or who a draft is to,
/// and its subject.
fn headline(note: &Note) -> String {
    let who = if note.draft_id.is_some() {
        let to = note.to.trim();
        if to.is_empty() {
            "Draft with no recipient yet".to_string()
        } else {
            format!("Draft to {to}")
        }
    } else {
        format!("From {}", crate::parse::readable_sender(&note.from))
    };
    format!("{who}, subject \"{}\"", note.subject)
}

/// The states of the notes on mail, by account and then by Message-ID or
/// draft id: what a listing row's `note` is read from, one file read per
/// listing.
#[derive(Debug, Default)]
pub struct NoteMarks {
    messages: HashMap<String, HashMap<String, NoteState>>,
    drafts: HashMap<String, HashMap<String, NoteState>>,
}

impl NoteMarks {
    /// The marks of the notes in the file at `path`. A file that does not
    /// read marks nothing and says so in the log: a listing is not refused
    /// over its glyphs.
    pub fn load(path: &Path) -> NoteMarks {
        let file = match read(path) {
            Ok(file) => file,
            Err(e) => {
                warn!("[notes] listing with no note marks: {e:#}");
                return NoteMarks::default();
            }
        };
        let mut marks = NoteMarks::default();
        for note in file.notes {
            let (map, account, key) = match note.on {
                Some(NoteKey::Message {
                    account,
                    message_id,
                }) => (&mut marks.messages, account, message_id),
                Some(NoteKey::Draft { account, id }) => (&mut marks.drafts, account, id),
                None => continue,
            };
            map.entry(account).or_default().insert(key, note.state);
        }
        marks
    }

    /// The state of the note on `row`, a message of `account`, in whatever
    /// mailbox the row is.
    pub fn of_message<R: MessageRowRef>(&self, account: &str, row: &R) -> Option<NoteState> {
        self.of_message_id(account, row.message_id())
    }

    /// The state of the note on the message `message_id` of `account`, in
    /// either form.
    pub fn of_message_id(&self, account: &str, message_id: &str) -> Option<NoteState> {
        self.messages
            .get(account)?
            .get(crate::selector::message_key(message_id))
            .copied()
    }

    /// The state of the note on the draft `id` of `account`.
    pub fn of_draft(&self, account: &str, id: &str) -> Option<NoteState> {
        self.drafts.get(account)?.get(id).copied()
    }

    /// The most pressing state among the notes on the messages
    /// `message_ids` of `account`, a conversation's members: open before
    /// handed off before done, absent when none has a note.
    pub fn of_conversation<'a>(
        &self,
        account: &str,
        message_ids: impl IntoIterator<Item = &'a str>,
    ) -> Option<NoteState> {
        let notes = self.messages.get(account)?;
        message_ids
            .into_iter()
            .filter_map(|id| notes.get(crate::selector::message_key(id)).copied())
            .min_by_key(|state| state.urgency())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: &str = "2026-11-16T09:30:00Z";
    const LATER: &str = "2026-11-16T10:05:00Z";

    /// A message of `tum`, found in the mailbox `selector` names.
    fn mail(selector: &str, subject: &str) -> Target {
        let parts = crate::selector::parse(selector).unwrap();
        Target::Mail {
            on: NoteKey::message("tum", &parts.key),
            mailbox: parts.mailbox,
            from: "Stefan Fuchs <stefan.fuchs@tum.de>".to_string(),
            to: "sylvain@tum.de".to_string(),
            subject: subject.to_string(),
        }
    }

    fn content(preset: Option<&str>, text: &str) -> Content {
        Content {
            preset: preset.map(str::to_string),
            text: Some(text.to_string()),
        }
    }

    fn file() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(NOTES_FILE);
        (dir, path)
    }

    fn refused<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(NotesError::Refused(why)) => why,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// A note is set on a message, listed newest first, and a second set on
    /// the same message, found in another mailbox this time, replaces its
    /// instruction, its hint and its snapshot and opens it again in its place,
    /// keeping its id; a new email is always a note of its own.
    #[test]
    fn a_message_holds_one_note_and_setting_it_again_reopens_it() {
        let (_dir, path) = file();
        let first = set(
            &path,
            &[mail("mp://tum/inbox/a", "A")],
            &content(Some("s"), ""),
            NOW,
            &mut |_| {},
        )
        .unwrap()
        .remove(0);
        assert_eq!(first.state, NoteState::Open);
        assert_eq!(first.id.len(), 8);
        assert!(first.id.starts_with(|c: char| c.is_ascii_lowercase()));
        set(
            &path,
            &[mail("mp://tum/inbox/b", "B")],
            &content(None, "x"),
            NOW,
            &mut |_| {},
        )
        .unwrap();
        done(
            &path,
            &Key::Id(first.id.clone()),
            "summed up",
            NOW,
            &mut |_| {},
        )
        .unwrap();

        let again = set(
            &path,
            &[mail("mp://tum/archive/a", "A, renamed")],
            &content(Some("r"), "yes"),
            LATER,
            &mut |_| {},
        )
        .unwrap()
        .remove(0);
        assert_eq!(again.id, first.id);
        assert_eq!(again.state, NoteState::Open);
        assert_eq!(again.result, None);
        assert_eq!(again.preset.as_deref(), Some("r"));
        assert_eq!(again.subject, "A, renamed");
        assert_eq!(again.selector.as_deref(), Some("mp://tum/archive/a"));
        assert_eq!(again.message_id.as_deref(), Some("a"));
        assert_eq!(again.created, NOW);
        assert_eq!(again.updated, LATER);

        let new = NewEmailNote::set(&path);
        let other = NewEmailNote::set(&path);
        assert_ne!(new, other);
        let order: Vec<String> = load(&path)
            .unwrap()
            .into_iter()
            .map(|note| note.selector.unwrap_or(note.id))
            .collect();
        assert_eq!(
            order,
            [
                other,
                new,
                "mp://tum/inbox/b".into(),
                "mp://tum/archive/a".into()
            ]
        );
    }

    /// A new-email note, by its id.
    struct NewEmailNote;

    impl NewEmailNote {
        fn set(path: &Path) -> String {
            set(
                path,
                &[Target::NewEmail {
                    account: "tum".to_string(),
                }],
                &content(None, "write to Ada"),
                NOW,
                &mut |_| {},
            )
            .unwrap()
            .remove(0)
            .id
        }
    }

    /// A note set again by its id keeps what it is on; an unknown id is
    /// refused and writes nothing.
    #[test]
    fn a_note_is_set_again_by_id_and_an_unknown_id_is_refused() {
        let (_dir, path) = file();
        let id = NewEmailNote::set(&path);
        let edited = set(
            &path,
            &[Target::Id(id.clone())],
            &content(None, "to Ada and Bo"),
            LATER,
            &mut |_| {},
        )
        .unwrap()
        .remove(0);
        assert_eq!(edited.text, "to Ada and Bo");
        assert_eq!(edited.selector, None);
        let before = std::fs::read(&path).unwrap();
        let why = refused(set(
            &path,
            &[mail("mp://tum/inbox/a", "A"), Target::Id("zzzzzzzz".into())],
            &content(None, "x"),
            NOW,
            &mut |_| {},
        ));
        assert_eq!(why, "no note has the id zzzzzzzz");
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// A note set again by its id keeps the field the call leaves out: a text
    /// alone keeps the preset, a preset alone keeps the text, and a note left
    /// with neither is refused. A note set again on its mail replaces both.
    #[test]
    fn an_edit_by_id_keeps_what_it_leaves_out() {
        let (_dir, path) = file();
        let note = set(
            &path,
            &[mail("mp://tum/inbox/a", "A")],
            &content(Some("r"), "yes"),
            NOW,
            &mut |_| {},
        )
        .unwrap()
        .remove(0);
        let edit = |preset: Option<&str>, text: Option<&str>| {
            set(
                &path,
                &[Target::Id(note.id.clone())],
                &Content {
                    preset: preset.map(str::to_string),
                    text: text.map(str::to_string),
                },
                LATER,
                &mut |_| {},
            )
        };
        let edited = edit(None, Some("yes, Thursday")).unwrap().remove(0);
        assert_eq!(
            (edited.preset.as_deref(), edited.text.as_str()),
            (Some("r"), "yes, Thursday")
        );
        let edited = edit(Some("d"), None).unwrap().remove(0);
        assert_eq!(
            (edited.preset.as_deref(), edited.text.as_str()),
            (Some("d"), "yes, Thursday")
        );
        let replaced = set(
            &path,
            &[mail("mp://tum/inbox/a", "A")],
            &Content {
                preset: None,
                text: Some("only this".to_string()),
            },
            LATER,
            &mut |_| {},
        )
        .unwrap()
        .remove(0);
        assert_eq!(
            (replaced.preset, replaced.text.as_str()),
            (None, "only this")
        );
        let before = std::fs::read(&path).unwrap();
        assert_eq!(
            refused(edit(None, Some(""))),
            "a note needs a preset or a text"
        );
        assert_eq!(
            refused(set(
                &path,
                &[mail("mp://tum/inbox/b", "B")],
                &Content::default(),
                LATER,
                &mut |_| {},
            )),
            "a note needs a preset or a text"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// A write that changes nothing is no new version: setting a note again
    /// as it is, on its mail or by its id, or closing it again with the same
    /// result writes nothing and no client hears it, so the other machine
    /// has nothing new to take.
    #[test]
    fn a_write_that_changes_nothing_is_no_new_version() {
        let (_dir, path) = file();
        let note = set(
            &path,
            &[mail("mp://tum/inbox/a", "A")],
            &content(Some("r"), "original"),
            NOW,
            &mut |_| {},
        )
        .unwrap()
        .remove(0);
        let mut heard = 0;
        let before = std::fs::read(&path).unwrap();
        for target in [mail("mp://tum/inbox/a", "A"), Target::Id(note.id.clone())] {
            let again = set(
                &path,
                &[target],
                &content(Some("r"), "original"),
                LATER,
                &mut |_| heard += 1,
            )
            .unwrap()
            .remove(0);
            assert_eq!(again, note);
        }
        assert_eq!(std::fs::read(&path).unwrap(), before);
        done(&path, &Key::Id(note.id.clone()), "sent", NOW, &mut |_| {}).unwrap();
        let before = std::fs::read(&path).unwrap();
        done(&path, &Key::Id(note.id), "sent", LATER, &mut |_| heard += 1).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(heard, 0);
    }

    /// `done` closes by selector or id with the result; `clear` removes one,
    /// `0` for a key nothing answers to; `clear_done` removes the done ones.
    #[test]
    fn done_closes_and_clear_removes() {
        let (_dir, path) = file();
        set(
            &path,
            &[mail("mp://tum/inbox/a", "A"), mail("mp://tum/inbox/b", "B")],
            &content(Some("s"), ""),
            NOW,
            &mut |_| {},
        )
        .unwrap();
        let closed = done(
            &path,
            &Key::On(NoteKey::message("tum", "a")),
            "three lines",
            LATER,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(closed.state, NoteState::Done);
        assert_eq!(closed.result.as_deref(), Some("three lines"));
        assert_eq!(
            refused(done(
                &path,
                &Key::On(NoteKey::message("tum", "<c>")),
                "x",
                NOW,
                &mut |_| {},
            )),
            "no note is on the message c of tum"
        );
        assert_eq!(
            clear(&path, &Key::Id("zzzzzzzz".into()), LATER, &mut |_| {}).unwrap(),
            0
        );
        assert_eq!(clear_done(&path, LATER, &mut |_| {}).unwrap(), 1);
        assert_eq!(clear_done(&path, LATER, &mut |_| {}).unwrap(), 0);
        assert_eq!(
            clear(
                &path,
                &Key::On(NoteKey::message("tum", "b")),
                LATER,
                &mut |_| {}
            )
            .unwrap(),
            1
        );
        assert!(load(&path).unwrap().is_empty());
    }

    /// A note as the other machine's daemon holds it: on the message `on` of
    /// `tum`, or a new email for none, written once, at `updated`.
    fn theirs(id: &str, on: Option<&str>, text: &str, updated: &str) -> Version {
        Version::Note(Box::new(Stored {
            id: id.to_string(),
            on: on.map(|mid| NoteKey::message("tum", mid)),
            mailbox: on.map(|_| "inbox".to_string()),
            account: "tum".to_string(),
            preset: None,
            text: text.to_string(),
            state: NoteState::Open,
            result: None,
            created: NOW.to_string(),
            updated: updated.to_string(),
            clock: Clock::at(updated),
            from: String::new(),
            to: String::new(),
            subject: String::new(),
        }))
    }

    /// [`sync_account`] with a folder that holds `remote` and every version
    /// the file holds.
    fn merge(
        path: &Path,
        account: &str,
        remote: &[Version],
        now: &str,
        publish: Publish<'_>,
    ) -> Result<Vec<Note>> {
        let mut held: HashMap<String, Stamp> = HashMap::new();
        for version in remote.iter().chain(&versions(path, account)?) {
            let best = held
                .entry(version.id().to_string())
                .or_insert(version.stamp());
            *best = best.clone().max(version.stamp());
        }
        let folder = Folder {
            identity: "folder",
            created: false,
            versions: remote,
            held: &held,
        };
        sync_account(path, account, &folder, now, publish)
    }

    /// The tombstone of a note cleared at `at`.
    fn cleared(id: &str, at: &str) -> Version {
        Version::Cleared(Tombstone {
            id: id.to_string(),
            account: "tum".to_string(),
            cleared: at.to_string(),
            clock: Clock::at(at),
        })
    }

    /// The id and text of every note of the file, newest first.
    fn texts(path: &Path) -> Vec<(String, String)> {
        load(path)
            .unwrap()
            .into_iter()
            .map(|note| (note.id, note.text))
            .collect()
    }

    /// A cleared note leaves a tombstone at the time of the clear, which no
    /// listing shows and the account's versions carry; another account's
    /// notes are not among them.
    #[test]
    fn a_cleared_note_leaves_a_tombstone() {
        let (_dir, path) = file();
        let notes = set(
            &path,
            &[mail("mp://tum/inbox/a", "A"), mail("mp://tum/inbox/b", "B")],
            &content(None, "x"),
            NOW,
            &mut |_| {},
        )
        .unwrap();
        set(
            &path,
            &[Target::NewEmail {
                account: "perso".to_string(),
            }],
            &content(None, "y"),
            NOW,
            &mut |_| {},
        )
        .unwrap();
        clear(&path, &Key::Id(notes[0].id.clone()), LATER, &mut |_| {}).unwrap();
        assert_eq!(load(&path).unwrap().len(), 2);
        let versions = versions(&path, "tum").unwrap();
        assert_eq!(versions.len(), 2, "{versions:?}");
        assert!(versions.contains(&Version::Cleared(Tombstone {
            id: notes[0].id.clone(),
            account: "tum".to_string(),
            cleared: LATER.to_string(),
            clock: Clock::at(LATER),
        })));
        assert!(versions
            .iter()
            .any(|v| matches!(v, Version::Note(n) if n.id == notes[1].id)));
    }

    /// The merge goes note by note: a later version replaces the note in its
    /// place, a note the file lacks is added, an older version and a note
    /// only the file holds stay as they are, and `publish` hears the list
    /// once. A merge that brings nothing new writes nothing.
    #[test]
    fn the_later_change_wins_note_by_note() {
        let (_dir, path) = file();
        let ours = set(
            &path,
            &[
                mail("mp://tum/inbox/a", "A"),
                mail("mp://tum/inbox/b", "B"),
                mail("mp://tum/inbox/c", "C"),
            ],
            &content(None, "ours"),
            "2026-11-16T09:40:00Z",
            &mut |_| {},
        )
        .unwrap();
        let (a, b, c) = (&ours[0].id, &ours[1].id, &ours[2].id);
        let mut new_email = theirs("e0000001", None, "a new email", NOW);
        if let Version::Note(note) = &mut new_email {
            note.created = "2026-11-16T09:00:00Z".to_string();
        }
        let remote = [
            theirs(a, Some("a"), "theirs, later", LATER),
            theirs(b, Some("b"), "theirs, older", NOW),
            new_email,
        ];
        let mut heard = Vec::new();
        let after = merge(&path, "tum", &remote, LATER, &mut |n| heard.push(n)).unwrap();
        assert_eq!(heard.len(), 1);
        assert_eq!(
            texts(&path),
            [
                (c.clone(), "ours".to_string()),
                (b.clone(), "ours".to_string()),
                (a.clone(), "theirs, later".to_string()),
                ("e0000001".to_string(), "a new email".to_string()),
            ]
        );
        assert_eq!(after.len(), 4);
        let before = std::fs::read(&path).unwrap();
        merge(&path, "tum", &remote, LATER, &mut |n| heard.push(n)).unwrap();
        assert_eq!(heard.len(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    /// A tombstone removes a note changed before it and leaves one changed
    /// after it, and a note changed after a tombstone the file holds brings
    /// the note back.
    #[test]
    fn a_tombstone_beats_an_older_note_only() {
        let (_dir, path) = file();
        let ours = set(
            &path,
            &[mail("mp://tum/inbox/a", "A"), mail("mp://tum/inbox/b", "B")],
            &content(None, "ours"),
            NOW,
            &mut |_| {},
        )
        .unwrap();
        let (a, b) = (ours[0].id.clone(), ours[1].id.clone());
        set(
            &path,
            &[Target::Id(b.clone())],
            &content(None, "edited after the clear"),
            "2026-11-16T11:00:00Z",
            &mut |_| {},
        )
        .unwrap();
        merge(
            &path,
            "tum",
            &[cleared(&a, LATER), cleared(&b, LATER)],
            LATER,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(
            texts(&path),
            [(b.clone(), "edited after the clear".to_string())]
        );
        merge(
            &path,
            "tum",
            &[theirs(&a, Some("a"), "set again", "2026-11-16T12:00:00Z")],
            LATER,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(texts(&path).len(), 2);
        assert!(versions(&path, "tum")
            .unwrap()
            .iter()
            .all(|v| matches!(v, Version::Note(_))));
    }

    /// Two notes the two machines set on one message are one note too many:
    /// the later stays, and the other turns into a tombstone at the
    /// winner's time, which the other machine's copy of it loses to.
    #[test]
    fn two_notes_on_one_message_keep_the_later() {
        let (_dir, path) = file();
        let ours = set(
            &path,
            &[mail("mp://tum/inbox/a", "A")],
            &content(None, "ours"),
            NOW,
            &mut |_| {},
        )
        .unwrap()
        .remove(0);
        merge(
            &path,
            "tum",
            &[theirs("f0000001", Some("a"), "theirs", LATER)],
            LATER,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(
            texts(&path),
            [("f0000001".to_string(), "theirs".to_string())]
        );
        let versions = versions(&path, "tum").unwrap();
        assert!(versions.contains(&cleared(&ours.id, LATER)), "{versions:?}");
        assert!(
            cleared(&ours.id, LATER).stamp() > theirs(&ours.id, Some("a"), "ours", NOW).stamp()
        );
    }

    /// The other machine's older note on a message this machine has noted
    /// since loses at once: the file keeps its tombstone, which the other
    /// machine needs, and no client hears a list that did not change.
    #[test]
    fn a_losing_note_on_the_same_message_publishes_nothing() {
        let (_dir, path) = file();
        set(
            &path,
            &[mail("mp://tum/inbox/a", "A")],
            &content(None, "newer"),
            LATER,
            &mut |_| {},
        )
        .unwrap();
        let listed = load(&path).unwrap();
        let mut heard = Vec::new();
        let after = merge(
            &path,
            "tum",
            &[theirs("f0000001", Some("a"), "older", NOW)],
            LATER,
            &mut |n| heard.push(n),
        )
        .unwrap();
        assert_eq!(after, listed);
        assert!(heard.is_empty(), "{heard:?}");
        let versions = versions(&path, "tum").unwrap();
        assert!(
            versions
                .iter()
                .any(|v| matches!(v, Version::Cleared(t) if t.id == "f0000001")),
            "{versions:?}"
        );
    }

    /// Two versions of one note with the same time end the same way on both
    /// machines, whichever side holds which: the merge is symmetric.
    #[test]
    fn a_tie_ends_the_same_way_on_both_machines() {
        let one = theirs("e0000001", None, "one", LATER);
        let two = theirs("e0000001", None, "two", LATER);
        let (_x, mac) = file();
        let (_y, server) = file();
        merge(&mac, "tum", std::slice::from_ref(&one), LATER, &mut |_| {}).unwrap();
        merge(
            &server,
            "tum",
            std::slice::from_ref(&two),
            LATER,
            &mut |_| {},
        )
        .unwrap();
        merge(&mac, "tum", &[two], LATER, &mut |_| {}).unwrap();
        merge(&server, "tum", &[one], LATER, &mut |_| {}).unwrap();
        assert_eq!(texts(&mac), texts(&server));
        let tomb = cleared("e0000001", LATER);
        let note = theirs("e0000001", None, "one", LATER);
        assert!(tomb.stamp() > note.stamp(), "a tombstone wins a tie");
    }

    /// Each write of a note beats the version before it, even in the same
    /// second: the version a machine pushed a moment ago and reads back never
    /// undoes the edit made since.
    #[test]
    fn a_write_in_the_same_second_beats_the_version_before_it() {
        let (_dir, path) = file();
        let first = theirs("e0000001", None, "edit 0", LATER);
        merge(&path, "tum", &[first], LATER, &mut |_| {}).unwrap();
        for n in 1..=16 {
            let before = versions(&path, "tum").unwrap().remove(0);
            let text = format!("edit {n}");
            set(
                &path,
                &[Target::Id("e0000001".to_string())],
                &content(None, &text),
                LATER,
                &mut |_| {},
            )
            .unwrap();
            merge(&path, "tum", &[before], LATER, &mut |_| {}).unwrap();
            assert_eq!(texts(&path), [("e0000001".to_string(), text)]);
        }
    }

    /// A machine whose clock runs behind still edits and clears a note it
    /// received: its writes come after the version they changed, whatever
    /// time they carry.
    #[test]
    fn a_write_on_a_clock_behind_still_wins() {
        let (_a, mac) = file();
        let (_b, home) = file();
        let received = [
            theirs("e0000001", None, "from the mac", LATER),
            theirs("e0000002", None, "to clear", LATER),
        ];
        merge(&mac, "tum", &received, LATER, &mut |_| {}).unwrap();
        merge(&home, "tum", &received, LATER, &mut |_| {}).unwrap();
        set(
            &home,
            &[Target::Id("e0000001".to_string())],
            &content(None, "edited at home"),
            NOW,
            &mut |_| {},
        )
        .unwrap();
        clear(&home, &Key::Id("e0000002".to_string()), NOW, &mut |_| {}).unwrap();
        let theirs = versions(&home, "tum").unwrap();
        merge(&mac, "tum", &theirs, LATER, &mut |_| {}).unwrap();
        assert_eq!(
            texts(&mac),
            [("e0000001".to_string(), "edited at home".to_string())]
        );
    }

    /// A write's time carries its milliseconds, so two edits one machine
    /// makes within a second lose to an edit the other makes later in that
    /// same second.
    #[test]
    fn now_is_to_the_millisecond() {
        let at = now();
        assert_eq!(at.len(), "2026-11-16T09:30:00.000Z".len(), "{at}");
        assert_eq!(at.as_bytes()[19], b'.', "{at}");
        let parsed = chrono::DateTime::parse_from_rfc3339(&at).unwrap();
        assert_eq!(instant_ms(&at), parsed.timestamp_millis());
    }

    /// Two edits one machine made offline lose to one edit the other made
    /// after them: the later write wins, however many writes came before.
    #[test]
    fn a_later_edit_beats_more_edits_made_before_it() {
        let (_a, mac) = file();
        let (_b, home) = file();
        let received = [theirs("e0000001", None, "received", NOW)];
        merge(&mac, "tum", &received, NOW, &mut |_| {}).unwrap();
        merge(&home, "tum", &received, NOW, &mut |_| {}).unwrap();
        for (text, at) in [
            ("mac, first", "2026-11-16T09:40:00Z"),
            ("mac, second", "2026-11-16T09:50:00Z"),
        ] {
            set(
                &mac,
                &[Target::Id("e0000001".to_string())],
                &content(None, text),
                at,
                &mut |_| {},
            )
            .unwrap();
        }
        set(
            &home,
            &[Target::Id("e0000001".to_string())],
            &content(None, "home, later"),
            LATER,
            &mut |_| {},
        )
        .unwrap();
        let (from_mac, from_home) = (
            versions(&mac, "tum").unwrap(),
            versions(&home, "tum").unwrap(),
        );
        merge(&mac, "tum", &from_home, LATER, &mut |_| {}).unwrap();
        merge(&home, "tum", &from_mac, LATER, &mut |_| {}).unwrap();
        let later = [("e0000001".to_string(), "home, later".to_string())];
        assert_eq!(texts(&mac), later);
        assert_eq!(texts(&home), later);
    }

    /// Of two notes the machines set on one message, the one written last
    /// stays, though the other was written more often.
    #[test]
    fn a_later_note_on_a_message_beats_one_written_more_often() {
        let (_a, mac) = file();
        let (_b, home) = file();
        for (text, at) in [
            ("mac", NOW),
            ("mac, edited", "2026-11-16T09:40:00Z"),
            ("mac, edited again", "2026-11-16T09:50:00Z"),
        ] {
            set(
                &mac,
                &[mail("mp://tum/inbox/a", "A")],
                &content(None, text),
                at,
                &mut |_| {},
            )
            .unwrap();
        }
        let ours = set(
            &home,
            &[mail("mp://tum/inbox/a", "A")],
            &content(None, "home, later"),
            LATER,
            &mut |_| {},
        )
        .unwrap()
        .remove(0);
        let (from_mac, from_home) = (
            versions(&mac, "tum").unwrap(),
            versions(&home, "tum").unwrap(),
        );
        merge(&mac, "tum", &from_home, LATER, &mut |_| {}).unwrap();
        merge(&home, "tum", &from_mac, LATER, &mut |_| {}).unwrap();
        let later = [(ours.id, "home, later".to_string())];
        assert_eq!(texts(&mac), later);
        assert_eq!(texts(&home), later);
    }

    /// A tombstone older than thirty days is pruned from the file and never
    /// taken from the other machine; a younger one stays. Another account's
    /// versions are not this folder's to merge.
    #[test]
    fn old_tombstones_are_pruned_and_other_accounts_ignored() {
        let (_dir, path) = file();
        let a = set(
            &path,
            &[mail("mp://tum/inbox/a", "A"), mail("mp://tum/inbox/b", "B")],
            &content(None, "x"),
            NOW,
            &mut |_| {},
        )
        .unwrap();
        clear(&path, &Key::Id(a[0].id.clone()), NOW, &mut |_| {}).unwrap();
        clear(
            &path,
            &Key::Id(a[1].id.clone()),
            "2026-12-01T09:00:00Z",
            &mut |_| {},
        )
        .unwrap();
        let mut perso = theirs("e0000009", None, "perso's", LATER);
        if let Version::Note(note) = &mut perso {
            note.account = "perso".to_string();
        }
        let mut heard = 0;
        merge(
            &path,
            "tum",
            &[cleared("e0000002", NOW), perso],
            "2026-12-17T09:30:01Z",
            &mut |_| heard += 1,
        )
        .unwrap();
        assert_eq!(heard, 0, "pruning changes no listing");
        let ids: Vec<String> = versions(&path, "tum")
            .unwrap()
            .iter()
            .map(|v| v.id().to_string())
            .collect();
        assert_eq!(ids, [a[1].id.clone()]);
        assert!(versions(&path, "perso").unwrap().is_empty());
    }

    /// The export picks the open notes, or the ones named in any state; the
    /// hand-off marks only the open ones among them handed off.
    #[test]
    fn a_hand_off_marks_the_open_notes_it_gives() {
        let (_dir, path) = file();
        let notes = set(
            &path,
            &[
                mail("mp://tum/inbox/a", "A"),
                mail("mp://tum/inbox/b", "B"),
                mail("mp://tum/inbox/c", "C"),
            ],
            &content(Some("s"), ""),
            NOW,
            &mut |_| {},
        )
        .unwrap();
        done(
            &path,
            &Key::Id(notes[2].id.clone()),
            "done",
            NOW,
            &mut |_| {},
        )
        .unwrap();
        let listed = load(&path).unwrap();
        assert_eq!(select(&listed, None).unwrap().len(), 2);
        let why = refused(select(&listed, Some(&["nope0000".to_string()])));
        assert_eq!(why, "no note has the id nope0000");

        let (given, changed) = hand_off(
            &path,
            Some(&[notes[0].id.clone(), notes[2].id.clone()]),
            LATER,
            &mut |_| {},
        )
        .unwrap();
        assert!(changed);
        let states: Vec<NoteState> = given.iter().map(|note| note.state).collect();
        assert_eq!(states, [NoteState::Done, NoteState::HandedOff]);
        let (open, _) = hand_off(&path, None, LATER, &mut |_| {}).unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, notes[1].id);
        assert_eq!(
            hand_off(&path, None, LATER, &mut |_| {}).unwrap(),
            (Vec::new(), false)
        );
        let (again, changed) =
            hand_off(&path, Some(&[notes[2].id.clone()]), LATER, &mut |_| {}).unwrap();
        assert_eq!((again.len(), changed), (1, false));
    }

    /// A sent draft's note moves onto the message it went out as, keeping
    /// its id, its state and its snapshot and naming the Sent copy; a draft
    /// with no note, or another account's draft, moves nothing.
    #[test]
    fn a_sent_drafts_note_follows_its_message() {
        let (_dir, path) = file();
        let review = set(
            &path,
            &[Target::Mail {
                on: NoteKey::draft("tum", "d1"),
                mailbox: None,
                from: "sylvain@tum.de".to_string(),
                to: "ada@example.com".to_string(),
                subject: "Re: Review".to_string(),
            }],
            &content(Some("p"), ""),
            NOW,
            &mut |_| {},
        )
        .unwrap()
        .remove(0);
        let mut heard = Vec::new();
        let follow = |account: &str, id: &str, heard: &mut Vec<Vec<Note>>| {
            follow_sent_draft(&path, account, id, "<sent-1@tum.de>", LATER, &mut |notes| {
                heard.push(notes)
            })
            .unwrap()
        };
        assert!(!follow("tum", "d2", &mut heard));
        assert!(!follow("perso", "d1", &mut heard));
        assert!(heard.is_empty());
        assert!(follow("tum", "d1", &mut heard));
        let moved = &heard[0][0];
        assert_eq!(moved.id, review.id);
        assert_eq!(moved.message_id.as_deref(), Some("sent-1@tum.de"));
        assert_eq!(moved.draft_id, None);
        assert_eq!(
            moved.selector.as_deref(),
            Some("mp://tum/sent/sent-1@tum.de")
        );
        assert_eq!(
            (moved.state, moved.subject.as_str()),
            (NoteState::Open, "Re: Review")
        );
        assert_eq!(moved.updated, LATER);
        let marks = NoteMarks::load(&path);
        assert_eq!(marks.of_draft("tum", "d1"), None);
        assert_eq!(
            marks.of_message_id("tum", "sent-1@tum.de"),
            Some(NoteState::Open)
        );
        assert!(!follow("tum", "d1", &mut heard));
    }

    /// Writers racing each other publish in the order they wrote: each list
    /// handed to `publish` holds one note more than the one before, and the
    /// last is the file as it is, so the last `note.changed` a client hears
    /// is never a stale list.
    #[test]
    fn racing_writers_publish_in_the_order_they_wrote() {
        let (_dir, path) = file();
        let published = std::sync::Mutex::new(Vec::<Vec<Note>>::new());
        std::thread::scope(|scope| {
            for n in 0..16 {
                let (path, published) = (&path, &published);
                scope.spawn(move || {
                    set(
                        path,
                        &[mail(&format!("mp://tum/inbox/m{n}"), "M")],
                        &content(None, "x"),
                        NOW,
                        &mut |notes| published.lock().unwrap().push(notes),
                    )
                    .unwrap();
                });
            }
        });
        let published = published.into_inner().unwrap();
        let sizes: Vec<usize> = published.iter().map(Vec::len).collect();
        assert_eq!(sizes, (1..=16).collect::<Vec<_>>());
        let ids = |notes: &[Note]| notes.iter().map(|n| n.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(published.last().unwrap()), ids(&load(&path).unwrap()));
    }

    /// A file that does not parse is an error for every edit and is left as
    /// it is, and marks nothing in a listing.
    #[test]
    fn a_broken_file_is_never_overwritten() {
        let (_dir, path) = file();
        std::fs::write(&path, b"{ not json").unwrap();
        assert!(matches!(
            set(
                &path,
                &[mail("mp://tum/inbox/a", "A")],
                &content(None, "x"),
                NOW,
                &mut |_| {},
            ),
            Err(NotesError::File(_))
        ));
        assert!(matches!(
            clear_done(&path, NOW, &mut |_| {}),
            Err(NotesError::File(_))
        ));
        assert_eq!(std::fs::read(&path).unwrap(), b"{ not json");
        assert_eq!(NoteMarks::load(&path).of_message_id("tum", "a"), None);
    }

    /// The file is private to the user and holds no `orphaned`.
    #[test]
    fn the_file_is_private_and_stores_no_orphaned_flag() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, path) = file();
        set(
            &path,
            &[mail("mp://tum/inbox/a", "A")],
            &content(None, "x"),
            NOW,
            &mut |_| {},
        )
        .unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("orphaned"), "{text}");
    }

    /// A listing row is marked by its account and Message-ID, in whatever
    /// mailbox it is and whichever form its Message-ID takes, and a draft row
    /// by its id; another account's row with the same Message-ID is not.
    #[test]
    fn a_row_is_marked_by_its_message_id_in_any_mailbox() {
        struct Row(&'static str, &'static str, i64);
        impl MessageRowRef for Row {
            fn mailbox(&self) -> &str {
                self.0
            }
            fn message_id(&self) -> &str {
                self.1
            }
            fn uid(&self) -> i64 {
                self.2
            }
        }
        let (_dir, path) = file();
        set(
            &path,
            &[mail("mp://tum/inbox/a@x", "A")],
            &content(None, "x"),
            NOW,
            &mut |_| {},
        )
        .unwrap();
        set(
            &path,
            &[Target::Mail {
                on: NoteKey::draft("tum", "d1"),
                mailbox: None,
                from: String::new(),
                to: String::new(),
                subject: String::new(),
            }],
            &content(Some("p"), ""),
            NOW,
            &mut |_| {},
        )
        .unwrap();
        let marks = NoteMarks::load(&path);
        for row in [
            Row("inbox", "<a@x>", 7),
            Row("archive", "<a@x>", 3),
            Row("sent", "a@x", 9),
        ] {
            assert_eq!(
                marks.of_message("tum", &row),
                Some(NoteState::Open),
                "{}",
                row.0
            );
        }
        assert_eq!(marks.of_message("perso", &Row("inbox", "<a@x>", 7)), None);
        assert_eq!(marks.of_message("tum", &Row("inbox", "<b@x>", 7)), None);
        assert_eq!(marks.of_draft("tum", "d1"), Some(NoteState::Open));
        assert_eq!(marks.of_draft("tum", "a@x"), None);
        assert_eq!(marks.of_message_id("tum", "d1"), None);
    }

    /// A conversation carries the most pressing note among its members:
    /// open before handed off before done.
    #[test]
    fn a_conversation_carries_its_most_pressing_note() {
        let (_dir, path) = file();
        let notes = set(
            &path,
            &[
                mail("mp://tum/inbox/a", "A"),
                mail("mp://tum/sent/b", "B"),
                mail("mp://tum/inbox/c", "C"),
            ],
            &content(Some("s"), ""),
            NOW,
            &mut |_| {},
        )
        .unwrap();
        done(
            &path,
            &Key::Id(notes[0].id.clone()),
            "done",
            NOW,
            &mut |_| {},
        )
        .unwrap();
        hand_off(&path, Some(&[notes[1].id.clone()]), NOW, &mut |_| {}).unwrap();
        let marks = NoteMarks::load(&path);
        let of = |ids: &[&str]| marks.of_conversation("tum", ids.iter().copied());
        assert_eq!(of(&["<a>", "<b>", "<c>"]), Some(NoteState::Open));
        assert_eq!(of(&["<a>", "<b>", "<z>"]), Some(NoteState::HandedOff));
        assert_eq!(of(&["<a>", "<z>"]), Some(NoteState::Done));
        assert_eq!(of(&["<z>"]), None);
        assert_eq!(marks.of_conversation("perso", ["<a>"]), None);
    }

    /// The batch prompt every client hands an agent, over a received
    /// message, a draft whose target is gone, a new email with a two-line
    /// text, and a preset the configuration dropped.
    #[test]
    fn the_batch_prompt() {
        let note = |id: &str, selector: Option<&str>, preset: Option<&str>, text: &str| {
            let key = selector.map(|s| crate::selector::parse(s).unwrap());
            let draft = key
                .as_ref()
                .is_some_and(|parts| parts.mailbox.as_deref() == Some("drafts"));
            let key = key.map(|parts| parts.key);
            Note {
                id: id.to_string(),
                selector: selector.map(str::to_string),
                account: "tum".to_string(),
                message_id: key.clone().filter(|_| !draft),
                draft_id: key.filter(|_| draft),
                preset: preset.map(str::to_string),
                text: text.to_string(),
                state: NoteState::Open,
                result: None,
                created: NOW.to_string(),
                updated: NOW.to_string(),
                from: String::new(),
                to: String::new(),
                subject: String::new(),
                orphaned: false,
            }
        };
        let notes = vec![
            note(
                "e5a7712c",
                None,
                None,
                "Ask Ada whether the review moves to Friday.\nCopy Bo.",
            ),
            Note {
                from: "\"Fuchs, Stefan\" <stefan.fuchs@tum.de>".to_string(),
                to: "sylvain@tum.de".to_string(),
                subject: "Master Thesis Presentation".to_string(),
                ..note(
                    "c41f09ab",
                    Some("mp://tum/inbox/thesis-42@tum.de"),
                    Some("s"),
                    "",
                )
            },
            Note {
                from: "sylvain@tum.de".to_string(),
                to: "Ada Lovelace <ada@example.com>".to_string(),
                subject: "Re: Review".to_string(),
                orphaned: true,
                ..note(
                    "d0e83b21",
                    Some("mp://tum/drafts/a3f9c2e1b4d5f607"),
                    Some("p"),
                    "",
                )
            },
            Note {
                from: "Jana Weber <jana.weber@tum.de>".to_string(),
                subject: "Budget".to_string(),
                ..note(
                    "f2b6a0c9",
                    Some("mp://tum/inbox/budget-7@tum.de"),
                    Some("q"),
                    "Say yes.",
                )
            },
        ];
        let presets = crate::config::default_note_presets();
        insta::assert_snapshot!(render(&notes, &presets));
        assert_eq!(render(&[], &presets), "");
        assert!(render(&notes[..1], &presets).starts_with("I have a note on one email.\n"));
    }

    /// The committed `note.export` fixture is what this renderer writes for
    /// the notes of `note.list`'s fixture, so a client reading the fixture
    /// reads the daemon's text.
    #[test]
    fn the_export_fixture_is_the_rendered_prompt() {
        let frame = |raw: &str| serde_json::from_str::<serde_json::Value>(raw).unwrap();
        let listed: mp_protocol::note::NoteListing = serde_json::from_value(
            frame(include_str!(
                "../../crates/mp-protocol/fixtures/note.list.response.json"
            ))["result"]
                .clone(),
        )
        .unwrap();
        let exported: mp_protocol::note::NoteExport = serde_json::from_value(
            frame(include_str!(
                "../../crates/mp-protocol/fixtures/note.export.response.json"
            ))["result"]
                .clone(),
        )
        .unwrap();
        let open = select(&listed.notes, None).unwrap();
        let ids: Vec<String> = open.iter().map(|note| note.id.clone()).collect();
        assert_eq!(ids, exported.ids);
        assert_eq!(
            render(&open, &crate::config::default_note_presets()),
            exported.text
        );
    }
}
