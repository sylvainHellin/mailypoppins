//! The notes on mail between two machines (PERSO-373): each account keeps
//! its notes in a folder of its own server, one message per version of a
//! note, which every machine's daemon merges with its `notes.json` at each
//! sync ([`crate::daemon::notes::sync_account`]).
//!
//! The folder is [`FOLDER`], at the top level of the account's server, or
//! under Proton Bridge's `Folders`, where Bridge keeps every folder of the
//! user's ([`folder`]). It is no mailbox: the catalogue ignores it and a
//! search across every folder leaves it out, so no client lists, shows or
//! searches it. Outlook does not show it either: Graph creates it hidden,
//! and on an Exchange account read over IMAP with an `[accounts.ews]` table
//! the pass reaches it through EWS alone, hidden, since Exchange's IMAP
//! does not see a hidden folder ([`ews`]).
//!
//! A note crosses under its account's name, which must therefore be the same
//! in both machines' `config.toml`, and a note on a draft under the draft's
//! server `Message-ID` ([`Drafts`]), since the drafts mirror may import a
//! draft under another id.

pub mod ews;
pub mod folder;
pub mod wire;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::Result;
use log::warn;

use crate::config::AccountConfig;
use crate::daemon::notes::{self, NoteKey, Publish, Stamp, Version};
use folder::{Entry, NotesFolder};

/// The name of every account's notes folder.
pub const FOLDER: &str = "Mailypoppins Notes";

/// Whether the server folder `name`, whose hierarchy delimiter is
/// `delimiter`, is a notes folder: [`FOLDER`] at any depth.
pub fn is_notes_folder(name: &str, delimiter: Option<&str>) -> bool {
    let last = match delimiter {
        Some(delimiter) if !delimiter.is_empty() => name.rsplit(delimiter).next(),
        _ => Some(name),
    };
    last == Some(FOLDER)
}

/// Whether `account`'s notes sync: `[accounts.notes] sync`, on by default.
pub fn enabled(account: &AccountConfig) -> bool {
    account.notes.sync
}

/// What one pass did to the folder and the file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Versions read from the folder because they beat the file's.
    pub pulled: usize,
    /// Versions of the file appended to the folder.
    pub pushed: usize,
    /// Messages removed from the folder: versions a later one replaced.
    pub removed: usize,
}

