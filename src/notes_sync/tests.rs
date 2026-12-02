use std::path::{Path, PathBuf};

use futures::executor::block_on;

use super::folder::fake::FakeNotesFolder;
use super::folder::{ImapNotesFolder, NotesFolder};
use super::*;
use crate::daemon::notes::{Content, Key, Target};
use mp_protocol::note::Note;

const FROM: &str = "Sylvain <sylvain@tum.de>";
const NOW: &str = "2026-11-16T09:30:00Z";
const LATER: &str = "2026-11-16T10:05:00Z";
const MUCH_LATER: &str = "2027-01-20T10:00:00Z";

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
    let content = Content {
        preset: None,
        text: Some(text.to_string()),
    };
    notes::set(path, &[target], &content, now, &mut |_| {})
        .unwrap()
        .remove(0)
}

fn pass(folder: &mut FakeNotesFolder, path: &Path, now: &str) -> (Report, usize) {
    let mut heard = 0;
    let report = block_on(sync_folder(folder, path, "tum", FROM, now, &mut |_| {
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
    let (report, heard) = pass(&mut folder, &path, NOW);
    assert_eq!(
        (report.pushed, report.pulled, report.removed, heard),
        (1, 0, 0, 0)
    );
    assert_eq!(folder.messages.len(), 1);
    let ids = folder.message_ids();
    assert!(ids[0].starts_with("<mp-note."), "{ids:?}");
    assert!(ids[0].ends_with("@tum.de>"), "{ids:?}");

    let (report, heard) = pass(&mut folder, &path, NOW);
    assert_eq!(report, Report::default());
    assert_eq!(heard, 0);
    assert!(folder.fetched.is_empty(), "nothing newer was read");
}

/// Two machines share one folder: a note written on one reaches the other,
/// which publishes the list once; an edit there replaces the message of the
/// earlier version and comes back; a clear on the first removes the note on
/// both and leaves one tombstone message.
#[test]
fn two_machines_converge_through_one_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (mac, server) = (file(&dir, "mac.json"), file(&dir, "server.json"));
    let mut folder = FakeNotesFolder::default();

    let note = write(&mac, on_message("a@tum.de"), "reply by Friday", NOW);
    pass(&mut folder, &mac, NOW);
    let (report, heard) = pass(&mut folder, &server, NOW);
    assert_eq!((report.pulled, report.pushed, heard), (1, 0, 1));
    assert_eq!(texts(&server), ["reply by Friday"]);
    assert_eq!(notes::load(&server).unwrap()[0].id, note.id);

    write(&server, on_message("a@tum.de"), "reply by Monday", LATER);
    let (report, _) = pass(&mut folder, &server, LATER);
    assert_eq!((report.pushed, report.removed), (1, 1));
    assert_eq!(folder.messages.len(), 1, "only the latest version stays");
    let (report, heard) = pass(&mut folder, &mac, LATER);
    assert_eq!((report.pulled, heard), (1, 1));
    assert_eq!(texts(&mac), ["reply by Monday"]);

    notes::clear(&mac, &Key::Id(note.id.clone()), LATER, &mut |_| {}).unwrap();
    pass(&mut folder, &mac, LATER);
    let ids = folder.message_ids();
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert!(wire::head(&ids[0]).unwrap().stamp.cleared);
    let (_, heard) = pass(&mut folder, &server, LATER);
    assert_eq!(heard, 1);
    assert!(texts(&server).is_empty());

    let (report, _) = pass(&mut folder, &server, MUCH_LATER);
    assert_eq!(report.removed, 1, "the tombstone is pruned after 30 days");
    assert!(folder.messages.is_empty());
}

/// Each pass reads only the versions that beat the file's: an older version
/// in the folder is removed unread, and so is a tombstone past 30 days.
#[test]
fn only_newer_versions_are_read_and_stale_ones_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "notes.json");
    let note = write(&path, on_message("a@tum.de"), "new", LATER);
    let mut older = notes::versions(&path, "tum").unwrap().remove(0);
    if let Version::Note(stored) = &mut older {
        stored.text = "old".to_string();
        stored.updated = NOW.to_string();
    }
    let stale = Version::Cleared(notes::Tombstone {
        id: "c0000001".to_string(),
        account: "tum".to_string(),
        cleared: NOW.to_string(),
    });
    let mut folder = FakeNotesFolder::default();
    folder.put(wire::message(&older, FROM));
    folder.put(wire::message(&stale, FROM));
    let (report, heard) = pass(&mut folder, &path, MUCH_LATER);
    assert_eq!((report.pulled, report.pushed, report.removed), (0, 1, 2));
    assert_eq!(heard, 0);
    assert!(folder.fetched.is_empty(), "{:?}", folder.fetched);
    assert_eq!(texts(&path), ["new"]);
    let heads: Vec<_> = folder
        .message_ids()
        .iter()
        .map(|id| wire::head(id).unwrap())
        .collect();
    assert_eq!(heads.len(), 1);
    assert_eq!(heads[0].id, note.id);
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
    let (report, heard) = pass(&mut folder, &path, LATER);
    assert_eq!((report.pulled, report.removed, heard), (0, 0, 0));
    assert!(texts(&path).is_empty());
    assert_eq!(folder.messages.len(), 2);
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
            FROM,
            NOW,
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
