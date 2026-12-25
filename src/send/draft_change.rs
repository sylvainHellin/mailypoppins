//! What happens when a draft is edited between its admission to the outbox and
//! its submission.
//!
//! The outbox holds the bytes of the moment the user pressed send, and the
//! draft stays a file every client, an editor and the drafts mirror may change
//! meanwhile. The row records a hash of the draft as it was sent
//! ([`draft_hash`]). A submission from the outbox compares the file with it
//! first ([`before_submission`]): a mail whose draft changed is withdrawn, and
//! its draft waits for a new approval. A draft edited while its message was
//! already on its way is kept in Drafts instead of being retired as sent
//! ([`keep_edited`]).

use std::path::Path;

use anyhow::{Context, Result};
use log::{info, warn};
use sha2::{Digest, Sha256};

use super::{attachment_anchor, draft_key, resolve_attachment_paths};
use crate::outbox::{self, OutboxRow};
use crate::store::{draft_sync, Store};
use crate::types::{EmailDraft, EmailStatus};

/// The hash of everything a recipient would notice of `draft`, as three parts
/// joined by `-`: its addresses, subject, threading, event and body; its HTML
/// companion; its attachments, file by file ([`files_hash`]).
///
/// `status:`, `id:`, `date:`, `server_message_id:` and the other keys mp keeps
/// for itself are left out, addresses are compared one by one and line endings
/// as `\n`, so neither an approval nor the drafts mirror writing the same draft
/// anew reads as an edit.
pub fn draft_hash(draft: &EmailDraft) -> String {
    let front = &draft.frontmatter;
    let mut text = Sha256::new();
    let addresses = |list: &Option<String>| {
        super::split_addresses(list.as_deref().unwrap_or_default()).join("\n")
    };
    let event = front
        .event
        .as_ref()
        .and_then(|event| serde_json::to_string(event).ok());
    for field in [
        addresses(&front.from),
        addresses(&front.to),
        addresses(&front.cc),
        addresses(&front.bcc),
        addresses(&front.reply_to),
        front.subject.trim().to_string(),
        super::reply_parent_id(draft).unwrap_or_default(),
        event.unwrap_or_default(),
        draft.body_markdown.replace("\r\n", "\n"),
    ] {
        add(&mut text, field.as_bytes());
    }
    let companion = std::fs::read(draft.path.with_extension("html"))
        .map(|html| hex(Sha256::digest(html)))
        .unwrap_or_default();
    format!("{}-{companion}-{}", hex(text.finalize()), files_hash(draft))
}

/// The files `draft` attaches, in order and joined by `,`, each as
/// `<name>.<content>.<folder>` in hashes: its file name, its content
/// ([`transferred_content`]), empty when it cannot be read, and the name of the
/// folder entry it came from, empty for a file named itself.
///
/// The files are named, not the entries: the drafts mirror brings a folder back
/// as the files in it, and a file under another path.
fn files_hash(draft: &EmailDraft) -> String {
    let anchor = attachment_anchor(draft);
    let name_hash = |path: &Path| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        hex(&Sha256::digest(name.as_bytes())[..8])
    };
    let mut files = Vec::new();
    for entry in draft.frontmatter.attachments.iter().flatten() {
        let Ok(paths) = resolve_attachment_paths(std::slice::from_ref(entry), anchor) else {
            // An empty entry, with which no draft is sent.
            files.push("..".to_string());
            continue;
        };
        for path in paths {
            let named = Path::new(entry.trim()).file_name() == path.file_name();
            let folder = match path.parent() {
                Some(folder) if !named => name_hash(folder),
                _ => String::new(),
            };
            let content = std::fs::read(&path)
                .map(|bytes| hex(Sha256::digest(transferred_content(&bytes))))
                .unwrap_or_default();
            files.push(format!("{}.{content}.{folder}", name_hash(&path)));
        }
    }
    files.join(",")
}

/// The content of an attachment without what a transfer does to a part sent as
/// text: lettre sends an ASCII file as `7bit` or quoted-printable, which turns
/// its line ends into CRLF and ends it with one, so a `.txt` or a `.csv` comes
/// back from the drafts mirror with those line ends. Line ends are no content
/// anyone approves; every other byte counts.
pub(crate) fn transferred_content(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for (at, byte) in bytes.iter().enumerate() {
        if *byte != b'\r' || bytes.get(at + 1) != Some(&b'\n') {
            out.push(*byte);
        }
    }
    while out.last() == Some(&b'\n') {
        out.pop();
    }
    out
}

