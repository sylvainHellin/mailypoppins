use std::path::{Path, PathBuf};

use futures::executor::block_on;

use super::folder::fake::FakeNotesFolder;
use super::folder::{ImapNotesFolder, NotesFolder};
use super::*;
use crate::daemon::notes::{Key, Target};
use mp_protocol::note::Note;

const FROM: &str = "Sylvain <sylvain@tum.de>";
const NOW: &str = "2026-11-16T09:30:00Z";
const LATER: &str = "2026-11-16T10:05:00Z";
/// A folder whose name starts like the notes folder's, never taken for it.
const NEAR: &str = "Mailypoppins Notes Old";

fn file(dir: &tempfile::TempDir, name: &str) -> PathBuf {
    dir.path().join(name)
}

fn on_message(message_id: &str) -> Target {
    Target::Mail {
        on: NoteKey::message("tum", message_id),
        mailbox: Some("inbox".to_string()),
        from: "Stefan Fuchs <stefan.fuchs@tum.de>".to_string(),
        to: "sylvain@tum.de".to_string(),
        subject: "Budget".to_string(),
    }
}

fn write(path: &Path, target: Target, text: &str, now: &str) -> Note {
    notes::set(path, &[target], text, now, &mut |_| {})
        .unwrap()
        .remove(0)
}

fn pass(folder: &mut FakeNotesFolder, path: &Path) -> (Report, usize) {
    drafts_pass(folder, path, &Drafts::default())
}

fn drafts_pass(folder: &mut FakeNotesFolder, path: &Path, drafts: &Drafts) -> (Report, usize) {
    let mut heard = 0;
    let report = block_on(sync_folder(folder, path, "tum", drafts, FROM, &mut |_| {
        heard += 1
    }))
    .unwrap();
    (report, heard)
}

fn texts(path: &Path) -> Vec<String> {
    notes::load(path)
        .unwrap()
        .into_iter()
        .map(|note| note.text)
        .collect()
}

/// A machine pushes each note of the account once, a note on a draft not at
/// all, and a pass with nothing new appends, deletes and publishes nothing.
#[test]
fn a_pass_pushes_each_note_once_and_keeps_draft_notes_home() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "notes.json");
    write(&path, on_message("a@tum.de"), "reply by Friday", NOW);
    write(
        &path,
        Target::Mail {
            on: NoteKey::draft("tum", "d0000001"),
            mailbox: None,
            from: String::new(),
            to: String::new(),
            subject: String::new(),
        },
        "polish",
        NOW,
    );
    let mut folder = FakeNotesFolder::default();
    let (report, heard) = pass(&mut folder, &path);
    assert_eq!(
        (report.pushed, report.pulled, report.removed, heard),
        (1, 0, 0, 0)
    );
    assert_eq!(folder.messages.len(), 1);
    let ids = folder.message_ids();
    assert!(ids[0].starts_with("<mp-note."), "{ids:?}");
    assert!(ids[0].ends_with("@tum.de>"), "{ids:?}");

    let (report, heard) = pass(&mut folder, &path);
    assert_eq!(report, Report::default());
    assert_eq!(heard, 0);
    assert!(folder.fetched.is_empty(), "nothing newer was read");
}

/// Two machines share one folder: a note written on one reaches the other,
/// which publishes the list once; an edit there replaces the message of the
/// earlier version and comes back; a clear on the first removes the note on
/// both and leaves one tombstone message, which stays for good.
#[test]
fn two_machines_converge_through_one_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, server) = (file(&dir, "mac.json"), file(&dir, "server.json"));
    let mut folder = FakeNotesFolder::default();

    let note = write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    pass(&mut folder, &mac);
    let (report, heard) = pass(&mut folder, &server);
    assert_eq!((report.pulled, report.pushed, heard), (1, 0, 1));
    assert_eq!(texts(&server), ["reply by Friday"]);
    assert_eq!(notes::load(&server).unwrap()[0].id, note.id);

    write(&server, on_message("a@tum.de"), "reply by Monday", LATER);
    let (report, _) = pass(&mut folder, &server);
    assert_eq!((report.pushed, report.removed), (1, 1));
    assert_eq!(folder.messages.len(), 1, "only the latest version stays");
    let (report, heard) = pass(&mut folder, &mac);
    assert_eq!((report.pulled, heard), (1, 1));
    assert_eq!(texts(&mac), ["reply by Monday"]);

    notes::clear(&mac, &Key::Id(note.id.clone()), LATER, &mut |_| {}).unwrap();
    pass(&mut folder, &mac);
    let ids = folder.message_ids();
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert!(wire::head(&ids[0]).unwrap().stamp.cleared);
    let (_, heard) = pass(&mut folder, &server);
    assert_eq!(heard, 1);
    assert!(texts(&server).is_empty());

    let (report, _) = pass(&mut folder, &server);
    assert_eq!(report, Report::default());
    assert_eq!(folder.message_ids(), ids, "the tombstone stays");
}

/// A machine that was away while the other cleared a note and passed many
/// times does not bring the note back: the tombstone is still in the folder
/// and clears its copy.
#[test]
fn a_machine_away_long_does_not_bring_a_cleared_note_back() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, server) = (file(&dir, "mac.json"), file(&dir, "server.json"));
    let mut folder = FakeNotesFolder::default();
    let note = write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    pass(&mut folder, &mac);
    pass(&mut folder, &server);
    notes::clear(&mac, &Key::Id(note.id.clone()), LATER, &mut |_| {}).unwrap();
    for _ in 0..3 {
        pass(&mut folder, &mac);
    }
    pass(&mut folder, &server);
    assert!(texts(&server).is_empty());
    pass(&mut folder, &mac);
    pass(&mut folder, &server);
    assert!(texts(&mac).is_empty());
    let ids = folder.message_ids();
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert!(wire::head(&ids[0]).unwrap().stamp.cleared, "{ids:?}");
}

/// A note edited on a machine after the other machine cleared it, unaware
/// of the clear, comes back on both: the edit is the later write, and it
/// replaces the tombstone in the folder.
#[test]
fn an_edit_later_than_a_clear_beats_it_on_both_machines() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, server) = (file(&dir, "mac.json"), file(&dir, "server.json"));
    let mut folder = FakeNotesFolder::default();
    let note = write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    pass(&mut folder, &mac);
    pass(&mut folder, &server);
    let edit = "reply by Monday";
    notes::set(
        &server,
        &[Target::Id(note.id.clone())],
        edit,
        LATER,
        &mut |_| {},
    )
    .unwrap();
    notes::clear(&mac, &Key::Id(note.id.clone()), NOW, &mut |_| {}).unwrap();
    pass(&mut folder, &mac);
    pass(&mut folder, &server);
    assert_eq!(texts(&server), ["reply by Monday"]);
    pass(&mut folder, &mac);
    assert_eq!(texts(&mac), ["reply by Monday"]);
    assert_eq!(folder.messages.len(), 1, "{:?}", folder.message_ids());
}

/// When the folder refuses to remove a note's older message, the tombstone
/// of its clear keeps beating it, so neither machine takes it back.
#[test]
fn a_tombstone_beats_an_older_version_the_folder_could_not_remove() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, server) = (file(&dir, "mac.json"), file(&dir, "server.json"));
    let mut folder = FakeNotesFolder::default();
    let note = write(&mac, on_message("a@tum.de"), "original", NOW);
    pass(&mut folder, &mac);
    pass(&mut folder, &server);
    folder.refused_deletes = vec![folder.messages[0].0.clone()];
    notes::clear(&mac, &Key::Id(note.id.clone()), LATER, &mut |_| {}).unwrap();
    let mut attempt = |path: &Path| {
        block_on(sync_folder(
            &mut folder,
            path,
            "tum",
            &Drafts::default(),
            FROM,
            &mut |_| {},
        ))
    };
    assert!(attempt(&mac).is_err());
    assert!(attempt(&mac).is_err());
    let _ = attempt(&server);
    let _ = attempt(&mac);
    assert!(texts(&server).is_empty(), "{:?}", texts(&server));
    assert!(texts(&mac).is_empty(), "{:?}", texts(&mac));
}

/// A clear made on one machine crosses to the other, and its tombstone
/// stays in the folder after both passed, so the note's older version does
/// not come back.
#[test]
fn a_clear_crosses_and_its_tombstone_stays_in_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, server) = (file(&dir, "mac.json"), file(&dir, "server.json"));
    let mut folder = FakeNotesFolder::default();
    let note = write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    pass(&mut folder, &mac);
    pass(&mut folder, &server);
    notes::clear(&server, &Key::Id(note.id.clone()), LATER, &mut |_| {}).unwrap();
    pass(&mut folder, &server);
    assert!(texts(&server).is_empty());
    pass(&mut folder, &mac);
    assert!(texts(&mac).is_empty());
    pass(&mut folder, &server);
    assert!(texts(&server).is_empty());
    let ids = folder.message_ids();
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert!(wire::head(&ids[0]).unwrap().stamp.cleared, "{ids:?}");
}

/// A note the folder held and no longer holds, though the folder is the
/// one both machines met, is not taken for a clear: only a tombstone clears
/// a note, so each machine keeps it and it goes up again.
#[test]
fn a_note_gone_from_the_folder_is_uploaded_again_not_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    let mut folder = FakeNotesFolder::default();
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    pass(&mut folder, &mac);
    pass(&mut folder, &home);
    folder.messages.clear();
    let (report, _) = pass(&mut folder, &mac);
    assert_eq!(report.pushed, 1);
    pass(&mut folder, &home);
    assert_eq!(texts(&mac), ["reply by Friday"]);
    assert_eq!(texts(&home), ["reply by Friday"]);
    assert_eq!(folder.messages.len(), 1);
}