/// Bring `account`'s notes in the file at `path` and the folder to the same
/// versions: read the newest version of each note the folder holds that
/// beats the file's, merge them ([`notes::sync_account`], which tells
/// `publish` when the list changed), append each version of the file the
/// folder lacks, then remove the messages a later version replaced. `from`
/// is the account's address, the domain of each `Message-ID`. A version
/// the folder lacks goes up whether the folder never held it or lost it:
/// only a tombstone clears a note, and tombstones stay for good.
///
/// A note on a draft crosses under the draft's server `Message-ID`, which
/// `drafts` maps to the draft's id on each machine; a note on a draft with
/// none stays on this machine, and one the other machine wrote waits in the
/// folder until the drafts mirror imported its draft here. A message that
/// names no note's version, or whose body does not hold the version its
/// `Message-ID` names, is passed over and left alone: a message is removed
/// only once read as the version it names, and only once the copy the
/// folder keeps of its note was read as that version in the same pass or
/// appended by it; when no copy of the file's version reads, it goes up
/// again. A read the server refuses ends the pass after the
/// merge, before it writes to the folder.
pub async fn sync_folder(
    folder: &mut impl NotesFolder,
    path: &Path,
    account: &str,
    drafts: &Drafts,
    from: &str,
    publish: Publish<'_>,
) -> Result<Report> {
    let mut report = Report::default();
    folder.open().await?;
    let entries = folder.entries().await?;
    let mut held: HashMap<String, Vec<(Stamp, Entry)>> = HashMap::new();
    for entry in entries {
        if let Some(head) = wire::head(&entry.message_id) {
            held.entry(head.id).or_default().push((head.stamp, entry));
        }
    }
    for versions in held.values_mut() {
        versions.sort_by(|a, b| b.0.cmp(&a.0));
    }

    let local: HashMap<String, Stamp> = notes::versions(path, account)?
        .iter()
        .map(|v| (v.id().to_string(), v.stamp()))
        .collect();
    let (mut read, mut unreadable) = (HashSet::new(), HashSet::new());
    let mut refused = None;
    let mut remote = Vec::new();
    for (id, versions) in &held {
        let ours = local.get(id);
        for (stamp, entry) in versions {
            if ours.is_some_and(|ours| ours >= stamp) {
                break;
            }
            match read_version(folder, entry, id, stamp, account).await {
                Ok(Some(version)) => {
                    read.insert(entry.handle.clone());
                    remote.extend(drafts.incoming(&version));
                    break;
                }
                Ok(None) => {
                    unreadable.insert(entry.handle.clone());
                }
                Err(e) => {
                    unreadable.insert(entry.handle.clone());
                    refused.get_or_insert(e);
                }
            }
        }
    }
    // Before any message of a note goes, the copy the folder keeps of it must
    // be one read as its version in this pass, a single copy at the file's
    // own version as much as one of several: the newest copies are read in
    // order until one is; when none is, the next version down is the
    // folder's, and the file's version goes up again if it beats that. A
    // note with one message and nothing under it loses none, so it is not
    // read.
    for (id, versions) in &held {
        while let Some((top, _)) = versions
            .iter()
            .find(|(_, entry)| !unreadable.contains(&entry.handle))
        {
            let left = versions
                .iter()
                .filter(|(_, entry)| !unreadable.contains(&entry.handle))
                .count();
            let copies: Vec<&Entry> = versions
                .iter()
                .filter(|(stamp, entry)| stamp == top && !unreadable.contains(&entry.handle))
                .map(|(_, entry)| entry)
                .collect();
            if left < 2 || copies.iter().any(|entry| read.contains(&entry.handle)) {
                break;
            }
            let mut found = false;
            for entry in copies {
                match read_version(folder, entry, id, top, account).await {
                    Ok(Some(_)) => {
                        read.insert(entry.handle.clone());
                        found = true;
                        break;
                    }
                    Ok(None) => {
                        unreadable.insert(entry.handle.clone());
                    }
                    Err(e) => {
                        unreadable.insert(entry.handle.clone());
                        refused.get_or_insert(e);
                    }
                }
            }
            if found || refused.is_some() {
                break;
            }
        }
    }
    // The version the folder holds of each note: its newest message not found
    // unreadable, or none at all when it holds only such messages.
    let none = Stamp {
        clock: notes::Clock { ms: i64::MIN, n: 0 },
        cleared: false,
        fingerprint: String::new(),
    };
    let best: HashMap<String, Stamp> = held
        .iter()
        .map(|(id, versions)| {
            let readable = versions
                .iter()
                .find(|(_, entry)| !unreadable.contains(&entry.handle));
            (
                id.clone(),
                readable.map_or(none.clone(), |(stamp, _)| stamp.clone()),
            )
        })
        .collect();
    report.pulled = remote.len();
    notes::sync_account(path, account, &remote, publish).map_err(file_error)?;
    // A read the server refused may have left the folder half known: the
    // pass writes nothing to it, and the next one reads it again.
    if let Some(e) = refused {
        return Err(e.context("reading the notes folder; this pass writes nothing to it"));
    }

    let merged = notes::versions(path, account)?;
    let mut appended: HashMap<String, Stamp> = HashMap::new();
    let mut pushed = Ok(());
    for version in &merged {
        let Some(version) = drafts.outgoing(version) else {
            continue;
        };
        if best
            .get(version.id())
            .is_none_or(|best| *best < version.stamp())
        {
            pushed = folder.append(&wire::message(&version, from)).await;
            if pushed.is_err() {
                break;
            }
            appended.insert(version.id().to_string(), version.stamp());
        }
    }
    report.pushed = appended.len();
    pushed?;

    // Each message older than the version the folder now keeps of its note,
    // and a second copy of that version, go, once read as the version they
    // name, and only while the copy kept was read in this pass or appended.
    let mut superseded = Vec::new();
    for (id, versions) in &held {
        let keep = appended.get(id).unwrap_or(&best[id]);
        let confirmed = appended.contains_key(id)
            || versions
                .iter()
                .any(|(stamp, entry)| stamp == keep && read.contains(&entry.handle));
        if !confirmed {
            continue;
        }
        let mut kept = appended.contains_key(id);
        for (stamp, entry) in versions {
            if unreadable.contains(&entry.handle) {
                continue;
            }
            let replaced = stamp < keep || (stamp == keep && kept);
            kept |= stamp == keep;
            if !replaced {
                continue;
            }
            if !read.contains(&entry.handle)
                && read_version(folder, entry, id, stamp, account)
                    .await?
                    .is_none()
            {
                continue;
            }
            superseded.push(entry.handle.clone());
        }
    }
    folder.delete(&superseded).await?;
    report.removed = superseded.len();
    Ok(report)
}

fn file_error(e: notes::NotesError) -> anyhow::Error {
    match e {
        notes::NotesError::Refused(why) => anyhow::anyhow!(why),
        notes::NotesError::File(e) => e,
    }
}