/// Whether the files `now` are those of the message, `sent`, both from
/// [`files_hash`]. A file that cannot be read now says nothing about its
/// content, the message having its own copy, and stands for the file or the
/// folder of its name; every other file is still compared.
fn same_files(now: &str, sent: &str) -> bool {
    let parse = |files: &str| -> Option<Vec<[String; 3]>> {
        let files = files.split(',').filter(|file| !file.is_empty());
        files
            .map(|file| {
                let fields: Vec<String> = file.split('.').map(str::to_string).collect();
                fields.try_into().ok()
            })
            .collect()
    };
    let (Some(now), Some(sent)) = (parse(now), parse(sent)) else {
        return false;
    };
    let mut sent = sent.iter().peekable();
    for [name, content, _] in &now {
        let Some([sent_name, sent_content, folder]) = sent.next() else {
            return false;
        };
        if name == sent_name {
            if content != sent_content && !content.is_empty() && !sent_content.is_empty() {
                return false;
            }
        } else if content.is_empty() && name == folder {
            while sent.next_if(|[_, _, next]| next == folder).is_some() {}
        } else {
            return false;
        }
    }
    sent.next().is_none()
}

/// Hash `field` with its length, so two neighbours never run together.
fn add(hasher: &mut Sha256, field: &[u8]) {
    hasher.update((field.len() as u64).to_le_bytes());
    hasher.update(field);
}

fn hex(digest: impl AsRef<[u8]>) -> String {
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `draft` still says what the message recorded as `sent` said.
///
/// A draft marked sent, which a delivery to some of its recipients does, lost
/// its companion to that mark ([`crate::draft::mark_draft_sent`]).
fn is_same(draft: &EmailDraft, sent: &str) -> bool {
    let now = draft_hash(draft);
    let (now, sent): (Vec<&str>, Vec<&str>) = (now.split('-').collect(), sent.split('-').collect());
    let ([text, companion, files], [sent_text, sent_companion, sent_files]) =
        (now.as_slice(), sent.as_slice())
    else {
        return false;
    };
    let marked = draft.frontmatter.status == EmailStatus::Sent && companion.is_empty();
    text == sent_text && (companion == sent_companion || marked) && same_files(files, sent_files)
}

/// A draft as it stood when its undo-send countdown began.
#[derive(Debug, Clone)]
pub(crate) struct Admitted {
    hash: String,
    status: EmailStatus,
}

impl Admitted {
    pub(crate) fn of(draft: &EmailDraft) -> Admitted {
        Admitted {
            hash: draft_hash(draft),
            status: draft.frontmatter.status.clone(),
        }
    }

    /// Refuse the send of `draft` when it was edited or lost its approval
    /// during the countdown, and take the approval of an edited one back: the
    /// user pressed send on another text.
    pub(crate) fn check(&self, draft: &EmailDraft) -> Result<()> {
        if is_same(draft, &self.hash) && draft.frontmatter.status == self.status {
            return Ok(());
        }
        if draft.frontmatter.status == EmailStatus::Approved {
            crate::draft::mark_as_draft(&draft.path)?;
        }
        anyhow::bail!(
            "not sent, because the draft was edited during the countdown; it is in Drafts \
             without its approval, and approving and sending it again sends the new text"
        )
    }
}

/// What a submission from the outbox does with a row, once its draft was
/// compared with the message ([`before_submission`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Gate {
    /// The draft says what the message says, or the comparison does not apply.
    Submit,
    /// The row keeps waiting: its draft could not be read or unapproved.
    Hold,
    /// The draft changed, and the row was withdrawn unsent.
    Withdrawn,
}