/// Each pass merges only the versions that beat the file's: an older version
/// in the folder is removed, read first only to check it holds the version
/// it names, and a tombstone of a note the file never held, however old, is
/// taken and stays.
#[test]
fn only_newer_versions_are_merged_and_older_ones_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "notes.json");
    let note = write(&path, on_message("a@tum.de"), "new", LATER);
    let mut older = notes::versions(&path, "tum").unwrap().remove(0);
    if let Version::Note(stored) = &mut older {
        stored.text = "old".to_string();
        stored.updated = NOW.to_string();
        stored.clock = notes::Clock::at(NOW);
    }
    let stale = Version::Cleared(notes::Tombstone {
        id: "c0000001".to_string(),
        account: "tum".to_string(),
        cleared: NOW.to_string(),
        clock: notes::Clock::at(NOW),
    });
    let mut folder = FakeNotesFolder::default();
    let older = folder.put(wire::message(&older, FROM));
    let stale = folder.put(wire::message(&stale, FROM));
    let (report, heard) = pass(&mut folder, &path);
    assert_eq!((report.pulled, report.pushed, report.removed), (1, 1, 1));
    assert_eq!(heard, 0);
    folder.fetched.sort();
    assert_eq!(folder.fetched, [older, stale]);
    assert_eq!(texts(&path), ["new"]);
    let heads: Vec<_> = folder
        .message_ids()
        .iter()
        .map(|id| wire::head(id).unwrap())
        .collect();
    let mut ids: Vec<_> = heads.iter().map(|head| head.id.as_str()).collect();
    let mut kept = vec![note.id.as_str(), "c0000001"];
    ids.sort();
    kept.sort();
    assert_eq!(ids, kept, "the tombstone stays");
}

/// A message whose body holds another version than its `Message-ID` names,
/// or a version of another account, is neither merged nor removed, and the
/// file's own versions still go up.
#[test]
fn a_message_that_does_not_hold_what_it_names_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, path) = (file(&dir, "mac.json"), file(&dir, "notes.json"));
    write(&mac, on_message("a@tum.de"), "theirs", LATER);
    let theirs = notes::versions(&mac, "tum").unwrap().remove(0);
    let mut other = theirs.clone();
    if let Version::Note(stored) = &mut other {
        stored.text = "forged".to_string();
    }
    let mut raw = wire::message(&other, FROM);
    let forged_id = wire::message_id(&other, FROM);
    let named_id = wire::message_id(&theirs, FROM);
    let text = String::from_utf8(raw.clone()).unwrap();
    raw = text.replace(&forged_id, &named_id).into_bytes();
    let mut folder = FakeNotesFolder::default();
    folder.put(raw);
    folder.put(b"From: a@b\r\nMessage-ID: <unrelated@b>\r\n\r\nhi\r\n".to_vec());
    let (report, heard) = pass(&mut folder, &path);
    assert_eq!((report.pulled, report.removed, heard), (0, 0, 0));
    assert!(texts(&path).is_empty());
    assert_eq!(folder.messages.len(), 2);
}

/// The version of `version`'s note written at `clock`, its text `text`.
fn rewritten(version: &Version, clock: notes::Clock, text: &str) -> Version {
    let mut version = version.clone();
    if let Version::Note(stored) = &mut version {
        stored.clock = clock;
        stored.text = text.to_string();
    }
    version
}

/// A message whose `Message-ID` names a version of a note and whose body
/// holds nothing readable.
fn malformed(named: &Version) -> Vec<u8> {
    format!(
        "From: {FROM}\r\nMessage-ID: {}\r\n\r\nnot a note\r\n",
        wire::message_id(named, FROM)
    )
    .into_bytes()
}

/// A malformed message on top of a note's versions neither keeps the
/// readable version under it out of the file nor gets it removed, and is
/// left alone itself.
#[test]
fn a_malformed_newest_message_neither_blocks_the_import_nor_removes_the_readable_one() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, path) = (file(&dir, "mac.json"), file(&dir, "notes.json"));
    write(&mac, on_message("a@tum.de"), "readable", NOW);
    let readable = notes::versions(&mac, "tum").unwrap().remove(0);
    let mut folder = FakeNotesFolder::default();
    folder.put(wire::message(&readable, FROM));
    let newer = notes::Clock::at(LATER);
    folder.put(malformed(&rewritten(&readable, newer, "newer")));
    for round in 0..2 {
        let (report, _) = pass(&mut folder, &path);
        assert_eq!(texts(&path), ["readable"], "round {round}");
        assert_eq!((report.pushed, report.removed), (0, 0), "round {round}");
        assert_eq!(folder.messages.len(), 2, "round {round}");
    }
}

/// Of two copies of one version, the one kept is one read as that version:
/// when the copy listed first is unreadable, the readable one stays, so the
/// other machine still takes the note from it.
#[test]
fn of_two_copies_of_a_version_the_readable_one_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let ours = notes::versions(&mac, "tum").unwrap().remove(0);
    let mut folder = FakeNotesFolder::default();
    folder.put(malformed(&ours));
    let readable = folder.put(wire::message(&ours, FROM));
    for round in 0..2 {
        let (report, _) = pass(&mut folder, &mac);
        assert_eq!(report, Report::default(), "round {round}");
        let handles: Vec<_> = folder.messages.iter().map(|(h, _)| h.clone()).collect();
        assert!(handles.contains(&readable), "round {round}: {handles:?}");
    }
    let (report, _) = pass(&mut folder, &home);
    assert_eq!(report.pulled, 1);
    assert_eq!(texts(&home), ["reply by Friday"]);
}

/// When no copy of a version the file holds is readable, the pass appends a
/// fresh one from the file and leaves the unreadable ones alone, so the
/// other machine takes the note, and the next pass appends nothing more.
#[test]
fn a_version_whose_copies_are_all_unreadable_is_appended_again() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let ours = notes::versions(&mac, "tum").unwrap().remove(0);
    let mut folder = FakeNotesFolder::default();
    folder.put(malformed(&ours));
    folder.put(malformed(&ours));
    let (report, _) = pass(&mut folder, &mac);
    assert_eq!((report.pushed, report.removed), (1, 0));
    assert_eq!(folder.messages.len(), 3);
    let (report, _) = pass(&mut folder, &mac);
    assert_eq!(report, Report::default());
    let (report, _) = pass(&mut folder, &home);
    assert_eq!(report.pulled, 1);
    assert_eq!(texts(&home), ["reply by Friday"]);
}

/// A single copy at the file's own version is read before anything older of
/// its note goes: a clear whose tombstone in the folder is unreadable is
/// appended again before the note's older copy is removed, so a machine
/// that still holds the note clears it and a new one never takes it.
#[test]
fn an_unreadable_copy_of_the_files_version_is_replaced_before_older_ones_go() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, home, fresh) = (
        file(&dir, "mac.json"),
        file(&dir, "home.json"),
        file(&dir, "fresh.json"),
    );
    let note = write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let mut folder = FakeNotesFolder::default();
    pass(&mut folder, &mac);
    pass(&mut folder, &home);
    assert_eq!(texts(&home), ["reply by Friday"]);
    notes::clear(&mac, &Key::Id(note.id.clone()), LATER, &mut |_| {}).unwrap();
    let tombstone = notes::versions(&mac, "tum").unwrap().remove(0);
    let older = folder.messages.remove(0).1;
    folder.put(malformed(&tombstone));
    folder.put(older);

    let (report, _) = pass(&mut folder, &mac);
    assert_eq!((report.pushed, report.removed), (1, 1));
    pass(&mut folder, &home);
    assert!(texts(&home).is_empty(), "{:?}", texts(&home));
    pass(&mut folder, &fresh);
    assert!(texts(&fresh).is_empty(), "{:?}", texts(&fresh));
    for _ in 0..2 {
        assert_eq!(pass(&mut folder, &mac).0, Report::default());
    }
}

/// A message is removed only once read as a version of the note older than
/// the file's: one whose `Message-ID` names an older version and whose body
/// is unreadable or another note's stays.
#[test]
fn only_a_message_read_as_a_superseded_version_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "notes.json");
    write(&path, on_message("a@tum.de"), "first", NOW);
    write(&path, on_message("a@tum.de"), "second", NOW);
    write(&path, on_message("a@tum.de"), "third", LATER);
    write(&path, on_message("a@tum.de"), "fourth", LATER);
    let ours = notes::versions(&path, "tum").unwrap().remove(0);
    let (first, second, third) = (
        notes::Clock::at(NOW),
        notes::Clock::at(NOW).tick(NOW),
        notes::Clock::at(LATER),
    );
    let mut folder = FakeNotesFolder::default();
    let superseded = rewritten(&ours, second, "second");
    folder.put(wire::message(&superseded, FROM));
    folder.put(malformed(&rewritten(&ours, first, "first")));
    let mut foreign = rewritten(&ours, third, "third");
    if let Version::Note(stored) = &mut foreign {
        stored.id = "f0000001".to_string();
    }
    let raw = String::from_utf8(wire::message(&foreign, FROM)).unwrap();
    let raw = raw.replace(
        &wire::message_id(&foreign, FROM),
        &wire::message_id(&rewritten(&ours, third, "third"), FROM),
    );
    folder.put(raw.into_bytes());
    let (report, _) = pass(&mut folder, &path);
    assert_eq!((report.pushed, report.removed), (1, 1));
    let left: Vec<notes::Clock> = folder
        .message_ids()
        .iter()
        .map(|id| wire::head(id).unwrap().stamp.clock)
        .collect();
    assert_eq!(
        left,
        [first, third, ours.clock()],
        "the unreadable and the foreign stay"
    );
}