/// The version `entry` holds, when it is the one its `Message-ID` names and
/// a version of `account`'s; `None` when the message is gone or holds
/// something else, which is logged. An error is a read the server refused.
async fn read_version(
    folder: &mut impl NotesFolder,
    entry: &Entry,
    id: &str,
    stamp: &Stamp,
    account: &str,
) -> Result<Option<Version>> {
    let Some(raw) = folder.fetch(&entry.handle).await? else {
        return Ok(None);
    };
    let version = match wire::version(&raw) {
        Ok(version) => version,
        Err(e) => {
            warn!("[notes] {account}: a message of note {id} holds no version: {e:#}");
            return Ok(None);
        }
    };
    if version.id() != id || version.stamp() != *stamp || version.account() != account {
        warn!("[notes] {account}: a message of note {id} holds another version than it names");
        return Ok(None);
    }
    Ok(Some(version))
}

/// The drafts a note on a draft crosses under: each mirrored draft of an
/// account by its id here and its server `Message-ID`, which names the same
/// draft on both machines while its id may differ.
#[derive(Clone, Debug, Default)]
pub struct Drafts(Vec<(String, String)>);

impl Drafts {
    /// `account`'s drafts that carry a server `Message-ID`; none on an
    /// account that does not mirror its drafts.
    pub fn of(account: &AccountConfig) -> Drafts {
        if !crate::draft_mirror::mirror_enabled(account) {
            return Drafts::default();
        }
        Drafts::from_pairs(
            crate::draft_mirror::local_drafts(&account.name)
                .into_iter()
                .filter(|draft| draft.pushable())
                .filter_map(|draft| Some((draft.id, draft.draft.frontmatter.server_message_id?))),
        )
    }

    /// The drafts `pairs` names as `(id, server Message-ID)`.
    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, String)>) -> Drafts {
        Drafts(
            pairs
                .into_iter()
                .map(|(id, mid)| {
                    let bare = crate::draft_mirror::folder::bare_message_id(&mid).to_string();
                    (id, bare)
                })
                .collect(),
        )
    }

    /// `version` as the folder holds it: a note on a draft names the draft
    /// by its server `Message-ID`; `None` for a note on a draft that has
    /// none, which stays on this machine.
    fn outgoing(&self, version: &Version) -> Option<Version> {
        self.rekey(version, |drafts, id| {
            drafts
                .0
                .iter()
                .find(|(local, _)| local == id)
                .map(|(_, mid)| mid.clone())
        })
    }

    /// `version` as this machine holds it: a note on a draft names the
    /// draft by its id here; `None` while no draft here carries the server
    /// `Message-ID` it names, which the drafts mirror has yet to import.
    fn incoming(&self, version: &Version) -> Option<Version> {
        self.rekey(version, |drafts, mid| {
            let bare = crate::draft_mirror::folder::bare_message_id(mid);
            drafts
                .0
                .iter()
                .find(|(_, held)| held == bare)
                .map(|(id, _)| id.clone())
        })
    }

    fn rekey(
        &self,
        version: &Version,
        to: impl Fn(&Drafts, &str) -> Option<String>,
    ) -> Option<Version> {
        let Version::Note(note) = version else {
            return Some(version.clone());
        };
        let Some(NoteKey::Draft { account, id }) = &note.on else {
            return Some(version.clone());
        };
        let mut note = note.clone();
        note.on = Some(NoteKey::draft(account, &to(self, id)?));
        Some(Version::Note(note))
    }
}

/// Sync `account`'s notes with its notes folder over IMAP or Graph, the pass
/// the daemon runs after every sync; nothing on an account that does not
/// sync its notes.
pub async fn sync_account(account: &AccountConfig) -> Result<Report> {
    if !enabled(account) {
        return Ok(Report::default());
    }
    let mut publish = notes::listener();
    let path = notes::path();
    let (name, from) = (&account.name, &account.default_from);
    let drafts = Drafts::of(account);
    match crate::ops::Backend::resolve(account)? {
        crate::ops::Backend::Imap(_) if account.ews.is_some() => {
            let mut folder = ews::EwsNotesFolder::of(account)?;
            sync_folder(&mut folder, &path, name, &drafts, from, &mut publish).await
        }
        crate::ops::Backend::Imap(imap) => {
            let mut folder = folder::ImapNotesFolder::new(*imap);
            sync_folder(&mut folder, &path, name, &drafts, from, &mut publish).await
        }
        crate::ops::Backend::Graph(graph) => {
            let mut folder =
                folder::GraphNotesFolder::new(folder::LiveGraphNotes::new(*graph), &path);
            sync_folder(&mut folder, &path, name, &drafts, from, &mut publish).await
        }
    }
}

#[cfg(test)]
mod tests;