/// Compare the draft in `drafts` that `row` was built from with the message,
/// before the row is submitted, and withdraw the row when it changed: its draft
/// loses its approval first, so no crash between the two can leave the new text
/// approved. Called with the row's send slot held.
///
/// A draft whose file is gone is no edit, and neither is any row
/// [`OutboxRow::withdrawable_hash`] leaves out.
pub(crate) fn before_submission(drafts: &Path, store: &Store, row: &OutboxRow, now: i64) -> Gate {
    let key = row.envelope.as_ref().and_then(|e| e.draft_key.as_deref());
    let (Some(sent), Some(key)) = (row.withdrawable_hash(), key) else {
        return Gate::Submit;
    };
    let found = match drafts_of(drafts, key) {
        Ok(found) => found,
        Err(e) => return hold(store, row, &format!("its draft cannot be read: {e:#}")),
    };
    // Another machine may have sent it: the next listing without the copy
    // parks the row ([`outbox::park_left_drafts`]), one with it lets it go.
    let left = found.iter().any(|draft| {
        let id = draft.frontmatter.id.as_deref();
        id.is_some_and(|id| draft_sync::copy_is_absent(store, &row.account, id).unwrap_or(true))
    });
    if left {
        let reason = "its draft is no longer in the server's Drafts folder, which the next sync \
                      confirms";
        return hold(store, row, reason);
    }
    if found.is_empty() || found.iter().any(|draft| is_same(draft, sent)) {
        return Gate::Submit;
    }
    for draft in &found {
        if draft.frontmatter.status != EmailStatus::Approved {
            continue;
        }
        if let Err(e) = crate::draft::mark_as_draft(&draft.path) {
            return hold(
                store,
                row,
                &format!("its draft changed and its approval could not be taken back: {e:#}"),
            );
        }
    }
    match outbox::withdraw(store, row, now) {
        Ok(true) => Gate::Withdrawn,
        Ok(false) => Gate::Hold,
        Err(e) => {
            warn!("[outbox] could not withdraw row {}: {e:#}", row.id);
            Gate::Hold
        }
    }
}

fn hold(store: &Store, row: &OutboxRow, reason: &str) -> Gate {
    warn!("[outbox] row {} waits: {reason}", row.id);
    if let Err(e) = outbox::note_waiting(store, row.id, &format!("not sent yet, {reason}")) {
        warn!("[outbox] could not record why row {} waits: {e:#}", row.id);
    }
    Gate::Hold
}

/// The draft files in `drafts` a send was admitted under `key`
/// ([`draft_key`]): the file at the path of a `path:` key, else every file
/// whose frontmatter `id:` matches. An error when a file under the key does not
/// parse, a half-typed one among them.
fn drafts_of(drafts: &Path, key: &str) -> Result<Vec<EmailDraft>> {
    if let Some(path) = key.strip_prefix("path:") {
        return Ok(read_if_there(Path::new(path))?.into_iter().collect());
    }
    // A message built from no draft, an invitation among them, is kept under a
    // key of its own.
    if !key.starts_with("id:") {
        return Ok(Vec::new());
    }
    let entries = match std::fs::read_dir(drafts) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", drafts.display())),
    };
    let mut found = Vec::new();
    let mut broken = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !(path.is_file() && path.extension().is_some_and(|ext| ext == "md")) {
            continue;
        }
        match read_if_there(&path) {
            Ok(Some(draft)) if draft_key(&draft) == key => found.push(draft),
            Ok(_) => {}
            Err(e) if names_the_id(&path, key) => broken = Some(e),
            Err(_) => {}
        }
    }
    match broken {
        Some(e) if found.is_empty() => Err(e),
        _ => Ok(found),
    }
}

fn read_if_there(path: &Path) -> Result<Option<EmailDraft>> {
    if !path.is_file() {
        return Ok(None);
    }
    crate::draft::parse_email_draft(path)
        .map(Some)
        .with_context(|| format!("reading {}", path.display()))
}

/// Whether a file that does not parse has an `id:` line naming the draft of
/// `key`, or cannot be read at all.
fn names_the_id(path: &Path, key: &str) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        return true;
    };
    let id = key.strip_prefix("id:").unwrap_or(key);
    String::from_utf8_lossy(&bytes).lines().any(|line| {
        line.strip_prefix("id:")
            .is_some_and(|value| value.trim().trim_matches(['"', '\'']) == id)
    })
}

/// Keep the draft at `path` in Drafts when it was edited since the message
/// recorded as `sent` was built, and answer whether it was: the edited file
/// becomes an unapproved draft of its own, and a copy in `drafts/.retired/`
/// stands for the draft that was sent
/// ([`crate::draft::keep_edited_draft`]).
///
/// A file that no longer parses was edited too. It is left as it is when it
/// cannot be rewritten: nothing sends it in that state.
pub(crate) fn keep_edited(path: &Path, sent: Option<&str>) -> bool {
    let Some(sent) = sent else {
        return false;
    };
    match read_if_there(path) {
        Ok(None) => return false,
        Ok(Some(draft)) if is_same(&draft, sent) => return false,
        Ok(Some(_)) | Err(_) => {}
    }
    match crate::draft::keep_edited_draft(path, &crate::store::drafts::new_id()) {
        Ok(()) => info!(
            "[outbox] {} was edited after its message was built; the edited draft stays",
            path.display()
        ),
        Err(e) => warn!(
            "[outbox] {} was edited after its message was built and could not be unapproved: {e:#}",
            path.display()
        ),
    }
    true
}