/// The fingerprint a machine from before PERSO-443 computes of the version
/// `body` holds, the JSON of a message of the notes folder: the note's
/// preset, or `null`, stands third.
fn fingerprint_before_free_text(body: &serde_json::Value) -> String {
    use sha2::{Digest, Sha256};
    let note = &body["note"];
    let or_empty = |key: &str| note.get(key).cloned().unwrap_or(serde_json::json!(""));
    let value = serde_json::json!([
        note["id"],
        note["account"],
        note.get("preset")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        or_empty("text"),
        note["state"],
        note.get("result")
            .cloned()
            .unwrap_or(serde_json::Value::Null),
        note["created"],
        note["updated"],
        or_empty("from"),
        or_empty("to"),
        or_empty("subject"),
    ]);
    Sha256::digest(value.to_string().as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The message a machine from before PERSO-443 appends for `version` with
/// the preset `preset`: the preset in the body and in the fingerprint its
/// `Message-ID` names.
fn message_before_free_text(version: &Version, preset: &str) -> Vec<u8> {
    use base64::Engine;
    let mut body = serde_json::to_value(version).unwrap();
    body["note"]["preset"] = serde_json::json!(preset);
    let clock = version.clock();
    let id = format!(
        "<mp-note.{}.{}.{}.n.{}@tum.de>",
        version.id(),
        clock.ms,
        clock.n,
        fingerprint_before_free_text(&body)
    );
    let encoded = base64::engine::general_purpose::STANDARD.encode(body.to_string());
    let mut raw = format!(
        "From: {FROM}\r\nMessage-ID: {id}\r\nMIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n"
    );
    for line in encoded.as_bytes().chunks(76) {
        raw.push_str(std::str::from_utf8(line).unwrap());
        raw.push_str("\r\n");
    }
    raw.into_bytes()
}

/// The JSON each message of `folder` carries, by its `Message-ID`.
fn bodies(folder: &FakeNotesFolder) -> Vec<(String, serde_json::Value)> {
    folder
        .messages
        .iter()
        .map(|(_, raw)| {
            let mail = mailparse::parse_mail(raw).unwrap();
            let id = mail
                .headers
                .iter()
                .find(|h| h.get_key().eq_ignore_ascii_case("Message-ID"))
                .unwrap()
                .get_value();
            let body = serde_json::from_str(mail.get_body().unwrap().trim()).unwrap();
            (id, body)
        })
        .collect()
}

/// A note a machine from before PERSO-443 synced with a preset, its only
/// copy in the folder, reaches a machine that never held it, and passes
/// after that push and remove nothing: the version the folder names is the
/// one the machine reads back from its own file.
#[test]
fn a_note_synced_with_a_preset_reaches_a_fresh_machine() {
    let dir = tempfile::tempdir().unwrap();
    let (old, fresh) = (file(&dir, "old.json"), file(&dir, "fresh.json"));
    let note = write(&old, on_message("a@tum.de"), "Thursday works", NOW);
    let legacy = notes::versions(&old, "tum").unwrap().remove(0);
    let mut folder = FakeNotesFolder::default();
    folder.put(message_before_free_text(&legacy, "r"));
    let ids = folder.message_ids();

    let (report, heard) = pass(&mut folder, &fresh);
    assert_eq!((report.pulled, report.pushed, report.removed), (1, 0, 0));
    assert_eq!(heard, 1);
    let restored = notes::load(&fresh).unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(
        (restored[0].id.as_str(), restored[0].text.as_str()),
        (note.id.as_str(), "Thursday works")
    );

    let (report, heard) = pass(&mut folder, &fresh);
    assert_eq!((report, heard), (Report::default(), 0));
    assert_eq!(folder.message_ids(), ids, "the folder keeps its one copy");
}

/// A note synced with a preset, then closed and set again on a machine
/// after PERSO-443, replaces the old message each time: the close keeps the
/// preset, so a machine from before still reads that version as the one its
/// `Message-ID` names, and the note set again drops it.
#[test]
fn a_note_synced_with_a_preset_is_replaced_once_written_again() {
    let dir = tempfile::tempdir().unwrap();
    let (old, fresh) = (file(&dir, "old.json"), file(&dir, "fresh.json"));
    let note = write(&old, on_message("a@tum.de"), "Thursday works", NOW);
    let legacy = notes::versions(&old, "tum").unwrap().remove(0);
    let mut folder = FakeNotesFolder::default();
    folder.put(message_before_free_text(&legacy, "r"));
    pass(&mut folder, &fresh);

    let key = Key::Id(note.id.clone());
    notes::done(&fresh, &key, "replied", LATER, &mut |_| {}).unwrap();
    let (report, _) = pass(&mut folder, &fresh);
    assert_eq!((report.pushed, report.removed), (1, 1));
    let left = bodies(&folder);
    assert_eq!(left.len(), 1, "the old message goes");
    let (id, body) = &left[0];
    assert_eq!(body["note"]["preset"], "r", "{body}");
    assert_eq!(
        wire::head(id).unwrap().stamp.fingerprint,
        fingerprint_before_free_text(body),
        "a machine from before reads the closed note"
    );

    write(&fresh, Target::Id(note.id.clone()), "Friday instead", LATER);
    let (report, _) = pass(&mut folder, &fresh);
    assert_eq!((report.pushed, report.removed), (1, 1));
    let left = bodies(&folder);
    assert_eq!(left.len(), 1, "the closed version goes");
    let (id, body) = &left[0];
    assert!(body["note"].get("preset").is_none(), "{body}");
    assert_eq!(body["note"]["text"], "Friday instead");
    assert_eq!(
        wire::head(id).unwrap().stamp.fingerprint,
        fingerprint_before_free_text(body),
        "a machine from before reads the note set again"
    );

    let (report, _) = pass(&mut folder, &fresh);
    assert_eq!(report, Report::default());
}

/// Over IMAP the folder is created at the top level on first use, never
/// subscribed, and a note crosses from one machine's file to the other's.
#[test]
fn over_imap_the_folder_is_created_and_a_note_crosses() {
    use crate::imap_client::fake_imap::{LoginPolicy, RejectingImapServer};

    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    let config = crate::config::ImapConfig {
        account: format!("notes-{}", server.port()),
        host: "127.0.0.1".into(),
        port: server.port(),
        username: "notes@example.com".into(),
        password: "right".into(),
        accept_invalid_certs: true,
        fetch_concurrency: 4,
        body_fetch_deadline_secs: 0,
    };
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);

    let imap_pass = |path: &Path, heard: &mut usize| {
        let mut folder = ImapNotesFolder::new(config.clone());
        block_on(sync_folder(
            &mut folder,
            path,
            "tum",
            &Drafts::default(),
            FROM,
            &mut |_| *heard += 1,
        ))
        .unwrap()
    };
    let mut heard = 0;
    assert_eq!(imap_pass(&mac, &mut heard).pushed, 1);
    assert_eq!(server.contents(FOLDER).len(), 1);
    assert_eq!(imap_pass(&home, &mut heard).pulled, 1);
    assert_eq!(heard, 1);
    assert_eq!(texts(&home), ["reply by Friday"]);
    assert_eq!(imap_pass(&mac, &mut heard), Report::default());

    let commands = server.commands();
    let creates: Vec<_> = commands.iter().filter(|c| c.contains("CREATE")).collect();
    assert_eq!(creates.len(), 1, "{creates:?}");
    assert!(
        !commands.iter().any(|c| c.contains("SUBSCRIBE")),
        "{commands:?}"
    );

    // The other machine may create the folder between this one's LIST and
    // CREATE: the refused CREATE then falls back on the folder that is there.
    server.unlist(FOLDER);
    write(&home, on_message("b@tum.de"), "call Stefan", LATER);
    assert_eq!(imap_pass(&home, &mut heard).pushed, 1);
    assert_eq!(server.contents(FOLDER).len(), 2);
}

/// A pass over IMAP against `server`'s notes folder at `now`.
fn imap_pass(server: &crate::imap_client::fake_imap::RejectingImapServer, path: &Path) -> Report {
    try_imap_pass(server, path).unwrap()
}

/// A pass over IMAP that may fail.
fn try_imap_pass(
    server: &crate::imap_client::fake_imap::RejectingImapServer,
    path: &Path,
) -> Result<Report> {
    let mut folder = ImapNotesFolder::new(crate::config::ImapConfig {
        account: format!("notes-{}", server.port()),
        host: "127.0.0.1".into(),
        port: server.port(),
        username: "notes@example.com".into(),
        password: "right".into(),
        accept_invalid_certs: true,
        fetch_concurrency: 4,
        body_fetch_deadline_secs: 0,
    });
    block_on(sync_folder(
        &mut folder,
        path,
        "tum",
        &Drafts::default(),
        FROM,
        &mut |_| {},
    ))
}

/// A clear made 30 days and more before the other machine's next pass
/// still beats a version that machine pushes then, though its own append
/// of it once lost its answer: the clear's tombstone stays in the folder
/// for good, so the version loses to it.
#[test]
fn over_imap_a_lost_append_answer_does_not_bring_back_a_note_cleared_long_before() {
    use crate::imap_client::fake_imap::{LoginPolicy, RejectingImapServer};

    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    let note = write(&mac, on_message("a@tum.de"), "original", NOW);
    server.hang_up_after_appends(1);
    assert!(try_imap_pass(&server, &mac).is_err());
    imap_pass(&server, &home);
    assert_eq!(texts(&home), ["original"]);
    notes::clear(&home, &Key::Id(note.id), LATER, &mut |_| {}).unwrap();
    imap_pass(&server, &home);
    for path in [&home, &mac, &home] {
        imap_pass(&server, path);
    }
    assert!(texts(&mac).is_empty(), "{:?}", texts(&mac));
    assert!(texts(&home).is_empty(), "{:?}", texts(&home));
}

/// An edit one machine made offline before the other cleared the note
/// loses to the clear, however long after the clear the first machine
/// comes back.
#[test]
fn over_imap_an_offline_edit_older_than_a_clear_loses_to_it_past_thirty_days() {
    use crate::imap_client::fake_imap::{LoginPolicy, RejectingImapServer};

    const BETWEEN: &str = "2026-11-16T09:45:00Z";
    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    let note = write(&mac, on_message("a@tum.de"), "original", NOW);
    imap_pass(&server, &mac);
    imap_pass(&server, &home);
    write(&mac, on_message("a@tum.de"), "older offline edit", BETWEEN);
    notes::clear(&home, &Key::Id(note.id), LATER, &mut |_| {}).unwrap();
    imap_pass(&server, &home);
    for path in [&home, &mac, &home] {
        imap_pass(&server, path);
    }
    assert!(texts(&mac).is_empty(), "{:?}", texts(&mac));
    assert!(texts(&home).is_empty(), "{:?}", texts(&home));
}

/// A notes folder deleted from the server loses no note: the machine that
/// creates it again pushes every note it holds, and the other machine,
/// which edited one since its last pass, keeps the edit and pushes it,
/// rather than either taking the empty folder for the other's clears.
#[test]
fn over_imap_a_folder_deleted_and_created_again_loses_no_note() {
    use crate::imap_client::fake_imap::{LoginPolicy, RejectingImapServer};

    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    let kept = write(&mac, on_message("a@tum.de"), "unchanged", NOW);
    let edited = write(&mac, on_message("b@tum.de"), "original", NOW);
    imap_pass(&server, &mac);
    imap_pass(&server, &home);
    let edit = "edited at home";
    notes::set(&home, &[Target::Id(edited.id)], edit, LATER, &mut |_| {}).unwrap();
    server.remove_folder(FOLDER);
    for path in [&mac, &home, &mac] {
        imap_pass(&server, path);
    }
    for path in [&mac, &home] {
        let mut held = texts(path);
        held.sort();
        assert_eq!(held, ["edited at home", "unchanged"], "{path:?}");
    }
    assert_eq!(server.contents(FOLDER).len(), 2);
    assert!(notes::load(&mac).unwrap().iter().any(|n| n.id == kept.id));
}

/// A notes folder another client replaced by an empty one, which IMAP tells
/// by its new UIDVALIDITY, is a folder neither machine has seen: each
/// pushes every note it holds and drops none.
#[test]
fn over_imap_a_folder_with_a_new_uidvalidity_is_filled_again() {
    use crate::imap_client::fake_imap::{LoginPolicy, RejectingImapServer};

    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    write(&mac, on_message("a@tum.de"), "from the mac", NOW);
    write(&home, on_message("b@tum.de"), "from home", NOW);
    for path in [&mac, &home, &mac] {
        imap_pass(&server, path);
    }
    server.set_mail(FOLDER, 2, Vec::new());
    for path in [&home, &mac, &home] {
        imap_pass(&server, path);
    }
    for path in [&mac, &home] {
        let mut held = texts(path);
        held.sort();
        assert_eq!(held, ["from home", "from the mac"], "{path:?}");
    }
    assert_eq!(server.contents(FOLDER).len(), 2);
}

/// A note's body the server refuses to FETCH stops the pass before it
/// writes, after merging what it could read, and a write after such a
/// refusal still goes to the notes folder: a pooled session another caller
/// left in INBOX never has a message removed there.
#[test]
fn a_refused_read_writes_nothing_and_no_write_leaves_the_notes_folder() {
    use crate::imap_client::fake_imap::{FakeFolder, LoginPolicy, RejectingImapServer};

    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    server.set_folders(vec![FakeFolder::empty("INBOX"), FakeFolder::empty(FOLDER)]);
    let config = crate::config::ImapConfig {
        account: format!("notes-{}", server.port()),
        host: "127.0.0.1".into(),
        port: server.port(),
        username: "notes@example.com".into(),
        password: "right".into(),
        accept_invalid_certs: true,
        fetch_concurrency: 4,
        body_fetch_deadline_secs: 0,
    };
    let leave_a_session_in_inbox = || {
        block_on(async {
            let mut other = crate::imap_client::checkout(&config).await.unwrap();
            other.session().select("INBOX").await.unwrap();
        })
    };
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    let new_email = || Target::NewEmail {
        account: "tum".to_string(),
    };
    let note = write(&mac, new_email(), "original", NOW);
    let mut folder = ImapNotesFolder::new(config.clone());
    let imap_pass = |folder: &mut ImapNotesFolder, path: &Path| {
        block_on(sync_folder(
            folder,
            path,
            "tum",
            &Drafts::default(),
            FROM,
            &mut |_| {},
        ))
    };
    imap_pass(&mut folder, &mac).unwrap();
    let first = server.contents(FOLDER)[0].uid;
    write(&mac, Target::Id(note.id.clone()), "later", LATER);
    let later = notes::versions(&mac, "tum").unwrap().remove(0);
    let refused = server.deliver_unannounced(FOLDER, wire::message(&later, FROM));
    let ordinary = b"From: someone@example.org\r\nMessage-ID: <ordinary@example.org>\r\n\
                     Subject: real mail\r\n\r\nreal mail\r\n";
    let inbox = server.deliver_unannounced("INBOX", ordinary.to_vec());
    assert_eq!(first, inbox, "the stale note and the mail share a UID");
    server.refuse_fetch_of(refused, Some("NO could not fetch"));
    leave_a_session_in_inbox();

    assert!(imap_pass(&mut folder, &home).is_err());
    assert_eq!(texts(&home), ["original"], "what was read is merged");
    assert_eq!(server.contents("INBOX").len(), 1);
    assert_eq!(server.contents(FOLDER).len(), 2);

    let mut folder = ImapNotesFolder::new(config.clone());
    block_on(folder.open()).unwrap();
    assert!(block_on(folder.fetch(&refused.to_string())).is_err());
    leave_a_session_in_inbox();
    block_on(folder.delete(&[first.to_string()])).unwrap();
    assert_eq!(server.contents("INBOX").len(), 1, "INBOX is untouched");
    assert_eq!(server.contents(FOLDER).len(), 1);
}

/// On Proton Bridge, which keeps a user's folders under `Folders`, the
/// notes folder is created there and found there on the next pass.
#[test]
fn on_bridge_the_folder_goes_under_folders() {
    use crate::imap_client::fake_imap::{FakeFolder, LoginPolicy, RejectingImapServer};

    let server = RejectingImapServer::start_with(LoginPolicy::Accept);
    server.set_folders(
        ["INBOX", "Folders", "Labels"]
            .into_iter()
            .map(FakeFolder::empty)
            .collect(),
    );
    let config = crate::config::ImapConfig {
        account: format!("notes-{}", server.port()),
        host: "127.0.0.1".into(),
        port: server.port(),
        username: "bridge@example.com".into(),
        password: "right".into(),
        accept_invalid_certs: true,
        fetch_concurrency: 4,
        body_fetch_deadline_secs: 0,
    };
    for _ in 0..2 {
        let mut folder = ImapNotesFolder::new(config.clone());
        block_on(folder.open()).unwrap();
    }
    let commands = server.commands();
    let creates: Vec<_> = commands.iter().filter(|c| c.contains("CREATE")).collect();
    assert_eq!(creates.len(), 1, "{creates:?}");
    assert!(
        creates[0].contains("\"Folders/Mailypoppins Notes\""),
        "{creates:?}"
    );
}

/// An Exchange mailbox answering EWS for the notes folder as TUM's does: its
/// folders under the mailbox root, each with its messages as MIME, and the
/// operations it was sent, by name. A FindItem page holds at most two items
/// whatever the request asks for, as a server may cap a page. Clones share
/// the mailbox, as two machines' daemons do.
#[derive(Clone, Default)]
struct Exchange(std::sync::Arc<std::sync::Mutex<Mailbox>>);

#[derive(Default)]
struct Mailbox {
    folders: Vec<ExchangeFolder>,
    ids: usize,
    sent: Vec<String>,
    /// An operation the server refuses, with the code it answers.
    refuses: Option<(&'static str, &'static str)>,
}

struct ExchangeFolder {
    id: String,
    name: String,
    /// `PR_ATTR_HIDDEN`, `None` while the folder carries no such property.
    hidden: Option<bool>,
    items: Vec<(String, Vec<u8>)>,
}

impl Exchange {
    /// A mailbox holding a visible folder named like the notes folder but
    /// longer, then the folder `name` with `hidden` and the messages `items`.
    fn with_folder(name: &str, hidden: Option<bool>, items: Vec<Vec<u8>>) -> Exchange {
        let exchange = Exchange::default();
        {
            let mut mailbox = exchange.0.lock().unwrap();
            mailbox.folders.push(ExchangeFolder {
                id: "AAMk-folder-near".to_string(),
                name: NEAR.to_string(),
                hidden: None,
                items: Vec::new(),
            });
            let items = items
                .into_iter()
                .enumerate()
                .map(|(n, raw)| (format!("AAMk-old-{n}"), raw))
                .collect();
            mailbox.folders.push(ExchangeFolder {
                id: "AAMk-folder-old".to_string(),
                name: name.to_string(),
                hidden,
                items,
            });
        }
        exchange
    }

    /// This mailbox, refusing `operation` with `code`.
    fn refusing(self, operation: &'static str, code: &'static str) -> Exchange {
        self.0.lock().unwrap().refuses = Some((operation, code));
        self
    }

    /// The operations sent so far, by name.
    fn sent(&self) -> Vec<String> {
        self.0.lock().unwrap().sent.clone()
    }

    /// Every folder as its name, its `PR_ATTR_HIDDEN` and its message count.
    fn folders(&self) -> Vec<(String, Option<bool>, usize)> {
        let mailbox = self.0.lock().unwrap();
        mailbox
            .folders
            .iter()
            .map(|f| (f.name.clone(), f.hidden, f.items.len()))
            .collect()
    }

    /// The notes folder over this mailbox, not opened yet.
    fn notes_folder(&self) -> ews::EwsNotesFolder<Exchange> {
        ews::EwsNotesFolder::new(crate::calendar_backend::ews::fetch::EwsSession::new(
            self.clone(),
        ))
    }

    /// A pass of the notes in `path` through this mailbox.
    fn try_pass(&self, path: &Path) -> Result<Report> {
        block_on(sync_folder(
            &mut self.notes_folder(),
            path,
            "tum",
            &Drafts::default(),
            FROM,
            &mut |_| {},
        ))
    }

    fn pass(&self, path: &Path) -> Report {
        self.try_pass(path).unwrap()
    }

    fn answer(&self, envelope: &str) -> String {
        use crate::calendar_backend::xml::{escape, parse, Element};
        use base64::Engine;
        let mime = base64::engine::general_purpose::STANDARD;
        let root = parse(envelope).unwrap();
        let op = &root.child("Body").unwrap().children[0];
        let name = op.name.as_str();
        let id_at = |element: &Element, path: &[&str]| {
            element
                .at(path)
                .and_then(|e| e.attr("Id"))
                .unwrap()
                .to_string()
        };
        let mut mailbox = self.0.lock().unwrap();
        mailbox.sent.push(name.to_string());
        let mailbox = &mut *mailbox;
        let ok = |payload: &str| {
            format!(
                "<m:{name}ResponseMessage ResponseClass=\"Success\">\
                 <m:ResponseCode>NoError</m:ResponseCode>{payload}</m:{name}ResponseMessage>"
            )
        };
        let refused = |code: &str| {
            format!(
                "<m:{name}ResponseMessage ResponseClass=\"Error\"><m:MessageText>{code}\
                 </m:MessageText><m:ResponseCode>{code}</m:ResponseCode>\
                 </m:{name}ResponseMessage>"
            )
        };
        let message = match name {
            _ if mailbox
                .refuses
                .is_some_and(|(refused_op, _)| refused_op == name) =>
            {
                refused(mailbox.refuses.unwrap().1)
            }
            "FindFolder" => {
                assert_eq!(op.attr("Traversal"), Some("Shallow"));
                assert_eq!(
                    id_at(op, &["ParentFolderIds", "DistinguishedFolderId"]),
                    "msgfolderroot"
                );
                let wanted = op
                    .at(&["Restriction", "IsEqualTo", "FieldURIOrConstant", "Constant"])
                    .and_then(|c| c.attr("Value"))
                    .unwrap();
                let asks_hidden = op
                    .at(&["FolderShape", "AdditionalProperties", "ExtendedFieldURI"])
                    .is_some_and(|f| f.attr("PropertyTag") == Some("0x10F4"));
                let folders: String = mailbox
                    .folders
                    .iter()
                    // Looser than Exchange's IsEqualTo, so the folder named
                    // like the notes folder but longer reaches the client.
                    .filter(|f| f.name.starts_with(wanted))
                    .map(|f| {
                        let hidden = match (asks_hidden, f.hidden) {
                            (true, Some(hidden)) => format!(
                                "<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag=\"0x10f4\" \
                                 PropertyType=\"Boolean\"/><t:Value>{hidden}</t:Value>\
                                 </t:ExtendedProperty>"
                            ),
                            _ => String::new(),
                        };
                        format!(
                            "<t:Folder><t:FolderId Id=\"{}\" ChangeKey=\"CK\"/>\
                             <t:DisplayName>{}</t:DisplayName>{hidden}</t:Folder>",
                            f.id,
                            escape(&f.name)
                        )
                    })
                    .collect();
                ok(&format!(
                    "<m:RootFolder IncludesLastItemInRange=\"true\">\
                     <t:Folders>{folders}</t:Folders></m:RootFolder>"
                ))
            }
            "CreateFolder" => {
                assert_eq!(
                    id_at(op, &["ParentFolderId", "DistinguishedFolderId"]),
                    "msgfolderroot"
                );
                let folder = op.at(&["Folders", "Folder"]).unwrap();
                assert_eq!(folder.text_of("FolderClass"), Some("IPF.Note"));
                let name = folder.text_of("DisplayName").unwrap().to_string();
                if mailbox.folders.iter().any(|f| f.name == name) {
                    refused("ErrorFolderExists")
                } else {
                    mailbox.ids += 1;
                    let id = format!("AAMk-folder-{}", mailbox.ids);
                    let hidden = folder
                        .children_named("ExtendedProperty")
                        .find(|p| {
                            p.child("ExtendedFieldURI")
                                .and_then(|f| f.attr("PropertyTag"))
                                == Some("0x10F4")
                        })
                        .and_then(|p| p.flag("Value"));
                    mailbox.folders.push(ExchangeFolder {
                        id: id.clone(),
                        name,
                        hidden,
                        items: Vec::new(),
                    });
                    ok(&format!(
                        "<m:Folders><t:Folder><t:FolderId Id=\"{id}\" ChangeKey=\"CK\"/>\
                         </t:Folder></m:Folders>"
                    ))
                }
            }
            "UpdateFolder" => {
                let change = op.at(&["FolderChanges", "FolderChange"]).unwrap();
                let id = id_at(change, &["FolderId"]);
                assert_eq!(
                    change.child("FolderId").and_then(|f| f.attr("ChangeKey")),
                    Some("CK")
                );
                let set = change.at(&["Updates", "SetFolderField"]).unwrap();
                fn tag(uri: Option<&Element>) -> Option<&str> {
                    uri.and_then(|f| f.attr("PropertyTag"))
                }
                assert_eq!(tag(set.child("ExtendedFieldURI")), Some("0x10F4"));
                let property = set.at(&["Folder", "ExtendedProperty"]).unwrap();
                assert_eq!(tag(property.child("ExtendedFieldURI")), Some("0x10F4"));
                let value = property.flag("Value");
                assert_eq!(value, Some(true));
                match mailbox.folders.iter_mut().find(|f| f.id == id) {
                    Some(folder) => {
                        folder.hidden = value;
                        ok("")
                    }
                    None => refused("ErrorItemNotFound"),
                }
            }
            "FindItem" => {
                let id = id_at(op, &["ParentFolderIds", "FolderId"]);
                let view = op.child("IndexedPageItemView").unwrap();
                let number = |name: &str| view.attr(name).unwrap().parse::<usize>().unwrap();
                let (offset, most) = (number("Offset"), number("MaxEntriesReturned").min(2));
                let folder = mailbox.folders.iter().find(|f| f.id == id).unwrap();
                let page: String = folder
                    .items
                    .iter()
                    .skip(offset)
                    .take(most)
                    .map(|(id, raw)| {
                        let message_id =
                            crate::draft_mirror::folder::header_value(raw, "Message-ID").unwrap();
                        format!(
                            "<t:Message><t:ItemId Id=\"{id}\" ChangeKey=\"CK\"/>\
                             <t:InternetMessageId>{}</t:InternetMessageId></t:Message>",
                            escape(&message_id)
                        )
                    })
                    .collect();
                let last = offset + most >= folder.items.len();
                ok(&format!(
                    "<m:RootFolder IncludesLastItemInRange=\"{last}\">\
                     <t:Items>{page}</t:Items></m:RootFolder>"
                ))
            }
            "GetItem" => {
                let id = id_at(op, &["ItemIds", "ItemId"]);
                let found = mailbox
                    .folders
                    .iter()
                    .flat_map(|f| &f.items)
                    .find(|(item, _)| *item == id);
                match found {
                    Some((_, raw)) => ok(&format!(
                        "<m:Items><t:Message><t:MimeContent CharacterSet=\"UTF-8\">{}\
                         </t:MimeContent><t:ItemId Id=\"{id}\"/></t:Message></m:Items>",
                        mime.encode(raw)
                    )),
                    None => refused("ErrorItemNotFound"),
                }
            }
            "CreateItem" => {
                assert_eq!(op.attr("MessageDisposition"), Some("SaveOnly"));
                let id = id_at(op, &["SavedItemFolderId", "FolderId"]);
                let raw = mime
                    .decode(
                        op.at(&["Items", "Message", "MimeContent"])
                            .unwrap()
                            .text
                            .trim(),
                    )
                    .unwrap();
                mailbox.ids += 1;
                let item = format!("AAMk-item-{}", mailbox.ids);
                let folder = mailbox.folders.iter_mut().find(|f| f.id == id).unwrap();
                folder.items.push((item.clone(), raw));
                ok(&format!(
                    "<m:Items><t:Message><t:ItemId Id=\"{item}\"/></t:Message></m:Items>"
                ))
            }
            "DeleteItem" => op
                .child("ItemIds")
                .unwrap()
                .children_named("ItemId")
                .map(|item| {
                    let id = item.attr("Id").unwrap();
                    let held = mailbox
                        .folders
                        .iter_mut()
                        .find(|f| f.items.iter().any(|(item, _)| item == id));
                    match held {
                        Some(folder) => {
                            folder.items.retain(|(item, _)| item != id);
                            ok("")
                        }
                        None => refused("ErrorItemNotFound"),
                    }
                })
                .collect(),
            other => panic!("the fake Exchange answers no {other}"),
        };
        format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?><s:Envelope \
             xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
             xmlns:m=\"http://schemas.microsoft.com/exchange/services/2006/messages\" \
             xmlns:t=\"http://schemas.microsoft.com/exchange/services/2006/types\"><s:Body>\
             <m:{name}Response><m:ResponseMessages>{message}</m:ResponseMessages>\
             </m:{name}Response></s:Body></s:Envelope>"
        )
    }
}

