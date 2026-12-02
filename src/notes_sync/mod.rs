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
//! and on an Exchange account read over IMAP, EWS hides it ([`hide`]). A note crosses under its account's
//! name, which must therefore be the same in both machines' `config.toml`.

pub mod folder;
pub mod hide;
pub mod wire;

use std::collections::HashMap;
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
    /// Messages removed from the folder: versions a later one replaced, and
    /// tombstones past [`notes::TOMBSTONE_DAYS`].
    pub removed: usize,
}

/// Bring `account`'s notes in the file at `path` and the folder to the same
/// versions: read each version the folder holds that beats the file's,
/// merge them ([`notes::sync_account`], which tells `publish` when the list
/// changed), append each version of the file the folder lacks, then remove
/// the messages a later version replaced. `from` is the account's address,
/// the domain of each `Message-ID`; `now` is RFC 3339.
///
/// A note on a draft stays on this machine. A message that names no note's
/// version, or whose body does not hold the version its `Message-ID` names,
/// is left alone.
pub async fn sync_folder(
    folder: &mut impl NotesFolder,
    path: &Path,
    account: &str,
    from: &str,
    now: &str,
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

    let cutoff = notes::instant(now).saturating_sub(notes::TOMBSTONE_DAYS * 24 * 60 * 60);
    let expired = |stamp: &Stamp| stamp.cleared && stamp.at < cutoff;
    let local: HashMap<String, Stamp> = notes::versions(path, account)?
        .iter()
        .map(|v| (v.id().to_string(), v.stamp()))
        .collect();
    let mut remote = Vec::new();
    for (id, versions) in &held {
        let (stamp, entry) = &versions[0];
        if expired(stamp) || local.get(id).is_some_and(|ours| ours >= stamp) {
            continue;
        }
        match read_version(folder, entry, id, stamp, account).await {
            Ok(Some(version)) => remote.push(version),
            Ok(None) => {}
            Err(e) => warn!("[notes] {account}: the folder's version of note {id}: {e:#}"),
        }
    }
    report.pulled = remote.len();
    notes::sync_account(path, account, &remote, now, publish).map_err(|e| match e {
        notes::NotesError::Refused(why) => anyhow::anyhow!(why),
        notes::NotesError::File(e) => e,
    })?;

    let mut gone: Vec<String> = Vec::new();
    let merged = notes::versions(path, account)?;
    for (id, versions) in &held {
        if merged.iter().any(|v| v.id() == id) {
            continue;
        }
        let (best, _) = &versions[0];
        for (stamp, entry) in versions {
            if stamp < best || expired(stamp) {
                gone.push(entry.handle.clone());
            }
        }
    }
    for version in merged {
        if on_draft(&version) {
            continue;
        }
        let best = held.get(version.id()).map(|versions| &versions[0].0);
        if best.is_none_or(|best| *best < version.stamp()) {
            folder.append(&wire::message(&version, from)).await?;
            report.pushed += 1;
            if let Some(versions) = held.get(version.id()) {
                gone.extend(versions.iter().map(|(_, entry)| entry.handle.clone()));
            }
        } else if let Some(versions) = held.get(version.id()) {
            gone.extend(versions[1..].iter().map(|(_, entry)| entry.handle.clone()));
        }
    }
    gone.sort();
    gone.dedup();
    folder.delete(&gone).await?;
    report.removed = gone.len();
    Ok(report)
}

/// The version `entry` holds, when it is the one its `Message-ID` names and
/// a version of `account`'s.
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
    let version = wire::version(&raw)?;
    if version.id() != id || version.stamp() != *stamp || version.account() != account {
        anyhow::bail!("its body holds another version than its Message-ID names");
    }
    Ok(Some(version))
}

/// Whether `version` is a note on a draft, which stays on this machine.
fn on_draft(version: &Version) -> bool {
    matches!(version, Version::Note(note) if matches!(note.on, Some(NoteKey::Draft { .. })))
}

/// Sync `account`'s notes with its notes folder over IMAP or Graph, the pass
/// the daemon runs after every sync; nothing on an account that does not
/// sync its notes.
pub async fn sync_account(account: &AccountConfig) -> Result<Report> {
    if !enabled(account) {
        return Ok(Report::default());
    }
    let mut publish = notes::listener();
    let (path, now) = (notes::path(), notes::now());
    let (name, from) = (&account.name, &account.default_from);
    match crate::ops::Backend::resolve(account)? {
        crate::ops::Backend::Imap(imap) => {
            let mut folder = folder::ImapNotesFolder::new(*imap);
            let report = sync_folder(&mut folder, &path, name, from, &now, &mut publish).await?;
            hide::ensure(account).await;
            Ok(report)
        }
        crate::ops::Backend::Graph(graph) => {
            let mut folder = folder::GraphNotesFolder::new(folder::LiveGraphNotes::new(*graph));
            sync_folder(&mut folder, &path, name, from, &now, &mut publish).await
        }
    }
}

#[cfg(test)]
mod tests;
