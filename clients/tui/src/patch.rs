//! The daemon's `list.patch` and `conversation.patch` events, folded into the
//! list the TUI holds (T3, `docs/daemon-protocol.md`).
//!
//! Without them every flag, read, move, archive, delete or sync of the open
//! mailbox read its whole list again: the flat list through
//! `message.list_stream`, a conversation list through
//! `message.list_conversations` and one `message.thread` per expanded
//! conversation. A patch carries the change itself, so the list is edited in
//! place and nothing is read.
//!
//! Some daemon changes still publish no patch, so a client may lean on them
//! only when the daemon says every change of the list does: the optional
//! capabilities [`LIST_PATCH_COMPLETE`] (the flat list, the desktop's name)
//! and [`CONVERSATION_PATCH_COMPLETE`] (the conversation list, proposed here),
//! asked for at the handshake and read back from the bootstrap. A daemon that
//! names neither leaves every event on the path it took before: the patches
//! are ignored and the list is read again as it was.
//!
//! What still reads the list again with a capability on: a `reset` or an op
//! this build does not know, a patch whose result disagrees with the daemon's
//! `total` or that names a row it cannot place, an overflow re-bootstrap, a
//! rolled back mutation, and the events no patch covers (`note.changed`,
//! `draft.changed`, the Drafts mailbox).
//!
//! A patch that arrives while a read of the list is in flight is logged and
//! replayed over the answer when it lands, as the desktop does: the read may
//! predate the change, and the ops are idempotent. Past [`LOG_CAP`] entries the
//! log is dropped and the list read again.

use std::collections::HashSet;

use mp_core::selector::{Selector, DRAFTS_MAILBOX};
use mp_protocol::listing::{
    ConversationPatch, ConversationPatchOp, ListPatch, ListPatchOp, ListRow, MessageFlags,
    MessageListRow,
};

use crate::app::{
    entry_from_conversation, entry_from_row, status_for_mailbox, App, ConvRole, EmailEntry,
    MessageRef,
};

/// The optional capability a daemon names when every change of a flat list
/// publishes a `list.patch` (the desktop's name, findings F5).
pub const LIST_PATCH_COMPLETE: &str = "list.patch.complete";

/// The optional capability a daemon names when every change of a conversation
/// list publishes a `conversation.patch` (proposed by T3).
pub const CONVERSATION_PATCH_COMPLETE: &str = "conversation.patch.complete";

/// What the TUI asks for as optional at its handshake.
pub const OPTIONAL_CAPABILITIES: &[&str] = &[LIST_PATCH_COMPLETE, CONVERSATION_PATCH_COMPLETE];

/// How many patches a read in flight may collect before the log is dropped
/// and the list read again, the desktop's bound.
pub const LOG_CAP: usize = 64;

/// What folding a patch did to the held list.
#[derive(Debug, PartialEq, Eq)]
pub enum Folded {
    /// The list is edited and matches the daemon's.
    Applied,
    /// The list cannot be trusted any more and must be read again.
    Reread,
}

/// What folding a conversation patch did, and the conversations whose
/// members must be read again because the list had them expanded.
#[derive(Debug, PartialEq, Eq)]
pub struct ConvFolded {
    pub folded: Folded,
    pub expand: Vec<(String, MessageRef)>,
}

/// The store's sort stamp of an entry's `date_sort`: the UTC seconds the
/// `Date:` header names, `0` when it names none.
///
/// [`entry_from_row`] derives `date_sort` with the RFC 2822 parse the ingest
/// derives the store's stamp with, so the two agree on every dated row.
pub fn sort_stamp(date_sort: &str) -> i64 {
    chrono::NaiveDateTime::parse_from_str(date_sort, "%Y-%m-%dT%H:%M:%S")
        .map_or(0, |dt| dt.and_utc().timestamp())
}

/// The `[stamp, id]` a flat row sorts by, newest first.
fn flat_ord(entry: &EmailEntry) -> Option<[i64; 2]> {
    let id = entry.msg?.row_id();
    Some([sort_stamp(&entry.date_sort), id])
}

/// The `[stamp, latest id]` a conversation header sorts by.
fn header_ord(entry: &EmailEntry) -> Option<[i64; 2]> {
    let header = entry.header()?;
    Some([sort_stamp(&header.date_sort), entry.msg?.row_id()])
}