impl crate::calendar_backend::ews::fetch::EwsFetch for Exchange {
    async fn post(
        &self,
        envelope: &str,
    ) -> Result<String, crate::calendar_backend::ews::fetch::EwsFetchError> {
        Ok(self.answer(envelope))
    }
}

/// The messages a folder written to over IMAP holds for the notes in
/// `path`, one per version.
fn messages_of(path: &Path) -> Vec<Vec<u8>> {
    notes::versions(path, "tum")
        .unwrap()
        .iter()
        .map(|version| wire::message(version, FROM))
        .collect()
}

/// On Exchange read over IMAP, where IMAP sees no hidden folder, the notes
/// cross through EWS: the first pass creates the folder hidden under the
/// mailbox root, a note written on one machine reaches the other though
/// the folder holds more messages than one page, and an edit there
/// replaces the message of the version before.
#[test]
fn on_exchange_the_folder_is_created_hidden_and_notes_cross_over_ews() {
    let exchange = Exchange::default();
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    for (n, text) in ["reply by Friday", "call Stefan", "book a room"]
        .iter()
        .enumerate()
    {
        write(&mac, on_message(&format!("{n}@tum.de")), text, NOW);
    }
    assert_eq!(exchange.pass(&mac).pushed, 3);
    assert_eq!(
        exchange.folders(),
        [(FOLDER.to_string(), Some(true), 3)],
        "created hidden, once"
    );
    assert_eq!(exchange.pass(&home).pulled, 3);
    let mut held = texts(&home);
    held.sort();
    assert_eq!(held, ["book a room", "call Stefan", "reply by Friday"]);

    write(&home, on_message("0@tum.de"), "reply by Monday", LATER);
    let report = exchange.pass(&home);
    assert_eq!((report.pushed, report.removed), (1, 1));
    assert_eq!(exchange.folders()[0].2, 3, "only the latest version stays");
    assert_eq!(exchange.pass(&mac).pulled, 1);
    assert!(texts(&mac).contains(&"reply by Monday".to_string()));
    assert_eq!(exchange.pass(&mac), Report::default());

    let sent = exchange.sent();
    let creates = sent.iter().filter(|op| *op == "CreateFolder").count();
    assert_eq!(creates, 1, "{sent:?}");
    assert!(!sent.contains(&"UpdateFolder".to_string()), "{sent:?}");
}