/// The entry a lean patch row stands for. `held` is the row it replaces,
/// whose recipients beyond `to` it keeps, since a patch row carries none.
fn row_entry(patch: &ListPatch, row: &ListRow, held: Option<&EmailEntry>) -> EmailEntry {
    let selector = format!(
        "{}{}",
        Selector::mailbox_prefix(&patch.account, &patch.mailbox),
        row.key
    );
    let mut entry = entry_from_row(
        MessageListRow {
            id: row.id,
            from: row.from.clone(),
            to: row.to.clone(),
            subject: row.subject.clone(),
            date_display: row.date_display.clone(),
            flags: MessageFlags {
                seen: row.flags.seen,
                answered: row.flags.answered,
                forwarded: row.flags.forwarded,
                flagged: row.flags.flagged,
            },
            has_attachments: row.has_attachments,
            is_invite: row.is_invite,
            selector,
            note: row.note.clone(),
            ..MessageListRow::default()
        },
        &status_for_mailbox(&patch.mailbox),
    );
    if let Some(held) = held {
        entry.cc = held.cc.clone();
        entry.reply_to = held.reply_to.clone();
        entry.bcc = held.bcc.clone();
    }
    entry
}

/// Insert `entry` among `held` at its place by `ord`, newest first, with
/// `key` reading each held row's own. `None` when the row cannot be placed:
/// a stamp of `0` or below is either an undated row or a date before 1970,
/// which the held rows' derived stamps cannot tell apart.
fn place(
    held: &mut Vec<EmailEntry>,
    entry: EmailEntry,
    ord: [i64; 2],
    key: impl Fn(&EmailEntry) -> Option<[i64; 2]>,
) -> Option<()> {
    if ord[0] <= 0 {
        return None;
    }
    let at = held
        .iter()
        .position(|e| key(e).is_some_and(|k| k < ord))
        .unwrap_or(held.len());
    held.insert(at, entry);
    Some(())
}

/// Fold one `list.patch` into the flat list it names, as the protocol says:
/// an insert of a held row and an update replace it, an update of a row not
/// held does nothing, a remove drops the row by its id, a `reset` or an
/// unknown op asks for the list again. The list is then held to the daemon's
/// `total`, so a drift this fold cannot see still ends in a read.
pub fn fold_list_patch(held: &mut Vec<EmailEntry>, patch: &ListPatch) -> Folded {
    for op in &patch.ops {
        match op {
            ListPatchOp::Insert { row } | ListPatchOp::Update { row } => {
                let at = held.iter().position(|e| {
                    e.conv.is_none() && e.msg.map(MessageRef::row_id) == Some(row.id)
                });
                match at {
                    Some(at) if flat_ord(&held[at]) == Some(row.ord) => {
                        held[at] = row_entry(patch, row, Some(&held[at]));
                    }
                    Some(at) => {
                        let old = held.remove(at);
                        let entry = row_entry(patch, row, Some(&old));
                        if place(held, entry, row.ord, flat_ord).is_none() {
                            return Folded::Reread;
                        }
                    }
                    None if matches!(op, ListPatchOp::Insert { .. }) => {
                        let entry = row_entry(patch, row, None);
                        if place(held, entry, row.ord, flat_ord).is_none() {
                            return Folded::Reread;
                        }
                    }
                    None => {}
                }
            }
            ListPatchOp::Remove { id, .. } => {
                held.retain(|e| e.msg.map(MessageRef::row_id) != Some(*id));
            }
            ListPatchOp::Reset | ListPatchOp::Unknown => return Folded::Reread,
        }
    }
    if held.len() as u64 != patch.total {
        return Folded::Reread;
    }
    Folded::Applied
}

/// Fold one `conversation.patch` into the conversation list it names: a
/// `set` drops the header and members of its thread and places each row by
/// `ord`, a `remove` drops them, a `reset` or an unknown op asks for the list
/// again. A conversation of `expanded` that a `set` lists again and that has
/// members to show is answered in `expand`, for the caller to read its
/// members and splice them in with [`splice_members`].
pub fn fold_conversation_patch(
    held: &mut Vec<EmailEntry>,
    patch: &ConversationPatch,
    expanded: &HashSet<String>,
) -> ConvFolded {
    let status = status_for_mailbox(&patch.mailbox);
    let mut expand = Vec::new();
    let reread = ConvFolded {
        folded: Folded::Reread,
        expand: Vec::new(),
    };
    for op in &patch.ops {
        match op {
            ConversationPatchOp::Remove { thread_id } => {
                held.retain(|e| e.thread_id() != Some(thread_id.as_str()));
                expand.retain(|(thread, _)| thread != thread_id);
            }
            ConversationPatchOp::Set { thread_id, rows } => {
                held.retain(|e| e.thread_id() != Some(thread_id.as_str()));
                expand.retain(|(thread, _)| thread != thread_id);
                for row in rows {
                    let Some(ord) = row.ord else {
                        return reread;
                    };
                    let entry = entry_from_conversation(row.clone(), &status);
                    let open = match (&entry.conv, entry.msg) {
                        (Some(ConvRole::Header(header)), Some(latest))
                            if header.expandable() && expanded.contains(&header.thread_id) =>
                        {
                            Some((header.thread_id.clone(), latest))
                        }
                        _ => None,
                    };
                    if place(held, entry, ord, header_ord).is_none() {
                        return reread;
                    }
                    expand.extend(open);
                }
            }
            ConversationPatchOp::Reset | ConversationPatchOp::Unknown => return reread,
        }
    }
    ConvFolded {
        folded: Folded::Applied,
        expand,
    }
}

/// Put `members` under the collapsed header of `thread_id` whose latest is
/// `latest`, and mark it expanded, as a fresh read draws it. A header gone
/// meanwhile takes nothing.
pub fn splice_members(
    held: &mut Vec<EmailEntry>,
    thread_id: &str,
    latest: MessageRef,
    members: Vec<EmailEntry>,
) {
    let Some(at) = held.iter().position(|e| {
        e.msg == Some(latest)
            && e.header()
                .is_some_and(|h| h.thread_id == thread_id && !h.expanded)
    }) else {
        return;
    };
    if let Some(ConvRole::Header(header)) = &mut held[at].conv {
        header.expanded = true;
    }
    held.splice(at + 1..at + 1, members);
}

/// A patch the open list could not take yet, waiting for the read in flight.
#[derive(Clone, Debug)]
enum Logged {
    List(ListPatch),
    Conversation(ConversationPatch),
}

/// The TUI's side of the patch contract: what the daemon promised at the
/// handshake, and the patches logged behind a read in flight.
#[derive(Debug, Default)]
pub struct Patches {
    /// The daemon named [`LIST_PATCH_COMPLETE`].
    pub list: bool,
    /// The daemon named [`CONVERSATION_PATCH_COMPLETE`].
    pub conversations: bool,
    /// The generation of the mailbox read in flight, whose answer the log is
    /// replayed over.
    reading: Option<u64>,
    log: Vec<Logged>,
}

impl Patches {
    /// Take the daemon's word from the capabilities a bootstrap negotiated.
    pub fn negotiate(&mut self, capabilities: &[String]) {
        let named = |name: &str| capabilities.iter().any(|c| c == name);
        self.list = named(LIST_PATCH_COMPLETE);
        self.conversations = named(CONVERSATION_PATCH_COMPLETE);
    }

    /// A read of generation `generation` has started.
    pub fn read_started(&mut self, generation: u64) {
        self.reading = Some(generation);
    }

    /// The generation of the read in flight, if any.
    pub fn reading(&self) -> Option<u64> {
        self.reading
    }
}

impl App {
    /// Whether the patches cover the open list of `account`'s `mailbox`: the
    /// daemon promised them for the list's kind, the mailbox is the one on
    /// screen, and it is not Drafts, which lists files no patch names.
    pub(crate) fn patches_cover(&self, account: &str, mailbox: &str) -> bool {
        account == self.account_config.name
            && self.open_list_patched()
            && self.current_local_mailbox_key().as_deref() == Some(mailbox)
    }

    /// Whether every change of the open list arrives as a patch.
    pub(crate) fn open_list_patched(&self) -> bool {
        let promised = if self.conversation_mode() {
            self.patches.conversations
        } else {
            self.patches.list
        };
        promised
            && self
                .current_local_mailbox_key()
                .is_some_and(|mailbox| mailbox != DRAFTS_MAILBOX)
    }

    /// Whether `event`, a row removal or a listing invalidate of the open
    /// list, says only what the patches of the same change carry, so the list
    /// is not read again for it. An invalidate with a scope a patch says
    /// nothing of (a search query, a scope from a later daemon) is not.
    pub(crate) fn patch_covers_event(
        &self,
        event: &mp_protocol::EventEnvelope,
        delta: &crate::queries::MessageRowDelta,
    ) -> bool {
        use crate::queries::MessageRowDelta;
        let scope = &event.payload["scope"];
        let listing = match delta {
            MessageRowDelta::Remove { .. } => true,
            MessageRowDelta::Invalidate { .. } => {
                scope.is_null() || *scope == serde_json::json!({"query": "list"})
            }
        };
        listing && self.patches_cover(delta.account(), delta.mailbox())
    }