/// The folder an earlier build created over IMAP and left visible is
/// hidden, not created again, and the notes it holds still cross.
#[test]
fn on_exchange_a_visible_notes_folder_is_hidden_and_kept() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let exchange = Exchange::with_folder(FOLDER, None, messages_of(&mac));
    assert_eq!(exchange.pass(&home).pulled, 1);
    assert_eq!(texts(&home), ["reply by Friday"]);
    assert_eq!(
        exchange.folders(),
        [
            (NEAR.to_string(), None, 0),
            (FOLDER.to_string(), Some(true), 1)
        ]
    );
    exchange.pass(&home);
    let sent = exchange.sent();
    let updates = sent.iter().filter(|op| *op == "UpdateFolder").count();
    assert_eq!(updates, 1, "{sent:?}");
    assert!(!sent.contains(&"CreateFolder".to_string()), "{sent:?}");
}

/// The folder hidden already, which IMAP neither lists nor selects nor
/// creates again on Exchange, is found and read as it is.
#[test]
fn on_exchange_a_hidden_notes_folder_is_found_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let exchange = Exchange::with_folder(FOLDER, Some(true), messages_of(&mac));
    assert_eq!(exchange.pass(&home).pulled, 1);
    assert_eq!(texts(&home), ["reply by Friday"]);
    assert_eq!(
        exchange.folders(),
        [
            (NEAR.to_string(), None, 0),
            (FOLDER.to_string(), Some(true), 1)
        ]
    );
    let sent = exchange.sent();
    assert!(
        !sent
            .iter()
            .any(|op| op == "CreateFolder" || op == "UpdateFolder"),
        "{sent:?}"
    );
}