    /// Fold a `list.patch` event into the open flat list; `false` when the
    /// daemon promised no flat patches or the open list holds conversations,
    /// which the same change reaches as a `conversation.patch`.
    pub(crate) fn apply_list_patch(&mut self, patch: &ListPatch) -> bool {
        if !self.patches.list || self.conversation_mode() {
            return false;
        }
        self.take_patch(Logged::List(patch.clone()));
        true
    }

    /// Fold a `conversation.patch` event into the open conversation list;
    /// `false` when the daemon promised none, or the open list is flat.
    pub(crate) fn apply_conversation_patch(&mut self, patch: &ConversationPatch) -> bool {
        if !self.patches.conversations || !self.conversation_mode() {
            return false;
        }
        self.take_patch(Logged::Conversation(patch.clone()));
        true
    }

    /// A read of `generation` landed, applied or dropped: the patches logged
    /// behind it are replayed over whatever list is held now.
    pub(crate) fn patch_read_landed(&mut self, generation: u64) {
        if self.patches.reading != Some(generation) {
            return;
        }
        self.patches.reading = None;
        for logged in std::mem::take(&mut self.patches.log) {
            self.take_patch(logged);
        }
    }

    /// Fold, log behind the read in flight, or drop one patch.
    fn take_patch(&mut self, logged: Logged) {
        let (account, mailbox) = match &logged {
            Logged::List(p) => (p.account.as_str(), p.mailbox.as_str()),
            Logged::Conversation(p) => (p.account.as_str(), p.mailbox.as_str()),
        };
        if account != self.account_config.name {
            return;
        }
        if !self.patches_cover(account, mailbox) {
            // Another mailbox of the account: its cached list moved.
            if let Some(idx) = self
                .mailboxes
                .iter()
                .position(|mb| crate::app::mailbox_key(mb) == mailbox)
            {
                if idx != self.active_mailbox {
                    self.invalidate_cache_idx(idx);
                }
            }
            return;
        }
        if self.patches.reading.is_some() {
            if self.patches.log.len() >= LOG_CAP {
                log::warn!("[patch] {LOG_CAP} patches behind a read: the list is read again");
                self.patches.log.clear();
                self.reload_current_mailbox();
                return;
            }
            self.patches.log.push(logged);
            return;
        }
        let anchor = self.cursor_anchor();
        let fallback = self.list_index;
        let folded = match logged {
            Logged::List(patch) => self.with_emails_mut(|rows| fold_list_patch(rows, &patch)),
            Logged::Conversation(patch) => {
                let expanded: HashSet<String> = self.expanded_threads().into_iter().collect();
                let ConvFolded { folded, expand } =
                    self.with_emails_mut(|rows| fold_conversation_patch(rows, &patch, &expanded));
                if folded == Folded::Applied {
                    self.expand_patched(&patch.account, &patch.mailbox, expand);
                }
                folded
            }
        };
        if folded == Folded::Reread {
            self.reload_current_mailbox();
            return;
        }
        self.scrub_selection();
        self.rebuild_visible();
        self.restore_cursor(anchor, fallback);
        self.sync_listed_count(self.active_mailbox);
    }

    /// A sync of the active account settled with nothing rolled back: when the
    /// open list is patched, the patches the sync published already moved it,
    /// so only the other mailboxes' cached lists are dropped and the counts
    /// read again; `false` leaves the full refresh to the caller.
    pub(crate) fn sync_patched(&mut self) -> bool {
        if !self.open_list_patched() {
            return false;
        }
        let open = self.active_mailbox;
        for (idx, slot) in self.email_cache.iter_mut().enumerate() {
            if idx != open {
                *slot = None;
            }
        }
        self.recount_all_mailboxes();
        true
    }

    /// Read again the members of each conversation a `set` listed anew while
    /// it was expanded, one `message.thread` each, as a fresh read does.
    fn expand_patched(&mut self, account: &str, mailbox: &str, expand: Vec<(String, MessageRef)>) {
        for (thread_id, latest) in expand {
            let members = match self.queries() {
                Some(q) => {
                    crate::queries::conversation_members(q, account, mailbox, &thread_id, latest)
                }
                None => continue,
            };
            match members {
                Ok(members) => {
                    self.with_emails_mut(|rows| splice_members(rows, &thread_id, latest, members))
                }
                Err(e) => log::warn!("[patch] expanding {thread_id} of {account}/{mailbox}: {e:#}"),
            }
        }
    }
}