/// A refusal from Exchange while opening the folder fails the pass with the
/// server's code, and nothing is created.
#[test]
fn on_exchange_a_refused_folder_fails_the_pass() {
    let dir = tempfile::tempdir().unwrap();
    let mac = file(&dir, "mac.json");
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let exchange = Exchange::default().refusing("CreateFolder", "ErrorAccessDenied");
    let error = exchange.try_pass(&mac).unwrap_err().to_string();
    assert!(error.contains("ErrorAccessDenied"), "{error}");
    assert!(exchange.folders().is_empty());
}

/// A message the other machine removed between the listing and the read or
/// the delete is no error: the read finds nothing, and the delete still
/// removes the messages that are there.
#[test]
fn on_exchange_a_message_gone_since_the_listing_is_no_error() {
    let dir = tempfile::tempdir().unwrap();
    let mac = file(&dir, "mac.json");
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    write(&mac, on_message("b@tum.de"), "call Stefan", NOW);
    let exchange = Exchange::with_folder(FOLDER, Some(true), messages_of(&mac));
    let mut folder = exchange.notes_folder();
    block_on(folder.open()).unwrap();
    let handles: Vec<String> = block_on(folder.entries())
        .unwrap()
        .into_iter()
        .map(|entry| entry.handle)
        .collect();
    assert_eq!(handles.len(), 2);
    exchange.0.lock().unwrap().folders[1].items.remove(0);
    assert_eq!(block_on(folder.fetch(&handles[0])).unwrap(), None);
    assert!(block_on(folder.fetch(&handles[1])).unwrap().is_some());
    block_on(folder.delete(&handles)).unwrap();
    assert_eq!(exchange.folders()[1].2, 0);
}

/// On Graph the folder is created hidden, once, and a fresh pass finds it
/// again though it is hidden; a note crosses through it, and an edit
/// replaces the message of the version before.
#[test]
fn over_graph_the_folder_is_created_hidden_and_a_note_crosses() {
    use super::folder::fake::FakeGraphNotes;
    use super::folder::GraphNotesFolder;

    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let graph_pass = |graph: FakeGraphNotes, path: &Path, heard: &mut usize| {
        let mut folder = GraphNotesFolder::new(graph, path);
        let report = block_on(sync_folder(
            &mut folder,
            path,
            "tum",
            &Drafts::default(),
            FROM,
            &mut |_| *heard += 1,
        ))
        .unwrap();
        (report, folder.api)
    };

    let mut heard = 0;
    let (report, graph) = graph_pass(FakeGraphNotes::default(), &mac, &mut heard);
    assert_eq!(report.pushed, 1);
    assert_eq!(graph.folders.len(), 1);
    assert_eq!(graph.folders[0].name, FOLDER);
    assert!(graph.folders[0].hidden, "created hidden");
    assert_eq!(graph.items.len(), 1);
    assert_eq!(graph.items[0].subject, "Note: Budget");
    assert!(
        wire::head(&graph.items[0].message_id).is_some(),
        "{}",
        graph.items[0].message_id
    );

    let (report, graph) = graph_pass(graph, &home, &mut heard);
    assert_eq!(report.pulled, 1);
    assert_eq!(heard, 1);
    assert_eq!(texts(&home), ["reply by Friday"]);
    assert_eq!(graph.folders.len(), 1, "found again, not created twice");

    write(&home, on_message("a@tum.de"), "reply by Monday", LATER);
    let (report, graph) = graph_pass(graph, &home, &mut heard);
    assert_eq!((report.pushed, report.removed), (1, 1));
    assert_eq!(graph.items.len(), 1);
    let (report, _) = graph_pass(graph, &mac, &mut heard);
    assert_eq!(report.pulled, 1);
    assert_eq!(texts(&mac), ["reply by Monday"]);
}

/// A Graph notes folder deleted and created again, under a new id, is a
/// folder neither machine has seen: the one that creates it and the one
/// that finds it each push every note they hold and drop none.
#[test]
fn over_graph_a_folder_created_again_loses_no_note() {
    use super::folder::fake::FakeGraphNotes;
    use super::folder::GraphNotesFolder;

    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    write(&mac, on_message("a@tum.de"), "from the mac", NOW);
    write(&home, on_message("b@tum.de"), "from home", NOW);
    let mut folder = GraphNotesFolder::new(FakeGraphNotes::default(), &mac);
    let graph_pass = |folder: &mut GraphNotesFolder<FakeGraphNotes>, path: &Path| {
        block_on(sync_folder(
            folder,
            path,
            "tum",
            &Drafts::default(),
            FROM,
            &mut |_| {},
        ))
        .unwrap();
    };
    for path in [&mac, &home, &mac] {
        graph_pass(&mut folder, path);
    }
    folder.api.folders.clear();
    folder.api.items.clear();
    for path in [&mac, &home, &mac] {
        graph_pass(&mut folder, path);
    }
    for path in [&mac, &home] {
        let mut held = texts(path);
        held.sort();
        assert_eq!(held, ["from home", "from the mac"], "{path:?}");
    }
    assert_eq!(folder.api.items.len(), 2);
}

/// A note's message another session removes for good between the listing
/// and the read of its MIME is not taken in: its id still answers with the
/// bytes it had, from Purges, but it is no longer in the notes folder
/// (PERSO-422).
#[test]
fn over_graph_a_note_purged_before_its_read_is_not_taken_in() {
    use super::folder::fake::FakeGraphNotes;
    use super::folder::GraphNotesFolder;

    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    write(&mac, on_message("a@tum.de"), "from the mac", NOW);
    write(&home, on_message("b@tum.de"), "from home", NOW);
    let mut folder = GraphNotesFolder::new(FakeGraphNotes::default(), &mac);
    let pass = |folder: &mut GraphNotesFolder<FakeGraphNotes>, path: &Path| {
        block_on(sync_folder(
            folder,
            path,
            "tum",
            &Drafts::default(),
            FROM,
            &mut |_| {},
        ))
        .unwrap();
    };
    pass(&mut folder, &mac);
    folder.api.purge_before_mime = true;
    pass(&mut folder, &home);
    assert_eq!(texts(&home), ["from home"]);
}

/// A note's message Graph created but could not move into the notes folder
/// is removed again, so it does not linger in Drafts, and the pass fails, to
/// push the version at the next one.
#[test]
fn over_graph_a_message_that_did_not_move_is_removed_from_drafts() {
    use super::folder::fake::FakeGraphNotes;
    use super::folder::GraphNotesFolder;

    let dir = tempfile::tempdir().unwrap();
    let mac = file(&dir, "mac.json");
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let mut graph = FakeGraphNotes::default();
    graph.fail_next_move = true;
    let mut folder = GraphNotesFolder::new(graph, &mac);
    let error = block_on(sync_folder(
        &mut folder,
        &mac,
        "tum",
        &Drafts::default(),
        FROM,
        &mut |_| {},
    ))
    .unwrap_err();
    assert!(format!("{error:#}").contains("Moving"), "{error:#}");
    assert!(folder.api.items.is_empty(), "{:?}", folder.api.items);
}

/// A note's message someone edits in Drafts while its move fails is
/// theirs: the cleanup after the failed move removes only the version mp
/// created, so the edited message stays in Drafts as it is, and the next
/// pass pushes the note's version anew.
#[test]
fn over_graph_a_message_edited_while_its_move_fails_stays_in_drafts() {
    use super::folder::fake::FakeGraphNotes;
    use super::folder::GraphNotesFolder;

    let dir = tempfile::tempdir().unwrap();
    let mac = file(&dir, "mac.json");
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let mut graph = FakeGraphNotes::default();
    graph.fail_next_move = true;
    graph.edit_on_failed_move = true;
    let mut folder = GraphNotesFolder::new(graph, &mac);
    let pass = |folder: &mut GraphNotesFolder<FakeGraphNotes>| {
        block_on(sync_folder(
            folder,
            &mac,
            "tum",
            &Drafts::default(),
            FROM,
            &mut |_| {},
        ))
    };
    assert!(pass(&mut folder).is_err());
    assert_eq!(folder.api.items.len(), 1, "the edited message was removed");
    let edited = folder.api.items[0].clone();
    assert!(edited.raw.starts_with(b"To: recipient@example.org"));

    let mut folder = GraphNotesFolder::new(folder.api, &mac);
    assert_eq!(pass(&mut folder).unwrap().pushed, 1);
    let notes = folder.api.folders[0].id.clone();
    let kept = folder.api.items.iter().find(|item| item.id == edited.id);
    assert_eq!(
        kept.map(|item| (&item.folder, &item.raw)),
        Some((&"drafts".to_string(), &edited.raw))
    );
    assert!(folder.api.items.iter().any(|item| item.folder == notes));
}

/// Each message of the fake Graph mailbox as `(id, folder)`.
fn places(graph: &super::folder::fake::FakeGraphNotes) -> Vec<(String, String)> {
    graph
        .items
        .iter()
        .map(|item| (item.id.clone(), item.folder.clone()))
        .collect()
}

/// A message Graph created but neither moved nor removed again is moved at
/// the next pass instead of created a second time, so a mailbox that keeps
/// refusing leaves one note's message in Drafts, never one per pass.
#[test]
fn over_graph_a_message_left_in_drafts_is_moved_later_not_created_again() {
    use super::folder::fake::FakeGraphNotes;
    use super::folder::GraphNotesFolder;

    let dir = tempfile::tempdir().unwrap();
    let mac = file(&dir, "mac.json");
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let mut folder = GraphNotesFolder::new(FakeGraphNotes::default(), &mac);
    folder.api.fail_moves = true;
    folder.api.refuse_removes = true;
    let pass = |folder: &mut GraphNotesFolder<FakeGraphNotes>| {
        block_on(sync_folder(
            folder,
            &mac,
            "tum",
            &Drafts::default(),
            FROM,
            &mut |_| {},
        ))
    };
    assert!(pass(&mut folder).is_err());
    assert!(pass(&mut folder).is_err());
    assert_eq!(folder.api.items.len(), 1, "{:?}", places(&folder.api));
    assert_eq!(folder.api.items[0].folder, "drafts");

    folder.api.fail_moves = false;
    let report = pass(&mut folder).unwrap();
    assert_eq!(report.pushed, 1);
    let notes = folder.api.folders[0].id.clone();
    assert_eq!(folder.api.items.len(), 1, "{:?}", places(&folder.api));
    assert_eq!(folder.api.items[0].folder, notes);
}

/// A message left in Drafts that no longer holds the version being pushed,
/// because someone edited it there, is not moved into the notes folder: the
/// pass creates the version's message anew, and the other machine reads the
/// note as it was written.
#[test]
fn over_graph_a_message_left_in_drafts_and_altered_is_not_moved() {
    use super::folder::fake::FakeGraphNotes;
    use super::folder::GraphNotesFolder;

    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let mut folder = GraphNotesFolder::new(FakeGraphNotes::default(), &mac);
    folder.api.fail_moves = true;
    folder.api.refuse_removes = true;
    let pass = |folder: &mut GraphNotesFolder<FakeGraphNotes>, path: &Path| {
        block_on(sync_folder(
            folder,
            path,
            "tum",
            &Drafts::default(),
            FROM,
            &mut |_| {},
        ))
    };
    assert!(pass(&mut folder, &mac).is_err());
    let left = &mut folder.api.items[0];
    let Ok(Version::Note(mut note)) = wire::version(&left.raw) else {
        panic!("the left message holds a note");
    };
    note.text = "reply by Sunday".to_string();
    let json = serde_json::to_string_pretty(&Version::Note(note)).unwrap();
    let raw = String::from_utf8(left.raw.clone()).unwrap();
    let (head, _) = raw.split_once("\r\n\r\n").unwrap();
    let body = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, json);
    left.raw = format!("{head}\r\n\r\n{body}\r\n").into_bytes();

    folder.api.fail_moves = false;
    folder.api.refuse_removes = false;
    assert_eq!(pass(&mut folder, &mac).unwrap().pushed, 1);
    let notes = folder.api.folders[0].id.clone();
    let moved: Vec<Version> = folder
        .api
        .items
        .iter()
        .filter(|item| item.folder == notes)
        .map(|item| wire::version(&item.raw).unwrap())
        .collect();
    assert_eq!(moved.len(), 1, "{:?}", places(&folder.api));
    let Version::Note(note) = &moved[0] else {
        panic!("{moved:?}");
    };
    assert_eq!(note.text, "reply by Friday");
    pass(&mut folder, &home).unwrap();
    assert_eq!(texts(&home), ["reply by Friday"]);
}

/// A message left in Drafts that someone changed there in any way, here
/// by giving it a recipient while its note stays intact, is no longer the
/// one mp created: it stays in Drafts, and the pass creates the version's
/// message anew.
#[test]
fn over_graph_a_message_left_in_drafts_and_given_a_recipient_is_not_moved() {
    use super::folder::fake::FakeGraphNotes;
    use super::folder::GraphNotesFolder;

    let dir = tempfile::tempdir().unwrap();
    let mac = file(&dir, "mac.json");
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let mut folder = GraphNotesFolder::new(FakeGraphNotes::default(), &mac);
    folder.api.fail_moves = true;
    folder.api.refuse_removes = true;
    let pass = |folder: &mut GraphNotesFolder<FakeGraphNotes>| {
        block_on(sync_folder(
            folder,
            &mac,
            "tum",
            &Drafts::default(),
            FROM,
            &mut |_| {},
        ))
    };
    assert!(pass(&mut folder).is_err());
    let left = &mut folder.api.items[0];
    left.raw = [b"To: recipient@example.org\r\n".as_slice(), &left.raw].concat();
    let edited = left.id.clone();

    folder.api.fail_moves = false;
    let mut folder = GraphNotesFolder::new(folder.api, &mac);
    assert_eq!(pass(&mut folder).unwrap().pushed, 1);
    let notes = folder.api.folders[0].id.clone();
    let mut places = places(&folder.api);
    places.sort();
    assert_eq!(places.len(), 2, "{places:?}");
    assert!(
        places.contains(&(edited, "drafts".to_string())),
        "{places:?}"
    );
    assert!(places.iter().any(|(_, at)| *at == notes), "{places:?}");
}

/// A move that went through though its answer was lost keeps the message
/// in the notes folder: it is not removed as one still in Drafts, and the
/// other machine reads the note from it.
#[test]
fn over_graph_a_move_whose_answer_was_lost_keeps_the_message() {
    use super::folder::fake::FakeGraphNotes;
    use super::folder::GraphNotesFolder;

    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    let mut folder = GraphNotesFolder::new(FakeGraphNotes::default(), &mac);
    folder.api.lose_move_answers = true;
    let pass = |folder: &mut GraphNotesFolder<FakeGraphNotes>, path: &Path| {
        block_on(sync_folder(
            folder,
            path,
            "tum",
            &Drafts::default(),
            FROM,
            &mut |_| {},
        ))
    };
    let report = pass(&mut folder, &mac).unwrap();
    assert_eq!(report.pushed, 1);
    let notes = folder.api.folders[0].id.clone();
    assert_eq!(folder.api.items.len(), 1, "{:?}", places(&folder.api));
    assert_eq!(folder.api.items[0].folder, notes);

    let report = pass(&mut folder, &home).unwrap();
    assert_eq!(report.pulled, 1);
    assert_eq!(texts(&home), ["reply by Friday"]);
}

fn on_draft(id: &str) -> Target {
    Target::Mail {
        on: NoteKey::draft("tum", id),
        mailbox: None,
        from: String::new(),
        to: String::new(),
        subject: "Offer".to_string(),
    }
}

/// A note on a mirrored draft crosses under the draft's server
/// `Message-ID` and lands on the draft that carries it on the other
/// machine, whose id differs; it waits in the folder until the drafts
/// mirror imported the draft there, and an edit there comes back to the
/// draft here.
#[test]
fn a_note_on_a_mirrored_draft_crosses_to_the_same_draft() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, home) = (file(&dir, "mac.json"), file(&dir, "home.json"));
    let server = "<mp-draft.0123456789abcdef01234567.d1@tum.de>";
    let on_mac = Drafts::from_pairs([
        ("d-mac".to_string(), server.to_string()),
        (
            "d-other".to_string(),
            "<mp-draft.ffff.d2@tum.de>".to_string(),
        ),
    ]);
    let on_home = Drafts::from_pairs([("d-home".to_string(), server.to_string())]);
    write(&mac, on_draft("d-mac"), "polish the offer", NOW);
    let mut folder = FakeNotesFolder::default();

    assert_eq!(drafts_pass(&mut folder, &mac, &on_mac).0.pushed, 1);
    let (report, heard) = drafts_pass(&mut folder, &home, &Drafts::default());
    assert_eq!((report.pulled, heard), (0, 0), "the draft is not here yet");
    assert_eq!(folder.messages.len(), 1, "the note waits in the folder");

    let (report, heard) = drafts_pass(&mut folder, &home, &on_home);
    assert_eq!((report.pulled, report.pushed, heard), (1, 0, 1));
    let note = notes::load(&home).unwrap().remove(0);
    assert_eq!(note.draft_id.as_deref(), Some("d-home"));
    assert_eq!(note.text, "polish the offer");

    write(
        &home,
        on_draft("d-home"),
        "polish the offer, then send",
        LATER,
    );
    assert_eq!(drafts_pass(&mut folder, &home, &on_home).0.pushed, 1);
    let (report, _) = drafts_pass(&mut folder, &mac, &on_mac);
    assert_eq!((report.pulled, report.pushed), (1, 0));
    let note = notes::load(&mac).unwrap().remove(0);
    assert_eq!(note.draft_id.as_deref(), Some("d-mac"));
    assert_eq!(note.text, "polish the offer, then send");
    assert_eq!(folder.messages.len(), 1);
}

/// The notes folder hands its session back to the pool once its commands
/// were answered, and drops it when it is dropped with one cut off
/// mid-answer, as a notes pass under a timeout is (PERSO-415).
#[tokio::test]
async fn a_notes_folder_cut_off_mid_command_does_not_pool_its_session() {
    use crate::imap_client::fake_imap::{FakeFolder, Silence};
    use crate::imap_client::silence_tests::{config, logins_after_a_cut, server};
    let server = server();
    server.set_folders(vec![FakeFolder::empty("INBOX"), FakeFolder::empty(FOLDER)]);
    let config = config(&server);

    let mut answered = ImapNotesFolder::new(config.clone());
    answered.open().await.expect("opened");
    answered.entries().await.expect("listed");
    drop(answered);
    let logins = server.logins();
    drop(
        crate::imap_client::checkout(&config)
            .await
            .expect("a session"),
    );
    assert_eq!(server.logins(), logins, "the answered session was pooled");

    let mut cut = ImapNotesFolder::new(config.clone());
    let added = logins_after_a_cut(&server, &config, Silence::Select, async move {
        cut.open().await
    })
    .await;
    assert_eq!(added, 1, "the session cut off mid-SELECT was lent again");
}

/// A notes folder that comes back under another UIDVALIDITY when a fresh
/// session selects it again after a failed command numbers its messages
/// anew, so a handle read before the failure names no version in it: the
/// next command fails before it sends anything by UID (PERSO-418).
#[tokio::test]
async fn a_notes_command_after_a_failed_one_refuses_a_new_uidvalidity() {
    use crate::imap_client::silence_tests::{config, server};
    let version = b"Message-ID: <v1@notes.example>\r\nSubject: a note\r\n\r\nold\r\n".to_vec();
    let other = b"Message-ID: <v9@notes.example>\r\nSubject: other\r\n\r\nnew\r\n".to_vec();
    let server = server();
    server.set_mail(FOLDER, 1, vec![(1, version)]);
    let mut folder = ImapNotesFolder::new(config(&server));
    folder.open().await.expect("opened");

    server.refuse("SEARCH", Some("NO search refused"));
    folder
        .entries()
        .await
        .expect_err("the refused search fails");
    server.refuse("SEARCH", None);
    server.set_mail(FOLDER, 2, vec![(1, other)]);

    let sent = server.commands().len();
    let failed = folder
        .delete(&["1".to_string()])
        .await
        .expect_err("a UID of the old numbering is not removed");
    assert!(failed.to_string().contains("UIDVALIDITY"), "{failed:#}");
    folder
        .delete(&["1".to_string()])
        .await
        .expect_err("nor by the command after it");
    assert_eq!(removals_since(&server, sent), Vec::<String>::new());
    assert_eq!(server.contents(FOLDER).len(), 1, "the other version stays");
}

/// The `UID STORE` and `UID EXPUNGE` lines the server read from `from` on.
fn removals_since(
    server: &crate::imap_client::fake_imap::RejectingImapServer,
    from: usize,
) -> Vec<String> {
    server.commands()[from..]
        .iter()
        .filter(|line| {
            let line = line.to_ascii_uppercase();
            line.starts_with("UID STORE") || line.starts_with("UID EXPUNGE")
        })
        .cloned()
        .collect()
}

/// The same UIDVALIDITY on the fresh session's SELECT is the notes folder
/// seen before, and the command runs (PERSO-418).
#[tokio::test]
async fn a_notes_command_after_a_failed_one_runs_under_the_same_uidvalidity() {
    use crate::imap_client::silence_tests::{config, server};
    let version = b"Message-ID: <v1@notes.example>\r\nSubject: a note\r\n\r\nold\r\n".to_vec();
    let server = server();
    server.set_mail(FOLDER, 1, vec![(1, version)]);
    let mut folder = ImapNotesFolder::new(config(&server));
    folder.open().await.expect("opened");

    server.refuse("SEARCH", Some("NO search refused"));
    folder
        .entries()
        .await
        .expect_err("the refused search fails");
    server.refuse("SEARCH", None);

    let sent = server.commands().len();
    folder.delete(&["1".to_string()]).await.expect("removed");
    assert_eq!(removals_since(&server, sent).len(), 2, "STORE and EXPUNGE");
    assert!(server.contents(FOLDER).is_empty(), "the version is gone");
}
