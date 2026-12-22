use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mp_protocol::draft::{DraftEntry, DraftSkip};
use mp_protocol::listing::{ConversationRow, MessageListRow, ThreadMessage};

use mp_core::parse::{resolve_date, FetchedEmail};
use mp_core::types::MailboxRole;

use crate::glyphs;

// ---------------------------------------------------------------------------
// MessageRef
// ---------------------------------------------------------------------------

/// Stable in-process handle for one stored message: `messages.id`, the
/// synthetic primary key of the row.
///
/// This is what replaced `EmailEntry.path` when the read path moved onto the
/// store (#0038). Everything that used to key on the file path keys on this:
/// the list selection set, the cursor anchor across a list rebuild, and the
/// payload of every queued `Action`.
///
/// The synthetic id rather than `(account, mailbox, uid)` because those are
/// precisely the coordinates that move. `src/store/schema.rs` puts it plainly:
/// the id exists "so a move or a UIDVALIDITY reset does not invalidate
/// references held elsewhere", and a selection the user made two seconds
/// before a sync renumbered the mailbox is exactly such a reference.
///
/// Scoped to one account, because the store is: two accounts can hold the same
/// id for different messages. Every holder (`selection`, `cursor_ref`, a queued
/// `Action`) is per-account state that is dropped or re-anchored on account
/// switch, so the scope never has to be carried alongside.
///
/// The user-facing name of a message is the `mp://<account>/<mailbox>/<key>`
/// selector, which is a different thing with a different job (it survives a
/// restart, this does not) and landed with #0050.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MessageRef(i64);

impl MessageRef {
    /// Wrap a `messages.id` read back from the store.
    pub fn new(row_id: i64) -> Self {
        Self(row_id)
    }

    /// The `messages.id` this refers to.
    pub fn row_id(self) -> i64 {
        self.0
    }
}

impl std::fmt::Display for MessageRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "message #{}", self.0)
    }
}

/// What the multi-select set holds: one list entry, named in whichever of the
/// two namespaces it lives in (#0052).
///
/// The list has exactly two kinds of row and they are named differently: a
/// received message is a `messages` row ([`MessageRef`]), a draft is a file the
/// drafts index knows by its `id:`. Keying the selection on `MessageRef` alone
/// meant a draft could never enter it, which left batch approve and batch
/// mark-draft reachable by keystroke and dead in fact. The enum makes the two
/// namespaces explicit, the same way the `mp://` selector does at the CLI
/// boundary, so a handler that only accepts one of them says so in its types.
///
/// A selection never mixes the two in practice: a mailbox lists one kind of row
/// and [`crate::app::App::switch_mailbox`] clears the set on the way out.
/// The batch handlers still filter rather than assume, because a filter is
/// honest about a set it did not build.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EntryKey {
    /// A received message, by its store row.
    Msg(MessageRef),
    /// A draft, by its indexed `id:` (#0050 scope item 4).
    Draft(String),
}

impl EntryKey {
    /// The store row this names, or `None` for a draft.
    pub fn msg(&self) -> Option<MessageRef> {
        match self {
            EntryKey::Msg(msg) => Some(*msg),
            EntryKey::Draft(_) => None,
        }
    }

    /// The indexed draft id this names, or `None` for a received message.
    pub fn draft(&self) -> Option<&str> {
        match self {
            EntryKey::Msg(_) => None,
            EntryKey::Draft(id) => Some(id),
        }
    }
}

// ---------------------------------------------------------------------------
// EmailEntry (ported from beautifulmail's email.rs)
// ---------------------------------------------------------------------------

/// Parsed email entry for display in the list and preview.
///
/// It carries no body. A mailbox load is rows only (#0038 scope item 5), and
/// the body of the one message the preview shows is fetched from the blob
/// store on demand and memoised in [`PreviewBody`]. The list is shared behind
/// an `Arc` between the active mailbox and its cache slot, so a body parked
/// here would be paid for by every message in the mailbox to serve the one on
/// screen, and could not be refreshed without cloning the whole vector.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct EmailEntry {
    /// Identity of the underlying `messages` row. Replaced the file path in
    /// #0038; see [`MessageRef`].
    ///
    /// `None` means "this entry has no store row", which happens for exactly
    /// one kind of entry: a server-search hit whose Message-ID does not
    /// resolve locally (see `tui::helpers::fetched_to_email_entry`). Such an
    /// entry can be listed and previewed from the fetched content, and every
    /// row-dependent operation on it must decline with a status message
    /// rather than act on some other message. A sentinel `MessageRef` would
    /// be a lie that could reach the selection set, so the absence is typed.
    pub msg: Option<MessageRef>,
    /// Identity of the underlying drafts-index row: the `id:` frontmatter
    /// field (#0050 scope item 4).
    ///
    /// A drafts entry has no `messages` row, so `msg` is `None` for it and
    /// this carries its name instead. The two are mutually exclusive by
    /// construction: `entry_from_row` fills `msg`, `entry_from_draft` fills
    /// `draft_id`, and nothing fills both. Anything that needs to name the
    /// selected entry (`Action::CopyMessageRef`) asks this first, because a
    /// draft's canonical selector is `mp://<account>/drafts/<id>` and never
    /// goes through the store.
    pub draft_id: Option<String>,
    /// Where a draft stands against its copy in the server's Drafts folder
    /// (#0143), as `draft.list` answers it; `None` for received mail and for
    /// a draft the daemon has no mirror state for yet.
    pub draft_sync: Option<mp_protocol::state::DraftSyncState>,
    /// Set when this row is a draft file the index could not parse (#0080).
    ///
    /// Such a file has no `id:` to index under, so `msg` and `draft_id` are
    /// both `None` and it would otherwise be a keyless nobody. This carries
    /// its path and the one-line parse error instead, so the Drafts list can
    /// show it as an unopenable error row where the user expects the draft to
    /// be, rather than let the file vanish. It is mutually exclusive with both
    /// `msg` and `draft_id`: a row is a message, a parsed draft, or a skip.
    pub skip: Option<DraftSkip>,
    /// The canonical `mp://` name of this row, as the daemon spelled it
    /// (`RD-07`, #0126).
    ///
    /// A listed message carries `message.list`'s own `selector`, a draft
    /// carries `draft.list`'s, and both are the daemon's rendering of
    /// `mp_core::selector` rather than a second one composed here. `None` is
    /// the row that has no name to copy: a parse-skipped file, which has no
    /// `id:` to be named by, and a server-search hit that does not resolve to
    /// a local row, which has no `messages` row for a selector to point at.
    ///
    /// It is on the row rather than behind a query because the daemon already
    /// had the string in hand when it built the row; `y` therefore costs no
    /// round trip and no store read.
    pub selector: Option<String>,
    pub from: String,
    pub to: String,
    pub cc: Option<String>,
    /// `Reply-To:` header, surfaced in the header pane when present (#0096).
    pub reply_to: Option<String>,
    /// `Bcc:` header, surfaced in the header pane when present (#0096).
    pub bcc: Option<String>,
    pub subject: String,
    pub status: String,
    pub date_display: String,
    pub date_sort: String,
    pub has_attachments: bool,
    pub read: bool,
    /// True when a reply to this message has gone out (#TKT-0051), either from
    /// here or from another client the server told us about.
    ///
    /// Three booleans rather than one collapsed state, because the axis is a
    /// set: a message can be read, answered and forwarded at once. Which one
    /// the marker column shows is [`crate::ui::list`]'s decision.
    pub answered: bool,
    /// True when this message has been forwarded (#TKT-0051).
    pub forwarded: bool,
    /// True when the user starred this message with `\Flagged` (#0007).
    ///
    /// Orthogonal to the read/answered/forwarded axis: a message can be flagged
    /// and unread at once, so the list renders it as its own coloured marker
    /// rather than folding it into the single status glyph.
    pub flagged: bool,
    /// Where the note on this row stands (PERSO-315), as the listing carried
    /// it, `None` when it has none: the list draws its glyph beside the star.
    ///
    /// A conversation header carries the most pressing state among its
    /// members' notes, as `message.list_conversations` decided it. A
    /// `note.changed` patches it on a flat list and a Drafts list, and
    /// re-streams a conversation list, which only the daemon can fold.
    pub note: Option<mp_protocol::note::NoteState>,
    /// True when the message carries an iMIP payload, i.e. the store row has
    /// an `invite.ics` attachment blob (#0029, #0038 scope item 6).
    ///
    /// A flag rather than the parsed event: the badge is needed for every row
    /// of the mailbox and the answer rides on the listing query itself, while
    /// the event card is needed for one row at a time and is parsed from that
    /// row's ics blob on demand (see [`PreviewInvite`]). Parsing every
    /// mailbox row's invite eagerly would put back exactly the per-row blob
    /// read the lazy body work removed.
    pub is_invite: bool,
    /// Where the row sits in a conversation list (#0142), `None` for a row of
    /// the flat list, of a search and of the Drafts mailbox.
    ///
    /// On the row rather than in a vector beside the list because every path
    /// that reshapes the list (a filter, an optimistic removal, a cache slot)
    /// moves rows whole, and a parallel vector would have to be kept aligned
    /// by each of them.
    pub conv: Option<ConvRole>,
}

/// What a row of a conversation list is (#0142): the header of one
/// conversation, or one member of an expanded one.
#[derive(Debug, Clone)]
pub enum ConvRole {
    /// One conversation, collapsed or expanded. The entry itself is the
    /// conversation's `latest`, the row a collapsed conversation previews and
    /// the one its fields (subject, from, cc) describe in the headers pane.
    Header(ConvHeader),
    /// One member of an expanded conversation, drawn under its header.
    Member {
        /// The conversation it belongs to.
        thread_id: String,
        /// The mailbox this copy lives in, as the store holds it; `drafts` for
        /// a draft member.
        mailbox: String,
        /// Whether it is the user's own message, as the daemon decided it
        /// (PERSO-179): from the account's address, or held in Sent.
        own: bool,
    },
}

/// What a conversation header carries beyond its `latest` row (#0142).
#[derive(Debug, Clone, Default)]
pub struct ConvHeader {
    /// The `thread_id` the members share, which holds the row across a
    /// re-stream (its `latest` may change under it).
    pub thread_id: String,
    /// The conversation's messages across every mailbox, drafts excluded.
    pub count: u64,
    /// The `Message-ID`s with an unseen copy in the listed mailbox.
    pub unread: u64,
    /// The members' senders as display names, newest first, at most five.
    pub participants: Vec<String>,
    /// The member rows in the listed mailbox, newest first: what an action on
    /// the collapsed row reaches.
    pub member_ids: Vec<MessageRef>,
    /// Whether a draft answers or forwards a member.
    pub has_draft: bool,
    /// Whether `latest` itself is read, which is what an explicit open of
    /// the header marks: the row's own `read` is the conversation's.
    pub latest_read: bool,
    /// The conversation's date, its newest member's across every mailbox, as
    /// the list prints it.
    pub date_display: String,
    /// The sort key of that date, what jump-to-date and the order use.
    pub date_sort: String,
    /// Whether the members are drawn under the header.
    pub expanded: bool,
}

impl ConvHeader {
    /// Whether the header has members to show beyond itself: another message,
    /// or a draft that answers it.
    pub fn expandable(&self) -> bool {
        self.count > 1 || self.has_draft
    }
}

/// The word a draft's server state reads as in the TUI (#0143), `None` for
/// a draft that is not mirrored, whose state says nothing worth a column.
pub fn draft_sync_word(state: mp_protocol::state::DraftSyncState) -> Option<&'static str> {
    use mp_protocol::state::DraftSyncState;
    match state {
        DraftSyncState::Local => None,
        DraftSyncState::Pending => Some("pending"),
        DraftSyncState::Synced => Some("synced"),
        DraftSyncState::Conflict => Some("conflict"),
        DraftSyncState::Failed => Some("failed"),
    }
}

impl EmailEntry {
    /// The key the daemon names this Drafts row by: its `id:`, or for a file
    /// that does not parse (#0080), which has none, its file stem, the key
    /// `draft.list` lists the skip under and every draft method refuses with
    /// the line that stops the file (PERSO-359). `None` for received mail.
    pub fn draft_key(&self) -> Option<String> {
        self.draft_id.clone().or_else(|| {
            self.skip.as_ref().and_then(|skip| {
                std::path::Path::new(&skip.path)
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
        })
    }

    /// The contact to display depends on the mailbox kind:
    /// Inbox/Archive/Extra show `from`, Drafts/Sent show `to`.
    pub fn display_contact(&self, kind: MailboxKind) -> &str {
        match kind {
            MailboxKind::Inbox | MailboxKind::Archive | MailboxKind::Extra => &self.from,
            MailboxKind::Drafts | MailboxKind::Sent => &self.to,
        }
    }

    /// How the selection set names this entry, or `None` for the one entry
    /// that has no name: a server-search hit that resolved to no local row.
    pub fn key(&self) -> Option<EntryKey> {
        match (self.msg, self.draft_id.as_deref()) {
            (Some(msg), _) => Some(EntryKey::Msg(msg)),
            (None, Some(id)) => Some(EntryKey::Draft(id.to_string())),
            (None, None) => None,
        }
    }

    /// The `id:` of this row when it is a draft approved for sending
    /// (PERSO-442).
    pub fn approved_draft(&self) -> Option<&str> {
        self.draft_id
            .as_deref()
            .filter(|_| self.status == mp_core::types::EmailStatus::Approved.to_string())
    }

    /// The conversation this row heads, when it is a conversation header.
    pub fn header(&self) -> Option<&ConvHeader> {
        match &self.conv {
            Some(ConvRole::Header(header)) => Some(header),
            _ => None,
        }
    }

    /// The conversation this row belongs to, header or member.
    pub fn thread_id(&self) -> Option<&str> {
        match &self.conv {
            Some(ConvRole::Header(header)) => Some(&header.thread_id),
            Some(ConvRole::Member { thread_id, .. }) => Some(thread_id),
            None => None,
        }
    }

    /// The mailbox of an expanded member, `None` for any other row.
    pub fn member_mailbox(&self) -> Option<&str> {
        match &self.conv {
            Some(ConvRole::Member { mailbox, .. }) => Some(mailbox),
            _ => None,
        }
    }

    /// Whether this row is an expanded member that is the user's own message
    /// (PERSO-179); `false` for any other row.
    pub fn member_own(&self) -> bool {
        matches!(&self.conv, Some(ConvRole::Member { own: true, .. }))
    }

    /// The date the list prints: a header's is its conversation's, every
    /// other row's its own.
    pub fn list_date_display(&self) -> &str {
        match self.header() {
            Some(header) => &header.date_display,
            None => &self.date_display,
        }
    }

    /// The sort key of [`Self::list_date_display`], what jump-to-date uses.
    pub fn list_date_sort(&self) -> &str {
        match self.header() {
            Some(header) => &header.date_sort,
            None => &self.date_sort,
        }
    }

    /// The rows an action on this row reaches (#0142): every member in the
    /// listed mailbox for a conversation header, the row itself otherwise.
    pub fn action_refs(&self) -> Vec<MessageRef> {
        match self.header() {
            Some(header) if !header.member_ids.is_empty() => header.member_ids.clone(),
            _ => self.msg.into_iter().collect(),
        }
    }
}

/// One conversation as its header row (#0142).
///
/// The entry is [`entry_from_row`] of `latest`, so the preview, the headers
/// pane and every action that reads the row see the message a collapsed
/// conversation stands for; what is the conversation's (the read state, the
/// star, the paperclip) is set on top, and the rest rides in [`ConvHeader`]
/// for the list to draw.
pub fn entry_from_conversation(row: ConversationRow, status: &str) -> EmailEntry {
    let latest_read = row.latest.flags.seen;
    let (date_display, date_sort) = resolve_date(
        &Some(row.date_display.clone()).filter(|d| !d.is_empty()),
        &None,
        Path::new(""),
    );
    let mut entry = entry_from_row(row.latest, status);
    entry.read = row.unread == 0;
    entry.flagged = row.flagged;
    entry.note = row.note;
    entry.has_attachments = row.has_attachments;
    entry.conv = Some(ConvRole::Header(ConvHeader {
        thread_id: row.thread_id,
        count: row.count,
        unread: row.unread,
        participants: row
            .participants
            .iter()
            .map(|from| extract_display_name(from))
            .collect(),
        member_ids: row.member_ids.into_iter().map(MessageRef::new).collect(),
        has_draft: row.has_draft,
        latest_read,
        date_display,
        date_sort,
        expanded: false,
    }));
    entry
}

/// One member of an expanded conversation, out of the `message.thread` row
/// that names it (#0142).
///
/// A thread row carries the sender, the date, the flags and the mailbox, and
/// no subject or recipients, so the member takes the conversation's subject
/// and leaves the recipients empty; the body comes from `message.get` by its
/// row id (or the draft file by its id) like any row's. A draft member is
/// keyed by its draft id, which is what makes the Drafts actions reach it.
///
/// The selector is the one the daemon spelled for the member, which is what
/// `y` copies; a daemon older than the field sends `""` and `y` says so.
pub fn entry_from_member(member: &ThreadMessage, thread_id: &str, subject: &str) -> EmailEntry {
    let (date_display, date_sort) = resolve_date(
        &Some(member.date_display.clone()).filter(|d| !d.is_empty()),
        &None,
        Path::new(""),
    );
    let draft = member.draft_id.clone();
    EmailEntry {
        draft_sync: None,
        msg: draft.is_none().then(|| MessageRef::new(member.id)),
        selector: Some(member.selector.clone()).filter(|s| !s.is_empty()),
        skip: None,
        from: extract_display_name(&member.from),
        to: String::new(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: if subject.is_empty() {
            "(no subject)".to_string()
        } else {
            subject.to_string()
        },
        status: status_for_mailbox(&member.mailbox),
        date_display,
        date_sort,
        has_attachments: member.has_attachments,
        // A draft is not unread mail, as in the Drafts list.
        read: draft.is_some() || member.flags.seen,
        answered: member.flags.answered,
        forwarded: member.flags.forwarded,
        flagged: member.flags.flagged,
        is_invite: false,
        note: member.note,
        draft_id: draft,
        conv: Some(ConvRole::Member {
            thread_id: thread_id.to_string(),
            mailbox: member.mailbox.clone(),
            own: member.own,
        }),
    }
}

/// A draft member's own headers and status, out of its file's frontmatter
/// (PERSO-146).
///
/// A thread row carries no recipients and no status, and names a draft's
/// sender as the account's address, so [`entry_from_member`] alone leaves the
/// headers pane without a To and the Send confirmation calling an approved
/// draft unapproved. The fields are the ones [`entry_from_draft`] gives the
/// same draft in the Drafts list, plus the frontmatter `from` when it names
/// another sender than the account's.
pub fn fill_draft_member(entry: &mut EmailEntry, frontmatter: &mp_core::types::EmailFrontmatter) {
    if let Some(from) = frontmatter.from.as_deref().filter(|f| !f.trim().is_empty()) {
        entry.from = extract_display_name(from);
    }
    entry.to = first_recipient_name(frontmatter.to.as_deref().unwrap_or_default());
    entry.cc = frontmatter.cc.clone();
    entry.bcc = frontmatter.bcc.clone();
    entry.reply_to = frontmatter.reply_to.clone();
    if !frontmatter.subject.trim().is_empty() {
        entry.subject = frontmatter.subject.clone();
    }
    entry.status = frontmatter.status.to_string();
}

/// The coalescing state of a conversation list's re-stream (#0142).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Restream {
    /// The generation of the conversation listing in flight, if one is.
    pub in_flight: Option<u64>,
    /// Whether a delta arrived while it was, which owes one more listing
    /// when it lands.
    pub owed: bool,
}

/// What the cursor is anchored on across a list rebuild.
///
/// A flat row is its key, a store row or a draft's id; a draft file that does
/// not parse has no key and is its path; a conversation header is its thread,
/// because a re-stream may give it another `latest`; an expanded member is its
/// thread and its key, because the header and its newest member in the listed
/// mailbox share one row id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorAnchor {
    /// A row of a flat list.
    Row(EntryKey),
    /// A draft file that does not parse, by its path.
    Skipped(String),
    /// A conversation header.
    Header(String),
    /// An expanded member.
    Member(String, EntryKey),
}

impl CursorAnchor {
    /// The anchor of `entry`, or `None` for a row with no name.
    pub fn of(entry: &EmailEntry) -> Option<CursorAnchor> {
        match &entry.conv {
            Some(ConvRole::Header(header)) => Some(CursorAnchor::Header(header.thread_id.clone())),
            Some(ConvRole::Member { thread_id, .. }) => {
                Some(CursorAnchor::Member(thread_id.clone(), entry.key()?))
            }
            None => CursorAnchor::parked(entry),
        }
    }

    /// The anchor of `entry` that outlives an account switch: its own row
    /// whatever part it plays in a conversation, a header's `latest`
    /// included, because the list may be another mode's when it comes back.
    pub fn parked(entry: &EmailEntry) -> Option<CursorAnchor> {
        entry.key().map(CursorAnchor::Row).or_else(|| {
            let skip = entry.skip.as_ref()?;
            Some(CursorAnchor::Skipped(skip.path.clone()))
        })
    }

    /// Whether `entry` is the row this anchors.
    ///
    /// A row anchor also finds a conversation row with the same store row, so
    /// a cursor parked by a store row alone (an account switch, a jump) lands
    /// on the header that previews it.
    pub fn matches(&self, entry: &EmailEntry) -> bool {
        match self {
            CursorAnchor::Row(key) => entry.key().as_ref() == Some(key),
            CursorAnchor::Skipped(path) => entry.skip.as_ref().is_some_and(|s| &s.path == path),
            CursorAnchor::Header(thread) => entry.header().is_some_and(|h| &h.thread_id == thread),
            CursorAnchor::Member(thread, key) => {
                entry.member_mailbox().is_some()
                    && entry.thread_id() == Some(thread.as_str())
                    && entry.key().as_ref() == Some(key)
            }
        }
    }

    /// The store row this anchors, when it names one.
    pub fn msg(&self) -> Option<MessageRef> {
        match self {
            CursorAnchor::Row(key) | CursorAnchor::Member(_, key) => key.msg(),
            CursorAnchor::Skipped(_) | CursorAnchor::Header(_) => None,
        }
    }
}

/// The `messages.mailbox` value for a sidebar mailbox.
pub fn mailbox_key(mb: &MailboxInfo) -> String {
    mb.id.clone()
}

/// The `status` string a listed message shows, derived from the mailbox it was
/// listed from. Rendered in the headers pane as `[inbox]`, `[archived]` and so
/// on.
///
/// The one derivation there is. `EmailStatus` no longer carries the file-era
/// placement states this returns, and the `kind_to_status` copy that mapped a
/// `MailboxKind` to the same four strings is gone with the write-only search
/// fields that were its only reader (#0064).
pub fn status_for_mailbox(mailbox: &str) -> String {
    if mailbox == mp_core::selector::DRAFTS_MAILBOX {
        return "draft".to_string();
    }
    match MailboxRole::from(mailbox) {
        MailboxRole::Archive => "archived".to_string(),
        MailboxRole::Sent => "sent".to_string(),
        MailboxRole::Inbox | MailboxRole::Other(_) => "inbox".to_string(),
    }
}

/// Map one store row into a display entry. The body is not part of it and is
/// not read here (#0038 scope item 5).
///
/// Date display and sort keys are derived from the stored `Date:` header by
/// the same [`resolve_date`] the file build used, so both stacks apply one
/// rule; the path argument is empty because the filename fallback died with
/// the filenames.
///
/// `is_invite` comes off the listing query, so the badge costs no blob read;
/// the event card behind it is parsed lazily from the ics blob of the one row
/// the preview shows (#0038 scope item 6, [`PreviewInvite`]).
/// The row is the wire row (`RD-07`, #0126), not the store's: every value an
/// entry reads off a listing is on it, `selector` included, so a client builds
/// its list out of what the daemon sent and never opens a store to do it.
/// `date_sort` is recomputed here rather than taken from the wire because
/// [`resolve_date`] also produces the display string, and deriving one of the
/// pair from the row and the other from the wire would be two rules.
pub fn entry_from_row(row: MessageListRow, status: &str) -> EmailEntry {
    let (date_display, date_sort) = resolve_date(
        &Some(row.date_display.clone()).filter(|d| !d.is_empty()),
        &None,
        Path::new(""),
    );
    EmailEntry {
        draft_sync: None,
        msg: Some(MessageRef::new(row.id)),
        draft_id: None,
        skip: None,
        selector: Some(row.selector),
        from: extract_display_name(&row.from),
        to: first_recipient_name(&row.to),
        cc: row.cc,
        reply_to: row.reply_to,
        bcc: row.bcc,
        subject: if row.subject.is_empty() {
            "(no subject)".to_string()
        } else {
            row.subject
        },
        status: status.to_string(),
        date_display,
        date_sort,
        read: row.flags.seen,
        answered: row.flags.answered,
        forwarded: row.flags.forwarded,
        flagged: row.flags.flagged,
        has_attachments: row.has_attachments,
        is_invite: row.is_invite,
        note: row.note,
        conv: None,
    }
}

/// Map one drafts-index row into a display entry.
///
/// `msg` stays `None`: there is no `messages` row behind a draft, and a
/// sentinel would be a lie that could reach the selection set. `read` is true
/// because a draft the user wrote is not unread mail, and the list renders
/// unread rows bold.
///
/// The date falls back to the filename through the same [`resolve_date`] the
/// file build used, so a draft whose frontmatter has no `date:` yet still
/// sorts by its `YYYY-MM-DD-...` stem rather than collapsing to the bottom.
pub fn entry_from_draft(row: DraftEntry) -> EmailEntry {
    let (date_display, date_sort) = resolve_date(&row.date, &None, Path::new(&row.path));
    EmailEntry {
        draft_sync: row.server.as_ref().map(|server| server.state),
        msg: None,
        draft_id: Some(row.id),
        skip: None,
        selector: Some(row.selector),
        from: String::new(),
        to: first_recipient_name(row.to.as_deref().unwrap_or_default()),
        cc: row.cc,
        // Drafts index carries no reply_to/bcc column yet; the header pane
        // shows them for stored messages (#0096).
        reply_to: None,
        bcc: None,
        subject: row
            .subject
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "(no subject)".to_string()),
        status: row.status,
        date_display,
        date_sort,
        read: true,
        // The second axis is a property of received mail: a draft has neither
        // been answered nor forwarded, it *is* the answer.
        answered: false,
        forwarded: false,
        flagged: false,
        has_attachments: false,
        is_invite: false,
        note: row.note,
        conv: None,
    }
}

/// Map one parse-skipped draft into an unopenable error row (#0080).
///
/// The file has no `id:` and no index row, so `msg` and `draft_id` are both
/// `None` and its identity is the `skip` field. The subject is the filename
/// (what the user sees in the directory), and the full parse error rides on
/// the `skip` for the preview pane and the row's error styling. `read` is true
/// so the list does not render it bold as if it were unread mail; the error
/// colour is what marks it, decided by [`crate::ui::list`].
pub fn entry_from_skip(skip: DraftSkip) -> EmailEntry {
    let path = PathBuf::from(&skip.path);
    let (date_display, date_sort) = resolve_date(&None, &None, &path);
    let filename = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    EmailEntry {
        draft_sync: None,
        msg: None,
        draft_id: None,
        skip: Some(skip),
        selector: None,
        from: String::new(),
        to: String::new(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: filename,
        status: "error".to_string(),
        date_display,
        date_sort,
        read: true,
        answered: false,
        forwarded: false,
        flagged: false,
        has_attachments: false,
        is_invite: false,
        note: None,
        conv: None,
    }
}

// ---------------------------------------------------------------------------
// Lazy bodies
// ---------------------------------------------------------------------------

/// What a memoised body belongs to: the account it was read for, the entry,
/// and the list generation that was current at the time.
///
/// The entry is an [`EntryKey`] and not a bare [`MessageRef`] because the
/// preview has two kinds of row to answer for: a received message, whose body
/// is a blob, and a draft, whose body is the markdown in its file. Keying on
/// the message alone meant a draft row could never build a key, which left the
/// Body pane blank for every draft.
///
/// The generation is the guard. `App::mailbox_load_generation` is bumped by
/// every mailbox load request and by every optimistic list mutation, so a body
/// read before a re-sync is discarded by the same counter that discards a
/// stale background load. The account index is in the key because a
/// [`MessageRef`] is only meaningful inside one account's store, and a drafts
/// `id:` inside one account's index.
pub(crate) type BodyKey = (usize, EntryKey, u64);

/// One-slot memo of the body behind the preview pane.
///
/// One slot rather than a map: the preview shows exactly one message, and a
/// map would grow to hold every body the user scrolled past, which is the
/// eager load this ticket removed wearing a different hat. Moving the cursor
/// costs one blob read; moving it back costs another.
///
/// It is refreshed from [`crate::app::App::refresh_preview_body`] in
/// [`crate::ui::prepare`], the step before a frame, which sends the read and
/// returns; the answer lands on a later step. The renderer itself stays a pure
/// function of state, reads nothing and needs no interior mutability.
#[derive(Debug, Default, Clone)]
pub struct PreviewBody {
    key: Option<BodyKey>,
    text: String,
    /// Monotonic stamp of the *content*, bumped by [`Self::fill`] only when the
    /// key or the text actually changes. The wrapped-line memo
    /// ([`crate::ui::preview::PreviewLinesCache`]) keys on this so it can
    /// decide a cache hit in O(1) instead of re-comparing the whole body
    /// string every frame. The skip-draft and primed paths refill the same
    /// text every frame; a plain compare here keeps the stamp (and so the
    /// wrapped lines) stable across those frames.
    epoch: u64,
    /// The recipients the body's `message.get` answered, kept for an expanded
    /// conversation member, whose thread row carries none (PERSO-146); `None`
    /// for every other row and whenever the key moves.
    recipients: Option<MemberRecipients>,
    /// Whether `text` is the head of a longer body, cut at the preview's cap
    /// ([`crate::app::PREVIEW_BODY_LIMIT`]).
    truncated: bool,
    /// Set when the daemon says the body changed under the key (a fetched
    /// evicted body): the text stays on screen until the read again lands.
    stale: bool,
    /// The read on its way, by the key it is for and whether it asked for
    /// the whole body; one at a time, so a held key reads the row it stops
    /// on rather than every row it passes.
    in_flight: Option<(BodyKey, bool)>,
    /// Whether the reader shows the quoted runs in full (PERSO-429). Each
    /// message opens with them folded: the flag drops when the key moves to
    /// another message, and holds across a re-read of the same one.
    quotes_open: bool,
}

/// The recipients of an expanded conversation member, as the headers pane
/// prints them (PERSO-146): `to` as [`entry_from_row`] spells a listed row's.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct MemberRecipients {
    pub to: String,
    pub cc: Option<String>,
}

impl PreviewBody {
    /// The memoised body, empty when nothing is selected.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The content stamp, bumped whenever the body or its key changes. The
    /// wrapped-line memo pairs this with the pane width to detect a rebuild.
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Whether the reader shows the quoted runs of this body in full.
    pub(crate) fn quotes_open(&self) -> bool {
        self.quotes_open
    }

    /// Unfold every quoted run of this body, or fold them again, bumping the
    /// content stamp so the reader re-wraps.
    pub(crate) fn toggle_quotes(&mut self) {
        self.quotes_open = !self.quotes_open;
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// True when the memo already answers for `key`.
    pub(crate) fn holds(&self, key: &Option<BodyKey>) -> bool {
        &self.key == key && !self.stale
    }

    /// Whether the text is the head of a longer body.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Whether the text belongs to the row of `key`, maybe from an older
    /// list generation: a re-read of that row keeps it on screen meanwhile.
    pub(crate) fn shows_row_of(&self, key: &BodyKey) -> bool {
        self.key
            .as_ref()
            .is_some_and(|(account, entry, _)| (account, entry) == (&key.0, &key.1))
    }

    /// The read on its way, if any.
    pub(crate) fn in_flight(&self) -> Option<&(BodyKey, bool)> {
        self.in_flight.as_ref()
    }

    /// Note a read sent for `key`, of the whole body when `full`.
    pub(crate) fn sent(&mut self, key: BodyKey, full: bool) {
        self.in_flight = Some((key, full));
    }

    /// Note the read on its way has answered, whatever it answered.
    pub(crate) fn answered(&mut self) {
        self.in_flight = None;
    }

    /// Park `text` as the body for `key`, bumping the content stamp when either
    /// the key or the text moved. Called every frame on the skip-draft and
    /// primed paths, so it must not bump on an unchanged refill.
    pub(crate) fn fill(&mut self, key: Option<BodyKey>, text: String) {
        self.land(key, text, None, false);
    }

    /// [`Self::fill`] with what a read answered: the recipients of a
    /// conversation member, and whether the body was cut.
    pub(crate) fn land(
        &mut self,
        key: Option<BodyKey>,
        text: String,
        recipients: Option<MemberRecipients>,
        truncated: bool,
    ) {
        if self.key != key || self.text != text || self.truncated != truncated {
            self.epoch = self.epoch.wrapping_add(1);
        }
        let same_message = match (&self.key, &key) {
            (Some((a, e, _)), Some((b, f, _))) => (a, e) == (b, f),
            _ => false,
        };
        if !same_message {
            self.quotes_open = false;
        }
        self.key = key;
        self.text = text;
        self.recipients = recipients;
        self.truncated = truncated;
        self.stale = false;
    }

    /// The member recipients the memo holds for `key`, if it holds any.
    pub(crate) fn recipients(&self, key: &Option<BodyKey>) -> Option<&MemberRecipients> {
        self.recipients.as_ref().filter(|_| &self.key == key)
    }

    /// Mark the body stale when it is the one of the store row `row_id` of
    /// the account at `account_index`, so the step before the next frame
    /// reads it again while the pane keeps showing it; any other body stays.
    pub(crate) fn forget_message(&mut self, account_index: usize, row_id: i64) {
        if let Some((index, EntryKey::Msg(msg), _)) = &self.key {
            if *index == account_index && msg.row_id() == row_id {
                self.stale = true;
            }
        }
    }
}

/// One-slot memo of the parsed invite behind the preview pane (#0038 scope
/// item 6).
///
/// The sibling of [`PreviewBody`], keyed the same way and refreshed in the
/// same place, for the same reason: the event card is needed for the message
/// under the cursor and for no other, so its ics blob is read and parsed once
/// per cursor move instead of once per mailbox row. `EmailEntry.is_invite`
/// answers the list badge without any of this, so a mailbox of invites still
/// loads with zero blob reads.
///
/// The parsed event is the ics folded with the replies the store holds
/// (`mp_core::reconcile`), so the card shows the same attendee statuses the
/// agenda does.
#[derive(Debug, Default, Clone)]
pub struct PreviewInvite {
    key: Option<BodyKey>,
    event: Option<mp_core::types::EventFrontmatter>,
}

impl PreviewInvite {
    /// The memoised event, `None` when the selected message is not an invite.
    pub fn event(&self) -> Option<&mp_core::types::EventFrontmatter> {
        self.event.as_ref()
    }

    /// True when the memo already answers for `key`.
    pub(crate) fn holds(&self, key: &Option<BodyKey>) -> bool {
        &self.key == key
    }

    /// Park `event` as the invite for `key`.
    pub(crate) fn fill(
        &mut self,
        key: Option<BodyKey>,
        event: Option<mp_core::types::EventFrontmatter>,
    ) {
        self.key = key;
        self.event = event;
    }
}

/// One-slot memo of the attachments the reader's chips name (PERSO-429).
///
/// The sibling of [`PreviewInvite`], keyed and refreshed the same way: the
/// row carries only `has_attachments`, so the names and sizes are read with
/// one `message.attachments` for the message under the cursor, and only for
/// one that has any. `None` in the slot is a list not known (no daemon, or a
/// failed read), which the reader shows as one chip without a name.
#[derive(Debug, Default, Clone)]
pub struct PreviewAttachments {
    key: Option<BodyKey>,
    attachments: Option<Vec<mp_protocol::attachment::MessageAttachment>>,
}

impl PreviewAttachments {
    /// The memoised list, `None` when it is not known.
    pub fn attachments(&self) -> Option<&[mp_protocol::attachment::MessageAttachment]> {
        self.attachments.as_deref()
    }

    /// True when the memo already answers for `key`.
    pub(crate) fn holds(&self, key: &Option<BodyKey>) -> bool {
        &self.key == key
    }

    /// Park `attachments` as the list for `key`.
    pub(crate) fn fill(
        &mut self,
        key: Option<BodyKey>,
        attachments: Option<Vec<mp_protocol::attachment::MessageAttachment>>,
    ) {
        self.key = key;
        self.attachments = attachments;
    }
}

/// The short name a row and the header pane show for a `From`: its display
/// name unquoted and unescaped (`"Doe, Jane" <j@x>` shows `Doe, Jane`), else
/// its address, read off the mailbox the daemon matches a block on
/// ([`mp_core::parse::sender_display_name`]).
pub fn extract_display_name(from: &str) -> String {
    mp_core::parse::sender_display_name(from)
}

/// The short name of the first recipient of a `To` list, as
/// [`extract_display_name`] shows a sender; empty for an empty list.
pub fn first_recipient_name(to: &str) -> String {
    mp_core::addresses::split_addresses(to)
        .first()
        .map(|first| extract_display_name(first))
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// App types
// ---------------------------------------------------------------------------

/// Whether an account can reach its server, as the daemon's
/// `account.credentials` reports it: the presence of a password or a token,
/// never its value.
///
/// The TUI loaded every account's IMAP and SMTP configuration itself before
/// the daemon leftovers' follow-up, passwords included, only to ask whether
/// the load succeeded. The secrets are the daemon's; this is
/// the answer to that one question.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Credentials {
    /// The account can log in to IMAP: an IMAP password, or the SMTP
    /// password it falls back to.
    pub imap: bool,
    /// The account can submit over SMTP: an SMTP password.
    pub smtp: bool,
    /// The account's server calendar needs a scope its sign-in was not
    /// granted (`missing_scopes`, PERSO-200): the Calendar view's banner.
    pub calendar_scope_missing: bool,
    /// The account's login the server rejected, whose refusal the daemon
    /// still holds, so it is not making it again (the first of
    /// `rejected_logins`, PERSO-296): the sidebar's and the account picker's
    /// mark.
    pub rejected_login: Option<mp_protocol::account::RejectedLogin>,
    /// The account's IMAP and SMTP logins use one password (PERSO-297), so
    /// the command that sets it after a refusal names no kind. False when an
    /// older daemon does not say, which names the kind, right in every case.
    pub shared_password: bool,
}

impl Credentials {
    /// What one `account.credentials` entry says the account can use.
    pub fn from_wire(entry: &mp_protocol::account::AccountCredential) -> Self {
        let calendar_scope_missing = !entry.missing_scopes.is_empty();
        match entry.auth_method.as_str() {
            "password" => {
                let smtp = entry.smtp_password.unwrap_or(false);
                Self {
                    imap: entry.imap_password.unwrap_or(false) || smtp,
                    smtp,
                    calendar_scope_missing,
                    rejected_login: entry.rejected_logins.first().copied(),
                    shared_password: entry.shared_password.unwrap_or(false),
                }
            }
            // A Graph account has neither transport; `graph_configured` is
            // its question. An account naming the retired `oauth2` mode has
            // none left at all.
            _ => Self {
                calendar_scope_missing,
                rejected_login: entry.rejected_logins.first().copied(),
                ..Self::default()
            },
        }
    }
}

/// Whether a Graph account's configuration names the app registration it signs
/// in with: `[accounts.oauth2]` with a client id and a tenant id. Read from the
/// configuration alone, which is all the TUI's former `GraphConfig::load`
/// looked at.
pub fn graph_configured(account: &mp_core::config::AccountConfig) -> bool {
    account.auth_method == mp_core::config::AuthMethod::Graph
        && account
            .oauth2
            .as_ref()
            .is_some_and(|o| !o.client_id.is_empty() && !o.tenant_id.is_empty())
}

/// Per-account TUI state (config, caches, cursor positions).
pub struct AccountState {
    pub account_config: mp_core::config::AccountConfig,
    /// What `account.credentials` answered for this account, `None` until it
    /// lands (the account's background open asks for it, P5-U4's thread) or
    /// when it could not be asked. Unknown is not refused client-side: the
    /// daemon decides, and words its own refusal.
    pub credentials: Option<Credentials>,
    pub archive_server_name: String,
    pub drafts_dir: Option<PathBuf>,
    pub mailboxes: Vec<MailboxInfo>,
    pub mailbox_counts: Vec<usize>,
    /// The unread count `mailbox.list` answers per mailbox, index-aligned
    /// with `mailboxes` like `mailbox_counts` (PERSO-429).
    pub mailbox_unread: Vec<usize>,
    /// Per-mailbox cache of parsed entries. `Arc` so switching mailboxes
    /// or accounts shares the allocation with `App::emails` instead of
    /// deep-cloning thousands of entries (P2); see
    /// `App::with_emails_mut` for the mutation strategy.
    pub email_cache: Vec<Option<Arc<Vec<EmailEntry>>>>,
    pub sidebar_index: usize,
    pub active_mailbox: usize,
    pub list_index: usize,
    /// Identity of the email `list_index` pointed at when this account was
    /// parked. `list_index` alone is a bare position, so a list that grew
    /// or re-sorted while the account was in the background would put the
    /// cursor on a different email on switch-back; `App::restore_cursor`
    /// re-anchors on this reference and falls back to `list_index`.
    pub cursor_ref: Option<CursorAnchor>,
    pub headers_scroll: u16,
    pub preview_scroll: u16,
    pub selection: std::collections::HashSet<EntryKey>,
    pub search_query: String,
    pub has_unseen: bool,
    /// Whether this account's store has not yet been opened in the background
    /// (#0003 two-phase startup). `AccountState::new` no longer opens the
    /// store -- the per-account `PRAGMA integrity_check` (~240 ms on a 44 MB
    /// store) used to sum serially before the first paint. It starts `true`,
    /// with `mailbox_counts` all-zero, and is cleared by
    /// `BgResult::AccountOpened` once the background open has read the real
    /// counts. A bootstrap that reports the runtime opening or blocked sets it
    /// again, and the `account.state_changed` to `ready` that follows clears
    /// it and recounts. The sidebar shows a loading marker while it is set.
    pub opening: bool,
    /// Whether the daemon reports this account's runtime as `blocked`: it
    /// cannot serve, for instance because another engine holds its lock.
    /// From the bootstrap snapshot and each `account.state_changed`, so the
    /// account picker can say `blocked` rather than `opening`, as the
    /// desktop's does. Independent of [`Self::opening`], which is the counts'
    /// loading marker: a ready account whose runtime later blocks keeps its
    /// counts and still says so.
    pub blocked: bool,
    /// Outcome of this account's last completed sync (#0071). Written when
    /// that account's own `BgResult::Fetch`/`BgResult::Sync` lands, so it
    /// survives every later success of a *different* account: the exact race
    /// #0068 lost. Session-scoped, never read from disk.
    pub sync_health: mp_core::sync_health::SyncHealth,
    /// The messages the sync has given up on for now (PERSO-334), as the
    /// bootstrap's `sync_health` or the account's last `sync.completed` that
    /// ran listed them: what the sidebar warns about until they arrive.
    pub given_up: Vec<mp_protocol::events::GivenUpMessage>,
}

impl AccountState {
    pub fn new(account_config: mp_core::config::AccountConfig) -> Self {
        let archive_server_name = account_config
            .mailboxes
            .archive
            .as_ref()
            .map(|m| m.server.as_str())
            .unwrap_or("Archive")
            .to_string();
        let drafts_dir = Some(mp_core::config::drafts_dir(&account_config.name));

        let mut span = mp_core::timing::TimingSpan::with_context(
            "AccountState::new",
            account_config.name.clone(),
        );
        // No store is opened here (#0003 two-phase startup). The grouped count
        // query and the outbox read both open `store.sqlite3`, and the first
        // open of each file runs the full `PRAGMA integrity_check` (~240 ms on
        // a 44 MB store); summed serially across accounts that was ~1.2 s of
        // blank terminal before the first paint. `build_mailboxes` is
        // config-only and cheap, so the sidebar shape is known immediately;
        // the counts start at zero, the outbox empty, and `opening` marks the
        // account as not-yet-read. `run_loop` spawns one background open per
        // account after the first `terminal.draw`, and `BgResult::AccountOpened`
        // fills the real counts, refreshes the outbox and clears `opening`.
        let mailboxes = build_mailboxes(&account_config);
        let n = mailboxes.len();
        span.mark(&format!("built {} mailbox(es), store open deferred", n));

        Self {
            account_config,
            credentials: None,
            archive_server_name,
            drafts_dir,
            mailboxes,
            mailbox_counts: vec![0; n],
            mailbox_unread: vec![0; n],
            email_cache: vec![None; n],
            sidebar_index: 0,
            active_mailbox: 0,
            list_index: 0,
            cursor_ref: None,
            headers_scroll: 0,
            preview_scroll: 0,
            selection: std::collections::HashSet::new(),
            search_query: String::new(),
            has_unseen: false,
            opening: true,
            blocked: false,
            sync_health: mp_core::sync_health::SyncHealth::default(),
            given_up: Vec::new(),
        }
    }

    /// A minimal account named `name` for tests: no backend, no mailboxes,
    /// already open. A struct literal rather than [`AccountState::new`].
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_tests(name: &str) -> Self {
        Self {
            account_config: mp_core::config::AccountConfig {
                name: name.to_string(),
                ..Default::default()
            },
            credentials: None,
            archive_server_name: "Archive".to_string(),
            drafts_dir: None,
            mailboxes: Vec::new(),
            mailbox_counts: Vec::new(),
            mailbox_unread: Vec::new(),
            email_cache: Vec::new(),
            sidebar_index: 0,
            active_mailbox: 0,
            list_index: 0,
            cursor_ref: None,
            headers_scroll: 0,
            preview_scroll: 0,
            selection: std::collections::HashSet::new(),
            search_query: String::new(),
            has_unseen: false,
            opening: false,
            blocked: false,
            sync_health: mp_core::sync_health::SyncHealth::default(),
            given_up: Vec::new(),
        }
    }

    pub fn is_graph(&self) -> bool {
        self.account_config.auth_method == mp_core::config::AuthMethod::Graph
    }

    /// Whether the account can sync over IMAP, as far as this client knows:
    /// never for a Graph account, and yes while `account.credentials` has not
    /// answered, since the daemon is the one that refuses.
    pub fn has_imap(&self) -> bool {
        !self.is_graph() && self.credentials.is_none_or(|c| c.imap)
    }

    /// Whether the account can submit over SMTP, on the same terms as
    /// [`Self::has_imap`].
    pub fn has_smtp(&self) -> bool {
        !self.is_graph() && self.credentials.is_none_or(|c| c.smtp)
    }

    /// Whether the account is a Graph account whose app registration is
    /// configured.
    pub fn has_graph(&self) -> bool {
        graph_configured(&self.account_config)
    }
}

/// Result from a background CLI operation.
#[derive(Debug)]
pub enum BgResult {
    Fetch {
        account_index: usize,
        result: Result<String, String>,
        /// The queued mutations the pass's drains rolled back, its
        /// `failed_mutations`; zero on failure.
        rolled_back: u64,
    },
    Sync {
        account_index: usize,
        result: Result<String, String>,
        /// As [`BgResult::Fetch`]'s.
        rolled_back: u64,
    },
    /// A quick or a full pass this window started settled `cancelled`
    /// (PERSO-321): no outcome, and no failure of the account's sync.
    SyncCancelled {
        /// The account's name, which the line names.
        account: String,
    },
    /// A send settled: its line and the level it is said at, a send the
    /// outbox retries on its own a warning (PERSO-330), or why it failed.
    Send {
        account_index: usize,
        result: Result<(String, StatusLevel), String>,
    },
    /// An attendee RSVP (#0029) finished sending its METHOD:REPLY.
    Rsvp {
        account_index: usize,
        result: Result<String, String>,
    },
    /// `event.create` settled (PERSO-255): the status line, or why it failed.
    EventCreated {
        operation_id: String,
        result: Result<String, String>,
    },
    /// `calendar.freebusy` settled (PERSO-255): the event form's
    /// availability rows, or why there are none.
    FreeBusy {
        operation_id: String,
        result: Result<mp_protocol::calendar::CalendarFreeBusyResult, String>,
    },
    /// `event.update`, `event.cancel` or `event.delete` settled (PERSO-255):
    /// the status line, or why it failed.
    EventChanged {
        operation_id: String,
        result: Result<String, String>,
    },
    SendApproved {
        account_index: usize,
        result: Result<String, String>,
    },
    // Archive / Move / Delete / ToggleRead / ToggleFlag are gone (#0039):
    // a mutation no longer fires a per-op server thread that reports back
    // here. It enqueues into the durable `pending_ops` queue and the daemon's
    // drain retires it about 1.5 s after the account's last mutation (#0133),
    // surfacing failures as a `mutations.rolled_back` event or through a
    // tick's sync result rather than a dedicated BgResult.
    /// A `message.search_server` settled (`LST-08`, #0126).
    ///
    /// The hits are not here: they streamed as `message.server_hit` events
    /// while it ran and are already in the list. What settles is
    /// `mp_protocol::listing::ServerSearchSettled`, which is the footer's
    /// count, the per-mailbox failures and the terms the local store answered
    /// (PERSO-131).
    ServerSearch {
        /// Matched against `App::server_search_generation`: a settle for a
        /// search the user has since re-submitted is stale and dropped
        /// (#0105).
        generation: u64,
        result: Result<serde_json::Value, String>,
    },
    /// A `contact.rebuild` settled (#0126).
    ///
    /// The payload is `{account, contacts, kept, saved, cache_path}`, which is
    /// everything the pre-daemon `App::refresh_contacts` rendered: `saved`
    /// decides between the refreshed line and the two refusals, and a written
    /// index is what the view asks the daemon for again. Carried raw rather than
    /// pre-rendered because the three outcomes have three status levels and
    /// one of them also replaces the loaded index; `tui::bg` is where that
    /// presentation lives.
    ContactsRebuilt {
        /// The account the rebuild was started for, so a settle that arrives
        /// after the user switched accounts does not paint another account's
        /// correspondents into the view.
        account_index: usize,
        result: Result<serde_json::Value, String>,
    },
    /// The active account's contact index, as `contact.search` answered an
    /// [`Action::LoadContacts`]. Dropped unless `generation` is the view's
    /// latest request and `account_index` still the active account.
    ContactsLoaded {
        account_index: usize,
        generation: u64,
        result: Result<crate::queries::ContactsAnswer, String>,
    },
    /// A server-only search hit was fetched and ingested into the store
    /// (#0104). `message_id` names the hit (indices shift when another hit is
    /// archived mid-flight); the result carries the new `messages.id` row.
    SearchHitFetched {
        generation: u64,
        message_id: String,
        result: Result<i64, String>,
    },
    /// A background `load_emails` query for one mailbox has
    /// finished (P1 step 2: the load blocks for seconds on large
    /// mailboxes, so it runs off the UI thread). Applied only while
    /// `generation` still matches `App::mailbox_load_generation` --
    /// stale/out-of-order results are dropped (see
    /// `mailbox_loaded_disposition` in `tui/bg.rs`).
    MailboxLoaded {
        account_index: usize,
        mailbox_idx: usize,
        generation: u64,
        entries: Vec<EmailEntry>,
    },
    /// One account's store has been opened in the background and its real
    /// counts read (#0003 two-phase startup). `AccountState::new` defers the
    /// per-account store open (and its `PRAGMA integrity_check`) off the
    /// first-paint path; `run_loop` spawns one open per account after the
    /// first `terminal.draw`, and this carries the grouped mailbox counts back
    /// so the sidebar fills in. The handler clears `AccountState::opening`,
    /// loads the active account's open mailbox, and kicks the startup
    /// auto-fetch for that account (once the store is known good, not before).
    /// The store open runs the integrity check and, on failure, the
    /// drop-and-rebuild path (#0066) exactly as a foreground open would -- only
    /// the thread it runs on changed.
    ///
    /// It carried the outbox badge too until P5-U10d (#0126). That badge left
    /// with the status bar, so `AccountState::outbox` was written here and on
    /// every sync completion and read nowhere; what a badge would read today
    /// is the bootstrap snapshot's `outbox` section and
    /// `Change::OutboxCounts`, both of which are on the wire already.
    ///
    /// `credentials` is the account's `account.credentials` answer, asked on
    /// the same thread before the counts, so it lands before the auto-fetch
    /// decides whether the account has a server to reach; `None` when the
    /// daemon could not be asked.
    AccountOpened {
        account_index: usize,
        counts: crate::queries::MailboxCounts,
        credentials: Option<Credentials>,
    },
}

/// A mailbox target for server search.
#[derive(Debug, Clone)]
pub struct SearchTarget {
    pub server_name: String,
    pub label: String,
}

/// What the search overlay says its hits are in (PERSO-273): the order the
/// daemon echoed for each pass that listed hits. Two passes that echoed the
/// same date order are one list merged in it, which reads plainly `newest
/// first`; when the two differ (a server gives no score, so it answers
/// `relevance` newest first) the server's hits follow the local pass's, and
/// the label says so, the local pass's order first. `None` when neither pass
/// listed a hit.
pub fn search_order_label(
    local: Option<mp_protocol::listing::SearchOrder>,
    server: Option<mp_protocol::listing::SearchOrder>,
) -> Option<String> {
    match (local, server) {
        (Some(local), Some(server)) if local != server => Some(format!(
            "{}, then the server's {}",
            local.describe(),
            server.describe()
        )),
        (Some(order), _) | (None, Some(order)) => Some(order.describe().to_string()),
        (None, None) => None,
    }
}

/// The search the overlay last ran, which `S` runs again in the next order
/// (PERSO-273): the fields of [`Action::ServerSearch`], kept as it was
/// submitted, so a form edited since and not searched does not leak in.
#[derive(Debug, Clone)]
pub struct LastSearch {
    pub query: mp_core::search::Query,
    pub targets: Option<Vec<SearchTarget>>,
    pub local_mailbox: Option<String>,
}

/// A single server search result held in memory.
///
/// It used to carry the path it had been saved to; nothing saves a hit to a
/// file any more (#0038), and naming one without a file is #0050's selector.
#[derive(Debug, Clone)]
pub struct SearchResultEntry {
    pub entry: EmailEntry,
    pub fetched: FetchedEmail,
    pub source_label: String,
    /// The hit's `seq` in its server search's stream, which the settle's
    /// `hit_order` orders the server's hits by (PERSO-273); `None` for a hit
    /// of the local pass, which the store answered in its own order.
    pub seq: Option<u64>,
    /// A local hit's uid in the mailbox `source_label` names, which is how a
    /// `state.remove` of its message names it (PERSO-286); `None` for a
    /// server hit, whose wire carries no uid.
    pub uid: Option<i64>,
}

/// Which control of the Outlook-shape server-search form (#0086b) is focused,
/// or the results list once a search has returned hits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchOverlayFocus {
    /// One of the form's structured / advanced controls.
    Field(SearchField),
    /// The results list (only reachable once there are hits).
    List,
}

/// The fields of the server-search form (#0086b), in Tab order. The Outlook
/// shape trimmed to the #0086 decisions: a scope toggle (no All-Accounts), the
/// four text fields, two custom date fields, an attachment toggle, and the
/// raw-grammar Advanced power lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchField {
    /// Search In: Current Mailbox / Current Account (toggle).
    Scope,
    From,
    To,
    Subject,
    /// Free text (incl. OR groups / phrases); lowers to `Text` clauses.
    Keywords,
    /// `after:` custom date (YYYY-MM-DD).
    After,
    /// `before:` custom date (YYYY-MM-DD).
    Before,
    /// Attachment toggle -> `Term::HasAttachment`.
    Attachment,
    /// Raw #0086a grammar; when non-empty it takes over and the structured
    /// fields are greyed / ignored.
    Advanced,
}

impl SearchField {
    pub fn label(&self) -> &'static str {
        match self {
            SearchField::Scope => "Search In",
            SearchField::From => "From",
            SearchField::To => "To",
            SearchField::Subject => "Subject",
            SearchField::Keywords => "Keywords",
            SearchField::After => "After",
            SearchField::Before => "Before",
            SearchField::Attachment => "Attachment",
            SearchField::Advanced => "Advanced",
        }
    }

    /// True for the free-text fields that accept typed characters. The scope
    /// and attachment toggles are flipped, not typed into.
    pub fn is_text(&self) -> bool {
        !matches!(self, SearchField::Scope | SearchField::Attachment)
    }

    pub fn next(&self) -> Self {
        match self {
            SearchField::Scope => SearchField::From,
            SearchField::From => SearchField::To,
            SearchField::To => SearchField::Subject,
            SearchField::Subject => SearchField::Keywords,
            SearchField::Keywords => SearchField::After,
            SearchField::After => SearchField::Before,
            SearchField::Before => SearchField::Attachment,
            SearchField::Attachment => SearchField::Advanced,
            SearchField::Advanced => SearchField::Scope,
        }
    }

    pub fn prev(&self) -> Self {
        match self {
            SearchField::Scope => SearchField::Advanced,
            SearchField::From => SearchField::Scope,
            SearchField::To => SearchField::From,
            SearchField::Subject => SearchField::To,
            SearchField::Keywords => SearchField::Subject,
            SearchField::After => SearchField::Keywords,
            SearchField::Before => SearchField::After,
            SearchField::Attachment => SearchField::Before,
            SearchField::Advanced => SearchField::Attachment,
        }
    }
}

/// Scope of a server search (#0086b, Q3: per-account only; no All-Accounts).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchScope {
    /// Just the focused mailbox.
    CurrentMailbox,
    /// Every mailbox of the current account.
    CurrentAccount,
}

impl SearchScope {
    pub fn label(&self) -> &'static str {
        match self {
            SearchScope::CurrentMailbox => "Current Mailbox",
            SearchScope::CurrentAccount => "Current Account",
        }
    }

    pub fn toggled(&self) -> Self {
        match self {
            SearchScope::CurrentMailbox => SearchScope::CurrentAccount,
            SearchScope::CurrentAccount => SearchScope::CurrentMailbox,
        }
    }
}

/// Scratch state for the Outlook-shape server-search form (#0086b).
///
/// The form builds a [`mp_core::search::Query`] AST directly (no string
/// concatenation) and routes it through the same lowering path the CLI uses:
/// the free-text `keywords` field is parsed by [`mp_core::search::parse`] and the
/// structured fields become [`mp_core::search::Flags`], so both feed
/// [`mp_core::search::from_cli`]. The `advanced` line, when non-empty, takes over
/// entirely and is parsed on its own.
#[derive(Debug, Clone, Default)]
pub struct SearchForm {
    pub scope: SearchScopeState,
    pub from: String,
    pub to: String,
    pub subject: String,
    pub keywords: String,
    pub after: String,
    pub before: String,
    pub attachment: bool,
    pub advanced: String,
}

/// Wrapper so [`SearchForm`] can `derive(Default)` with a sensible scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchScopeState(pub SearchScope);

impl Default for SearchScopeState {
    fn default() -> Self {
        SearchScopeState(SearchScope::CurrentAccount)
    }
}

impl SearchForm {
    /// The fields as `mp_core`'s form lowering reads them, the one the
    /// desktop's Server Search dialog and list header call too.
    pub fn fields(&self) -> mp_core::search::SearchFields {
        mp_core::search::SearchFields {
            from: self.from.clone(),
            to: self.to.clone(),
            subject: self.subject.clone(),
            keywords: self.keywords.clone(),
            after: self.after.clone(),
            before: self.before.clone(),
            attachment: self.attachment,
            advanced: self.advanced.clone(),
        }
    }

    /// True when the Advanced line is the active input (it takes precedence
    /// over every structured field once it holds anything non-blank).
    pub fn advanced_active(&self) -> bool {
        !self.advanced.trim().is_empty()
    }

    /// True when nothing has been entered anywhere: neither the Advanced line
    /// nor any structured field nor the attachment toggle. An empty form is a
    /// no-op (Enter does not dispatch a search).
    pub fn is_blank(&self) -> bool {
        self.fields().is_blank()
    }

    /// A mutable handle to the text of the focused field, or `None` for the
    /// toggles (scope / attachment) which are flipped rather than typed into.
    pub fn text_field_mut(&mut self, field: SearchField) -> Option<&mut String> {
        match field {
            SearchField::From => Some(&mut self.from),
            SearchField::To => Some(&mut self.to),
            SearchField::Subject => Some(&mut self.subject),
            SearchField::Keywords => Some(&mut self.keywords),
            SearchField::After => Some(&mut self.after),
            SearchField::Before => Some(&mut self.before),
            SearchField::Advanced => Some(&mut self.advanced),
            SearchField::Scope | SearchField::Attachment => None,
        }
    }

    /// Build the [`mp_core::search::Query`] this form describes, through
    /// [`mp_core::search::SearchFields::build_query`]: an active Advanced line
    /// is parsed on its own, otherwise `keywords` is the positional grammar
    /// and the rest are flags. Returns the `ParseError` / validation message
    /// verbatim for the overlay to surface, and `Ok(None)` for a blank form.
    pub fn build_query(&self) -> Result<Option<mp_core::search::Query>, String> {
        self.fields().build_query()
    }
}

// ---------------------------------------------------------------------------
// Compose wizard
// ---------------------------------------------------------------------------

/// Which field of the compose wizard is currently focused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeField {
    To,
    Cc,
    Bcc,
    Subject,
    /// The signature selector (#0106). Not a text input: cycling picks among
    /// the account's named signatures, and `e` edits the selected one in
    /// `$EDITOR`. Always participates in field navigation.
    Signature,
    /// The optional inline body (#0097). Multi-line and the last field before
    /// submit: a non-empty body is written straight into the draft, an empty
    /// one falls back to opening `$EDITOR` on the draft.
    Body,
}

impl ComposeField {
    pub fn label(&self) -> &'static str {
        match self {
            ComposeField::To => "To",
            ComposeField::Cc => "Cc",
            ComposeField::Bcc => "Bcc",
            ComposeField::Subject => "Subject",
            ComposeField::Signature => "Signature",
            ComposeField::Body => "Body",
        }
    }

    pub fn is_address(&self) -> bool {
        matches!(
            self,
            ComposeField::To | ComposeField::Cc | ComposeField::Bcc
        )
    }

    pub fn next(&self) -> Self {
        match self {
            ComposeField::To => ComposeField::Cc,
            ComposeField::Cc => ComposeField::Bcc,
            ComposeField::Bcc => ComposeField::Subject,
            ComposeField::Subject => ComposeField::Signature,
            ComposeField::Signature => ComposeField::Body,
            ComposeField::Body => ComposeField::To,
        }
    }

    pub fn prev(&self) -> Self {
        match self {
            ComposeField::To => ComposeField::Body,
            ComposeField::Cc => ComposeField::To,
            ComposeField::Bcc => ComposeField::Cc,
            ComposeField::Subject => ComposeField::Bcc,
            ComposeField::Signature => ComposeField::Subject,
            ComposeField::Body => ComposeField::Signature,
        }
    }
}

/// Wizard mode: blank new draft, forward of a stored message, or edit of the
/// recipient/subject fields of an existing draft in place.
///
/// Both non-blank modes name their subject on the substrate that owns it
/// (#0052): a forward carries the [`MessageRef`] of the row it quotes, the way
/// `mp draft forward <selector>` names a row, and an edit carries the draft's `id:`,
/// which the drafts index turns into a path at the moment it is needed. A
/// cached path would be a second copy of an answer the index already owns, and
/// `$EDITOR` can rename the file between opening the wizard and submitting it.
#[derive(Debug, Clone)]
pub enum ComposeMode {
    New,
    /// `as_attachment` is `cF`: the forward carries the message as its `.eml`
    /// instead of its parts (`mp draft forward --as-attachment`, PERSO-174).
    Forward {
        msg: MessageRef,
        as_attachment: bool,
    },
    /// A forward from the search overlay's `w` or `cF`, of a hit the store
    /// holds or of a server-only one, which asks for the recipients first as
    /// the list's forward does and returns to the overlay afterwards
    /// (PERSO-155). Boxed, since every overlay carries the wizard's size.
    SearchForward(Box<SearchForward>),
    EditDraft {
        id: String,
    },
}

/// The source of [`ComposeMode::SearchForward`].
#[derive(Debug, Clone)]
pub struct SearchForward {
    pub address: MessageAddress,
    /// The `FW:` subject the hit's own subject makes, since a server-only
    /// hit has no row to read it from.
    pub subject: String,
    /// `cF`: the forward carries the message as its `.eml`.
    pub as_attachment: bool,
}

/// The message a key acts on: a stored row, or a server-search hit the store
/// holds no row for, addressed as `message.fetch` addresses it, by its
/// `Message-ID` and the sidebar label of the mailbox it was found in.
///
/// Every daemon call a key makes takes either (PERSO-155), so a server-only
/// hit opens, saves, exports and forwards through the same calls as a row,
/// and the daemon reads the hit from the server's copy without ingesting it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MessageAddress {
    Row(i64),
    Hit { message_id: String, mailbox: String },
}

/// A fuzzy-matched contact suggestion under the focused address field.
#[derive(Debug, Clone)]
pub struct ComposeSuggestion {
    pub address: String,
    pub display_name: String,
    /// Tier marker for visual: 0=received, 1=sent-cc, 2=sent-to.
    pub tier: u8,
}

/// State for the compose wizard overlay.
pub struct ComposeWizard {
    pub mode: ComposeMode,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    /// The inline body typed in the wizard (#0097). Multi-line: `Enter` on the
    /// Body field inserts a newline rather than submitting. Only a `New`
    /// compose exposes it (see [`ComposeWizard::has_body_field`]); a non-empty
    /// value is written into the draft body and skips the `$EDITOR` round-trip.
    pub body: String,
    pub focus: ComposeField,
    /// The currently selected signature name (#0106), or `None` for the account
    /// default / no signature. Shown on the Signature field and resolved to
    /// Markdown when the draft is written or re-spliced.
    pub signature_name: Option<String>,
    /// The signature name the wizard opened with (#0106). An `EditDraft` submit
    /// only re-splices the body when the selection changed from this, so a plain
    /// recipient edit never disturbs the signature block.
    pub signature_initial: Option<String>,
    /// Whether `e` / `Ctrl+E` on the Signature field has opened the file in
    /// `$EDITOR` during this wizard (#0107). The selection is then unchanged
    /// but its content is not, so an `EditDraft` submit still has to re-splice
    /// the block; see [`ComposeWizard::signature_needs_respice`].
    pub signature_edited: bool,
    /// The signature names, loaded from the signatures directory when the
    /// wizard opens (#0106, #0107). Empty when none exist; the field then shows
    /// "(none)" and cycling/edit are no-ops.
    pub available_signatures: Vec<String>,
    /// Fuzzy-matched suggestions for the currently-focused field
    /// (empty for Subject/Body or when no cache exists).
    pub suggestions: Vec<ComposeSuggestion>,
    pub suggestion_idx: usize,
    /// The contact index for the active account, loaded once when the
    /// wizard opens. `None` means "no cache yet — run rebuild first".
    /// Boxed so the index does not size every [`Overlay`] variant.
    pub contacts: Option<Box<mp_core::contacts::ContactIndex>>,
}

impl ComposeWizard {
    /// Whether the inline body field participates in this wizard (#0097).
    ///
    /// Only a brand-new draft can take an inline body: `Forward` always opens
    /// `$EDITOR` on the quoted draft, and `EditDraft` only rewrites the header
    /// fields in place. Field navigation skips `Body` when this is false, so
    /// the field never receives focus outside a `New` compose.
    pub fn has_body_field(&self) -> bool {
        matches!(self.mode, ComposeMode::New)
    }

    /// Whether an `EditDraft` submit must rewrite the draft's signature block.
    ///
    /// Either the selection moved off what the wizard opened with, or the
    /// selected file itself was edited from the wizard (#0107): the draft then
    /// still carries the pre-edit block, and only a re-splice replaces it.
    pub fn signature_needs_respice(&self) -> bool {
        self.signature_edited || self.signature_name != self.signature_initial
    }

    /// The field after `focus` in Tab order, skipping `Body` when this wizard
    /// has no body field.
    pub fn next_field(&self) -> ComposeField {
        let next = self.focus.next();
        if next == ComposeField::Body && !self.has_body_field() {
            next.next()
        } else {
            next
        }
    }

    /// The field before `focus` in Tab order, skipping `Body` when this wizard
    /// has no body field.
    pub fn prev_field(&self) -> ComposeField {
        let prev = self.focus.prev();
        if prev == ComposeField::Body && !self.has_body_field() {
            prev.prev()
        } else {
            prev
        }
    }
}

/// Which pane currently has focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Focus {
    Sidebar,
    #[default]
    List,
    Headers,
    Preview,
    Search,
    ComposeWizard,
}

/// A text input that holds the keyboard on the surface without an overlay
/// ([`App::text_input`]): every key goes to it, a character, Space included,
/// into its text, until Enter or Esc.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextInput {
    /// The Mail list's metadata filter (`fm`).
    MailFilter,
    /// The jump-to-date prompt of the Mail list and of the Calendar view
    /// (`gt`, #0017).
    JumpDate,
    /// The attach-file prompt on a Drafts row (`ta`, #0098).
    AttachFile,
    /// The note prompt over the Mail list (`n`, PERSO-315).
    Note,
    /// The Contacts view's fuzzy search (`/`, #0033).
    ContactsSearch,
}

impl TextInput {
    /// Every text input, in the order `App::text_input` asks for them.
    pub const ALL: [TextInput; 5] = [
        TextInput::MailFilter,
        TextInput::JumpDate,
        TextInput::AttachFile,
        TextInput::Note,
        TextInput::ContactsSearch,
    ];
}

/// The active top-level view (#0033). `Mail` is the full email client (the
/// original TUI); `Contacts` (#0033) and `Calendar` (#0034) are the two
/// content panes. Each owns its state (`MailView` / `ContactsView` /
/// `CalendarView`) on `App`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    Mail,
    Contacts,
    Calendar,
}

impl View {
    /// The three views, in the order of their `KEYMAP` rows.
    pub const ALL: &'static [View] = &[View::Mail, View::Contacts, View::Calendar];

    /// The leader continuation key that switches to this view (`Space <key>`).
    pub fn switch_key(self) -> char {
        match self {
            View::Mail => 'm',
            View::Contacts => 'c',
            View::Calendar => 'a',
        }
    }
}

/// Snapshot of the mail view's proxy state (#0033).
///
/// Mirrors the `AccountState` proxy pattern: the mail view's working fields
/// live *flat* on `App` (so the ~550 existing call sites are untouched), and
/// this struct is where they are parked when the user switches to another
/// view and restored when they switch back. `App::save_to_mail_view` /
/// `App::load_from_mail_view` are the sync points, exactly like
/// `save_to_account` / `load_from_account`.
///
/// Only the *transient* mail-view state that is not already account-proxied
/// needs parking (focus + the pending leader). The account-proxied fields
/// (`emails`, `mailboxes`, cursor, selection, ...) are restored from the
/// active `AccountState` on demand and never diverge across a view switch, so
/// they do not need duplicating here.
#[derive(Debug, Clone, Default)]
pub struct MailView {
    pub focus: Focus,
}

/// State for the Contacts view (#0033).
///
/// A read-only list + fuzzy search + detail pane over the local contacts index
/// (`mp_core::contacts`). Sibling of [`MailView`]: it owns the Contacts view's
/// transient state and lives on `App` beside `mail_view`. The index is loaded
/// lazily from the on-disk cache the first time the user switches to the view
/// (`App::ensure_contacts_loaded`); a manual refresh key rebuilds it.
///
/// `matches` is the ordered list of contact addresses currently shown (the
/// result of fuzzy-matching `query` against `index`), recomputed whenever the
/// query or index changes via `App::recompute_contact_matches`. `list_index`
/// indexes into `matches`; the detail pane shows `index.contacts[matches[list_index]]`.
#[derive(Debug, Clone, Default)]
pub struct ContactsView {
    /// True once the daemon has answered for the active account's index
    /// (whether or not it held a contact). Gates the lazy first-switch load.
    pub loaded: bool,
    /// True while a `contact.search` for the index is in flight.
    pub loading: bool,
    /// Bumped on every request; a `BgResult::ContactsLoaded` carrying another
    /// value is stale and dropped. Kept across an account switch, so an answer
    /// for the previous account cannot pass for a new request's.
    pub generation: u64,
    /// The active account's contact index, as `contact.search` ranked it.
    /// `None` means no contact yet (the pane shows a "run rebuild" hint).
    pub index: Option<mp_core::contacts::ContactIndex>,
    /// Incremental fuzzy-filter query (edited while `searching`).
    pub query: String,
    /// Whether the search input is focused (type-to-filter mode).
    pub searching: bool,
    /// Addresses of the current matches, in rank/score order.
    pub matches: Vec<String>,
    /// Cursor into `matches`.
    pub list_index: usize,
}

/// One event of the Calendar view, as `calendar.view` answers it (PERSO-200):
/// the neutral model, a server event or an invitation mail's, with its
/// account, calendar, times, attendees and own response.
pub use mp_protocol::calendar::{CalendarEvent, CalendarEventTime, CalendarInfo};

/// The zone the Calendar view lays its days out in.
pub use mp_core::calendar_model::Tz;

/// How many days an agenda shows after its first one, `mp calendar view`'s
/// default range.
pub const AGENDA_DAYS: u64 = 14;

/// The three layouts of the Calendar view (PERSO-200, D10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CalendarLayout {
    /// Day by day, only the days with events, all-day rows first.
    #[default]
    Agenda,
    /// One day on an hour grid.
    Day,
    /// The ISO week, Monday to Sunday, one column per day (calcure's model).
    Week,
}

impl CalendarLayout {
    /// The word the view's title and the status line use.
    pub fn label(self) -> &'static str {
        match self {
            CalendarLayout::Agenda => "agenda",
            CalendarLayout::Day => "day",
            CalendarLayout::Week => "week",
        }
    }

    /// The first and the last day, both included, this layout shows for the
    /// view anchored on `anchor`.
    pub fn days(self, anchor: chrono::NaiveDate) -> (chrono::NaiveDate, chrono::NaiveDate) {
        use chrono::{Datelike, Days};
        match self {
            CalendarLayout::Agenda => (anchor, anchor + Days::new(AGENDA_DAYS)),
            CalendarLayout::Day => (anchor, anchor),
            CalendarLayout::Week => {
                let monday = anchor - Days::new(u64::from(anchor.weekday().num_days_from_monday()));
                (monday, monday + Days::new(6))
            }
        }
    }

    /// How many days `h`/`l` move the anchor: a day on the day grid, a week
    /// on the week grid and on the agenda.
    pub fn step(self) -> u64 {
        match self {
            CalendarLayout::Day => 1,
            CalendarLayout::Agenda | CalendarLayout::Week => 7,
        }
    }
}

/// One selectable row of the Calendar view: an event on one of the days it
/// covers. An event over several days is an entry under each, which is how
/// the agenda lists it and the week grid draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CalendarEntry {
    pub day: chrono::NaiveDate,
    /// Index into [`CalendarView::events`].
    pub event: usize,
}

/// State for the Calendar view (#0034, PERSO-200).
///
/// The events of the days the layout shows, read through `calendar.view`
/// across every account, so the view is not scoped to the active account and
/// survives an account switch. `entries` is the cursor's list, recomputed by
/// `App::recompute_calendar_entries` from the events, the layout and the
/// anchor; `list_index` indexes it.
#[derive(Debug, Clone)]
pub struct CalendarView {
    /// True once the view has asked the daemon. Gates the lazy load.
    pub loaded: bool,
    pub layout: CalendarLayout,
    /// The day the view is about: the agenda's first day, the day of the day
    /// grid, a day of the week grid's week.
    pub anchor: chrono::NaiveDate,
    /// Today in [`Self::zone`], highlighted by every layout.
    pub today: chrono::NaiveDate,
    /// The zone the days run midnight to midnight in: the local one, which a
    /// test pins.
    pub zone: Tz,
    /// The events of the shown days, in `calendar.view`'s order.
    pub events: Vec<CalendarEvent>,
    /// Every calendar `calendar.list` names, for the tags and the calendars
    /// overlay.
    pub calendars: Vec<CalendarInfo>,
    /// The cursor's rows, see [`CalendarEntry`].
    pub entries: Vec<CalendarEntry>,
    /// Cursor into `entries`.
    pub list_index: usize,
    /// Why the last `calendar.view` failed, shown in place of the events.
    pub error: Option<String>,
    /// The event forms whose `event.create` is running, by operation id,
    /// kept so a failure reopens the form with what was typed.
    pub pending_forms: std::collections::HashMap<String, super::EventForm>,
    /// A form whose create failed while another overlay was up, or whose
    /// daemon restarted under it: `n` reopens it.
    pub kept_form: Option<super::EventForm>,
    /// The open event form's availability rows (PERSO-255).
    pub availability: super::Availability,
    /// The `D` confirmations whose `event.cancel` or `event.delete` is
    /// running, by operation id, kept so a failure asks again with the
    /// comment as typed.
    pub pending_removals: std::collections::HashMap<String, EventRemoveOverlay>,
    /// A confirmation whose cancel or delete failed while another overlay
    /// was up, or whose daemon restarted under it: `D` on its event opens
    /// it again.
    pub kept_removal: Option<EventRemoveOverlay>,
}

impl Default for CalendarView {
    fn default() -> Self {
        let zone = mp_core::calendar_model::local_zone();
        let today = super::calendar_now().with_timezone(&zone).date_naive();
        Self {
            loaded: false,
            layout: CalendarLayout::default(),
            anchor: today,
            today,
            zone,
            events: Vec::new(),
            calendars: Vec::new(),
            entries: Vec::new(),
            list_index: 0,
            error: None,
            pending_forms: std::collections::HashMap::new(),
            kept_form: None,
            availability: super::Availability::default(),
            pending_removals: std::collections::HashMap::new(),
            kept_removal: None,
        }
    }
}

/// The calendars overlay (`c` in the Calendar view, PERSO-200): every
/// calendar of every account with its visibility, which `Space` flips through
/// `calendar.set_visibility`.
#[derive(Debug, Clone)]
pub struct CalendarsOverlay {
    pub calendars: Vec<CalendarInfo>,
    pub selected: usize,
}

/// The reminders overlay (`R` from any view, PERSO-255): the reminders that
/// fired and wait, from [`App::reminders`](super::App::reminders), with the
/// cursor on one to snooze, dismiss or open.
#[derive(Debug, Clone, Default)]
pub struct RemindersOverlay {
    pub selected: usize,
}

/// The event card (`Enter` in the Calendar view, PERSO-200): the whole event,
/// scrollable, with the answer and the mail it came from one key away.
#[derive(Debug, Clone)]
pub struct EventCardOverlay {
    pub event: CalendarEvent,
    pub scroll: u16,
    /// Which attendee's proposed time `p` takes, counted among the
    /// proposals (PERSO-255); `Tab` moves it to the next.
    pub proposal: usize,
}

impl EventCardOverlay {
    pub fn new(event: CalendarEvent) -> Self {
        Self {
            event,
            scroll: 0,
            proposal: 0,
        }
    }

    /// The attendees who proposed a new time, in the card's order.
    pub fn proposals(&self) -> Vec<&mp_protocol::calendar::CalendarAttendee> {
        self.event
            .attendees
            .iter()
            .filter(|attendee| attendee.proposed_time.is_some())
            .collect()
    }

    /// The keys the card takes for this event, as `(keys, label)` pairs
    /// (PERSO-270): an invitation mail's event is answered or opened, the
    /// organizer of a proposed time uses it (`Tab` only with several to
    /// pick from), any other event is answered, edited or removed. The card's
    /// footer and the hint bar both read it, so they cannot disagree.
    pub fn key_hints(&self) -> Vec<(&'static str, &'static str)> {
        let proposals = self.proposals().len();
        let mut hints = if self.event.source.is_some() {
            vec![
                ("V", "respond"),
                ("m", "open the mail"),
                ("e", "open the .ics"),
            ]
        } else if self.event.is_organizer && proposals > 1 {
            vec![
                ("p", "use this time"),
                ("Tab", "next proposal"),
                ("E", "edit"),
                ("D", "cancel"),
            ]
        } else if self.event.is_organizer && proposals == 1 {
            vec![
                ("p", "use the proposed time"),
                ("E", "edit"),
                ("D", "cancel or delete"),
            ]
        } else {
            vec![("V", "respond"), ("E", "edit"), ("D", "cancel or delete")]
        };
        hints.extend([("j/k", "scroll"), ("Esc", "close")]);
        hints
    }
}

/// The `D` confirmation of the Calendar view (PERSO-255): cancel a meeting
/// the user organizes, with a comment for its attendees, or delete an event
/// that tells nobody.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRemoveOverlay {
    pub account: String,
    pub event: String,
    pub summary: String,
    /// Cancel the meeting, which tells its attendees, rather than delete an
    /// event that tells nobody.
    pub cancel: bool,
    /// How many people and rooms a cancel tells.
    pub attendees: usize,
    /// The comment a cancel sends, empty for none.
    pub comment: String,
    /// Why the last cancel or delete of this confirmation did not go
    /// through, shown under it when it opens again.
    pub error: Option<String>,
    /// `occurrence` or `series` for an occurrence of a series, `None` for a
    /// single event.
    pub scope: Option<String>,
}

/// The chooser `E` and `D` open on an occurrence of a series: the change
/// reaches this occurrence, or the whole series, as Outlook asks.
#[derive(Debug, Clone, PartialEq)]
pub struct EventScopeChooser {
    /// The occurrence the key acted on.
    pub event: CalendarEvent,
    /// `D`'s cancel or delete rather than `E`'s change.
    pub remove: bool,
    /// The whole series is chosen; this occurrence when false, the
    /// default.
    pub series: bool,
}

/// Messages that drive state transitions (TEA pattern).
#[derive(Debug)]
pub enum Message {
    Key(crossterm::event::KeyEvent),
    Resize(u16, u16),
    Quit,
    /// Background watcher detected new mail for a given account.
    MailboxChanged {
        account_index: usize,
    },
}

/// Behavioral kind of a mailbox (used for action differentiation).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailboxKind {
    Inbox,
    Drafts,
    Sent,
    Archive,
    Extra,
}

/// A sidebar mailbox: how it is named on screen, on the server, and in the
/// store.
///
/// `id` is the store key -- the `messages.mailbox` value ingest wrote and the
/// mailbox segment of an `mp://` selector. It replaced a `dir: PathBuf` whose
/// leaf everything actually wanted, and whose directory had not been read
/// since the store cutover; for an unmapped mailbox the leaf was a *slug* of
/// the server name while ingest filed the rows under the server name itself,
/// so such a mailbox listed empty (#0064).
#[derive(Debug, Clone)]
pub struct MailboxInfo {
    pub label: String,
    pub icon: &'static str,
    pub id: String,
    pub kind: MailboxKind,
    pub server_name: Option<String>,
}

/// Side-effects that the main loop must execute (keeps update pure).
#[derive(Debug)]
pub enum Action {
    EditCurrent,
    Reply(bool),
    Send,
    SendApproved,
    /// Stop the undo-send hold the daemon is counting down (`SND-04`,
    /// P6-U2), whichever client armed it: `send.cancel_hold` over the
    /// operation id [`App::hold`](super::App) carries.
    ///
    /// An action rather than a cleared slot, because cancelling is a round
    /// trip now and the countdown stays on screen until the daemon says it
    /// stopped: a client that cleared it optimistically would hide a hold
    /// whose cancel was refused.
    CancelHeldSend,
    Approve,
    /// Batch variant for `Action::Approve`: the indexed `id:` of every draft
    /// in the selection (#0052). Draft ids rather than [`MessageRef`]s
    /// because approving is a write to a draft file, and a draft has no
    /// `messages` row to name it by.
    BatchApprove(Vec<String>),
    /// Demote a single approved draft back to `draft` status (#0021).
    MarkDraft,
    /// Batch variant for `Action::MarkDraft` -- run mark_as_draft over
    /// the current selection, by indexed draft id (see [`Action::BatchApprove`]).
    BatchMarkDraft(Vec<String>),
    Archive,
    Delete,
    BatchArchive(Vec<MessageRef>),
    BatchDelete(Vec<MessageRef>),
    /// Delete every draft in the selection by indexed `id:` (#0073). Draft ids
    /// rather than [`MessageRef`]s because a draft has no `messages` row, the
    /// same reason [`Action::BatchApprove`] takes ids: deleting a draft is a
    /// local file removal, not a store mutation.
    BatchDeleteDrafts(Vec<String>),
    /// Settle a drafts-mirror conflict for one side (PERSO-395): `id` is the
    /// Drafts row the user confirmed on, the conflict copy or its draft, and
    /// the daemon's `draft.resolve` retires the other text.
    ResolveConflict {
        id: String,
        keep: ResolveKeep,
    },
    /// Quick-move emails to another mailbox (#0018). `msgs` is the
    /// selection (or the cursor email); `dest_idx` indexes
    /// `App::mailboxes`.
    MoveToMailbox {
        msgs: Vec<MessageRef>,
        dest_idx: usize,
    },
    ToggleRead,
    /// Mark one message read on an explicit open (#0110). Carries the
    /// [`MessageRef`] the open resolved rather than re-reading the cursor at
    /// drain time: under the #0108 event coalescing a `Tab` and a `J` land in
    /// the same batch, and a cursor-resolved mark would write the row the
    /// cursor ended on instead of the one that was opened.
    MarkAsRead(MessageRef),
    BatchToggleRead(Vec<MessageRef>),
    /// Toggle the `\Flagged` star on the cursor message (#0007).
    ToggleFlag,
    /// Toggle the `\Flagged` star on the whole selection (#0007). Flagging
    /// wins when any is unflagged, mirroring the read toggle's rule.
    BatchToggleFlag(Vec<MessageRef>),
    /// Copy the canonical `mp://` selector of the selected entry to the system
    /// clipboard (#0050 scope item 7).
    ///
    /// It replaced `CopyPath`, which copied the `.md` file the store stopped
    /// writing with #0038. A selector is the better thing to hold anyway: it
    /// survives a restart, a re-sync and a draft rename, and it pastes
    /// straight into `mp mail archive`, `mp draft reply` or `mp draft send`.
    CopyMessageRef,
    /// Open the newest log file from `logs_dir()` in `$EDITOR` (#0025).
    OpenLogFile,
    /// Open the global config file (`config_path()`) in `$EDITOR`. A
    /// hand-edited `theme` shows when the TUI restarts; the command palette's
    /// `Theme: <name>` rows switch it live (PERSO-440).
    OpenConfigFile,
    OpenAttachment(PathBuf),
    SaveAttachments {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
    },
    Fetch,
    /// Load one mailbox of the active account off the UI thread (P1
    /// step 2). Queued by `App::request_mailbox_load` on
    /// every cache-miss switch/reload; the result arrives as
    /// `BgResult::MailboxLoaded` carrying the same `generation`.
    LoadMailbox {
        mailbox_idx: usize,
        generation: u64,
    },
    /// Quick-sync a specific account by index. Used for the per-account
    /// startup auto-fetch (#0001).
    FetchAccount(usize),
    Sync,
    /// `sx`: cancel the syncs this window started and still waits for, and
    /// drop one parked behind them (PERSO-321).
    CancelSync,
    ServerSearch {
        /// The already-parsed AST the form (or the overlay's raw line) built,
        /// so the lowering path renders it without re-parsing (#0086b).
        query: mp_core::search::Query,
        /// The mailboxes the server leg names, or `None` for the whole
        /// account: the daemon then runs its own account-wide search, one
        /// query across every folder on Graph, which is the call the desktop
        /// and `mp mail search` make for the same scope.
        targets: Option<Vec<SearchTarget>>,
        /// Scope for the immediate local FTS pass (#0105): a `messages.mailbox`
        /// key to restrict to, or `None` for the whole account.
        local_mailbox: Option<String>,
    },
    SearchResultOpen,
    /// Close the overlay and put the list cursor on the hit (#0104).
    SearchResultJump,
    /// Copy the path of the hit's read-only Markdown rendition (#0104).
    SearchResultYankPath,
    /// Ingest a server-only hit into the local store (#0104).
    SearchResultFetch,
    SearchResultReply(bool),
    SearchResultForward,
    /// `cF` in the overlay: forward the hit as its `.eml` (PERSO-174), a
    /// server-only one through `draft.forward`'s hit source.
    SearchResultForwardAsAttachment,
    /// `te` in the overlay: the hit's `.eml` into the directory picker
    /// (PERSO-174), a server-only one downloaded by the daemon, not ingested.
    SearchResultExport,
    SearchResultArchive,
    SearchResultOpenInBrowser,
    OpenHtmlInBrowser(PathBuf),
    /// Open the compose wizard overlay (new or forward).
    OpenComposeWizard(ComposeMode),
    /// Commit the wizard: write the draft file and launch $EDITOR.
    ComposeWizardSubmit,
    /// Close the wizard without writing anything.
    ComposeWizardCancel,
    /// Edit the compose wizard's selected signature in `$EDITOR` (#0106): a
    /// `path` signature is edited in place, an inline `text` one on a temp copy
    /// applied to this draft only.
    ComposeEditSignature,
    /// Create the event the event form holds (PERSO-255) through
    /// `event.create`.
    CreateEvent(Box<super::EventForm>),
    /// Change the event an edit form holds (PERSO-255) through
    /// `event.update`, with the fields that changed.
    UpdateEvent(Box<super::EventForm>),
    /// Cancel a meeting through `event.cancel`, or delete an event through
    /// `event.delete` (PERSO-255), as the `D` confirmation decided.
    RemoveEvent(Box<EventRemoveOverlay>),
    /// Edit the open event form's description in `$EDITOR` (PERSO-255).
    EditEventDescription,
    /// Ask `calendar.freebusy` for the open event form's availability rows
    /// (PERSO-255).
    QueryFreeBusy(Box<mp_protocol::calendar::CalendarFreeBusyParams>),
    /// Answer an invitation (#0029, PERSO-200) through `event.respond`: the
    /// server event on an account with a calendar backend, else the
    /// invitation mail's iMIP reply.
    Rsvp {
        account: String,
        event: String,
        choice: RsvpChoice,
        comment: Option<String>,
        send_response: bool,
        /// The new time a tentative or a decline proposes (PERSO-255).
        proposed: Option<mp_protocol::calendar::EventProposedTime>,
    },
    /// Compose a new draft to a contact (#0033). Opens the compose wizard
    /// (Overlay) seeded with `to`; the overlay floats above whatever view is
    /// active, so the user stays in Contacts and returns to it on cancel.
    ComposeToContact {
        to: String,
    },
    /// Export a contact to a `.vcf` and attach it to a new draft (#0033).
    SendContactVcard {
        contact: mp_core::contacts::Contact,
    },
    /// Copy a contact's bare email address to the system clipboard. Carries the
    /// address so the clipboard side effect stays in `actions.rs` while the
    /// selection is resolved in the key executor (like `SendContactVcard`).
    CopyContactEmail {
        address: String,
    },
    /// Read the active account's contact index off the UI thread, through
    /// `contact.search` with an empty query: the Contacts view's first show,
    /// a `contact.changed`, and a compose wizard that wants completion. The
    /// answer lands as [`BgResult::ContactsLoaded`] carrying `generation`.
    LoadContacts {
        generation: u64,
    },
    /// Rebuild the active account's contact index (#0033's `r` key), as the
    /// `contact.rebuild` operation it is since #0126.
    ///
    /// An action rather than a call from the key executor, because a rebuild
    /// walks every row of every mailbox: the daemon reports it as a durable
    /// operation and the settle arrives as
    /// [`BgResult::ContactsRebuilt`], where the pre-daemon path ran the walk
    /// on the UI thread and rendered its verdict in place.
    RefreshContacts,
    /// Open the invite email an agenda row was derived from in `$EDITOR`
    /// (#0034). Carries its own message reference: the event may live in any
    /// mailbox of the active account, not just the one the mail list shows.
    OpenEventSource {
        msg: MessageRef,
    },
    /// Open one app-managed signature file in `$EDITOR` (#0107).
    ///
    /// Queued by the signatures overlay (`e`, and after `n` creates a file) so
    /// the suspend / restore-terminal dance stays in `actions.rs` with every
    /// other editor launch. The overlay stays open underneath and refreshes
    /// itself when the editor returns.
    EditSignatureFile {
        name: String,
    },
    /// Append a file path to the cursor draft's `attachments:` frontmatter
    /// (#0098). Carries the raw path the user typed at the attach prompt; the
    /// handler resolves the cursor draft, appends the entry, and refreshes the
    /// drafts index. The path's existence was already checked at the prompt,
    /// so what reaches here is a path that was on disk when Enter was pressed.
    AttachFileToDraft {
        path: String,
    },
    /// `y` in the notes list (PERSO-315): the batch prompt for every open
    /// note, as `note.export` renders it, to the clipboard; no state moves.
    CopyNotesExport,
    /// `x` in the notes list (PERSO-315, PERSO-428): send the open notes to
    /// the coding agent. `note.export` renders the batch prompt, the launcher
    /// writes it to the batch file and gives it to the agent running in the
    /// hc terminal `email` where `[agent] open_in` reaches hc, else starts a
    /// new agent as `open_in` says; only a send or launch that went through
    /// marks the notes handed off with `note.handoff` on the ids it
    /// exported. `open_in = "terminal"` hands
    /// the terminal to the agent until it exits; `open_in = "clipboard"`
    /// starts none, so it copies the prompt and marks nothing.
    HandOffNotes,
}

impl Action {
    /// Does handling this action hand the terminal to a child process?
    ///
    /// True for every action whose handler reaches `helpers::edit_file`, which
    /// is always preceded by `helpers::suspend_terminal`: the alternate screen
    /// is left, raw mode is disabled, and `$EDITOR` inherits stdin. Whatever
    /// the user types from that moment is the editor's, not ours.
    ///
    /// The event drain in `run_loop` (#0108) stops as soon as one of these is
    /// queued, because an event that has left the kernel tty buffer cannot be
    /// put back: draining past the action would swallow the first keystrokes
    /// of the editing session.
    ///
    /// The match is exhaustive on purpose, with no wildcard arm. A new action
    /// must be classified here rather than defaulting to "safe to batch", and
    /// a new `edit_file` call site must flip its action to `true`. The
    /// tripwire for the second half is
    /// `actions::tests::edit_file_call_sites_are_accounted_for`, which fails
    /// when the number of call sites changes.
    pub fn suspends_terminal(&self) -> bool {
        match self {
            // Reaches `edit_file`. The comment names the path through
            // `actions::handle_action`.
            //
            // `open_readonly_view`, or `edit_new_draft` for a parse-skipped
            // or drafts row.
            Action::EditCurrent => true,
            // `write_draft_and_edit` -> `edit_new_draft`.
            Action::Reply(_) => true,
            Action::OpenLogFile => true,
            Action::OpenConfigFile => true,
            // Opens the invite email an agenda row came from.
            Action::OpenEventSource { .. } => true,
            // `send_contact_as_vcard` edits the draft it just wrote.
            Action::SendContactVcard { .. } => true,
            // `edit_compose_signature` / `edit_signature_file`.
            Action::ComposeEditSignature => true,
            Action::EditSignatureFile { .. } => true,
            // `edit_event_description`.
            Action::EditEventDescription => true,
            // `submit_compose_wizard` edits the new or forwarded draft.
            Action::ComposeWizardSubmit => true,
            // `handle_search_result_action` -> `open_readonly_view`.
            Action::SearchResultOpen => true,
            // `handle_search_result_action` -> `search_result_draft` ->
            // `write_draft_and_edit`.
            Action::SearchResultReply(_)
            | Action::SearchResultForward
            | Action::SearchResultForwardAsAttachment => true,
            // `agent_launch::launch` -> the agent in the foreground, for
            // `open_in = "terminal"`; every other place starts it elsewhere.
            Action::HandOffNotes => true,

            // Everything else stays inside the alternate screen. Browser and
            // attachment opens go through `parse::open_file_with_system`,
            // which detaches a GUI process and does not take our stdin.
            Action::Send
            | Action::SendApproved
            | Action::CancelHeldSend
            | Action::Approve
            | Action::BatchApprove(_)
            | Action::MarkDraft
            | Action::BatchMarkDraft(_)
            | Action::Archive
            | Action::Delete
            | Action::BatchArchive(_)
            | Action::BatchDelete(_)
            | Action::BatchDeleteDrafts(_)
            | Action::ResolveConflict { .. }
            | Action::MoveToMailbox { .. }
            | Action::ToggleRead
            | Action::MarkAsRead(_)
            | Action::BatchToggleRead(_)
            | Action::ToggleFlag
            | Action::BatchToggleFlag(_)
            | Action::CopyMessageRef
            | Action::OpenAttachment(_)
            | Action::SaveAttachments { .. }
            | Action::Fetch
            | Action::LoadMailbox { .. }
            | Action::FetchAccount(_)
            | Action::Sync
            | Action::CancelSync
            | Action::ServerSearch { .. }
            | Action::SearchResultJump
            | Action::SearchResultYankPath
            | Action::SearchResultFetch
            | Action::SearchResultExport
            | Action::SearchResultArchive
            | Action::SearchResultOpenInBrowser
            | Action::OpenHtmlInBrowser(_)
            | Action::OpenComposeWizard(_)
            | Action::ComposeWizardCancel
            | Action::Rsvp { .. }
            | Action::CreateEvent(_)
            | Action::QueryFreeBusy(_)
            | Action::UpdateEvent(_)
            | Action::RemoveEvent(_)
            | Action::ComposeToContact { .. }
            | Action::CopyContactEmail { .. }
            | Action::LoadContacts { .. }
            | Action::RefreshContacts
            | Action::AttachFileToDraft { .. }
            | Action::CopyNotesExport => false,
        }
    }
}

/// Which destructive action a confirmation dialog is guarding.
#[derive(Debug, Clone)]
pub enum ConfirmAction {
    Approve,
    MarkDraft,
    Archive,
    Delete,
    Send,
    SendApproved,
    /// Delete the signature under the cursor of the signatures overlay
    /// (#0107). It carries the overlay itself because the confirm dialog
    /// replaces it on screen (one overlay at a time): both answers hand the
    /// list back, refreshed on a yes, untouched on a no.
    DeleteSignature(SignaturesOverlay),
    /// Settle the drafts-mirror conflict of the Drafts row `id` for one side
    /// (PERSO-395); the dialog names the text that goes.
    Resolve {
        id: String,
        keep: ResolveKeep,
    },
}

/// The side a hand resolve of a drafts-mirror conflict keeps (PERSO-395).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveKeep {
    /// The local text, which the mirror put in the conflict copy.
    Local,
    /// The server's text, which the mirror put in the draft.
    Server,
}

impl ResolveKeep {
    /// The `keep` word `draft.resolve` takes, which `mp draft resolve --keep`
    /// spells the same.
    pub fn word(self) -> &'static str {
        match self {
            ResolveKeep::Local => "local",
            ResolveKeep::Server => "server",
        }
    }
}

/// Background RSVP send result (#0029).
#[derive(Debug)]
pub struct RsvpDone {
    pub account_index: usize,
    pub result: Result<String, String>,
}

/// A choice in the three-option RSVP overlay (#0029).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RsvpChoice {
    Accept,
    Tentative,
    Decline,
}

impl RsvpChoice {
    pub fn label(self) -> &'static str {
        match self {
            RsvpChoice::Accept => "Accept",
            RsvpChoice::Tentative => "Tentative",
            RsvpChoice::Decline => "Decline",
        }
    }

    /// The word `event.respond` takes, the RESPONSE of `mp event respond`.
    pub fn wire(self) -> &'static str {
        match self {
            RsvpChoice::Accept => "accept",
            RsvpChoice::Tentative => "tentative",
            RsvpChoice::Decline => "decline",
        }
    }

    /// The answer at `index` of the overlay's three rows.
    pub fn at(index: usize) -> Self {
        match index {
            0 => RsvpChoice::Accept,
            1 => RsvpChoice::Tentative,
            _ => RsvpChoice::Decline,
        }
    }
}

/// The rows of the respond overlay (PERSO-200), in the order `Tab` walks
/// them: the three answers, the comment line, the proposed start and end of
/// a tentative or a decline that may propose a new time (PERSO-255), and the
/// send-response toggle on a server event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RsvpRow {
    Choice(usize),
    Comment,
    ProposeStart,
    ProposeEnd,
    SendResponse,
}

impl RsvpRow {
    /// The section `Tab` jumps between: the answers, the comment, the
    /// proposed time, the toggle.
    pub fn section(self) -> usize {
        match self {
            RsvpRow::Choice(_) => 0,
            RsvpRow::Comment => 1,
            RsvpRow::ProposeStart | RsvpRow::ProposeEnd => 2,
            RsvpRow::SendResponse => 3,
        }
    }

    /// Whether the row takes typed text.
    pub fn is_text(self) -> bool {
        matches!(
            self,
            RsvpRow::Comment | RsvpRow::ProposeStart | RsvpRow::ProposeEnd
        )
    }
}

/// State for the respond overlay opened with `V` on a received invite or an
/// event of the Calendar view (#0029, PERSO-200): an answer, an optional
/// comment, and on a server event whether the organizer is told. `Enter`
/// starts `event.respond`.
#[derive(Debug, Clone)]
pub struct RsvpOverlay {
    /// The account the event belongs to.
    pub account: String,
    /// What `event.respond` answers: the server event's id, or the invitation
    /// mail's `imip:<row_id>`.
    pub event: String,
    /// Event summary, shown in the overlay title.
    pub summary: String,
    /// The answer: 0 accept, 1 tentative, 2 decline.
    pub selected: usize,
    /// Where the cursor is; typing goes into the comment while it is there.
    pub row: RsvpRow,
    /// The comment sent with the answer, empty for none.
    pub comment: String,
    /// Tell the organizer; only a server event can answer without.
    pub send_response: bool,
    /// The event is a server event, so the send-response toggle is shown;
    /// an invitation mail's answer is a reply mail and always goes out.
    pub server: bool,
    /// The answer may propose a new time: a server event whose organizer,
    /// as far as the client knows, accepts proposals (PERSO-255).
    pub propose: bool,
    /// The proposed start as typed, empty for no proposal: a time
    /// (`2026-11-18T15:00`) read in `zone`, or a bare date.
    pub proposed_start: String,
    /// The proposed end, empty to keep the event's length.
    pub proposed_end: String,
    /// The IANA zone the proposed times are read in: the Calendar view's.
    pub zone: String,
    /// Why `Enter` did not answer, shown under the rows.
    pub error: Option<String>,
}

impl RsvpOverlay {
    /// A fresh overlay on Accept, with no comment and the response sent; a
    /// server event may propose a new time until the caller says otherwise.
    pub fn new(account: String, event: String, summary: String) -> Self {
        let server = !event.starts_with(mp_protocol::calendar::IMIP_EVENT_PREFIX);
        Self {
            account,
            event,
            summary,
            selected: 0,
            row: RsvpRow::Choice(0),
            comment: String::new(),
            send_response: true,
            server,
            propose: server,
            proposed_start: String::new(),
            proposed_end: String::new(),
            zone: String::new(),
            error: None,
        }
    }

    /// Whether the proposed-time rows show: on a tentative or a decline of
    /// an event that may propose one.
    pub fn proposing(&self) -> bool {
        self.propose && RsvpChoice::at(self.selected) != RsvpChoice::Accept
    }

    /// The rows `Tab` walks: the proposed time on a tentative or a decline
    /// that may propose one, the toggle only on a server event.
    pub fn rows(&self) -> Vec<RsvpRow> {
        let mut rows = vec![
            RsvpRow::Choice(0),
            RsvpRow::Choice(1),
            RsvpRow::Choice(2),
            RsvpRow::Comment,
        ];
        if self.proposing() {
            rows.extend([RsvpRow::ProposeStart, RsvpRow::ProposeEnd]);
        }
        if self.server {
            rows.push(RsvpRow::SendResponse);
        }
        rows
    }

    /// The text of the row under the cursor, when it takes typing.
    pub fn text_mut(&mut self) -> Option<&mut String> {
        match self.row {
            RsvpRow::Comment => Some(&mut self.comment),
            RsvpRow::ProposeStart => Some(&mut self.proposed_start),
            RsvpRow::ProposeEnd => Some(&mut self.proposed_end),
            RsvpRow::Choice(_) | RsvpRow::SendResponse => None,
        }
    }

    /// The new time the answer proposes, `None` with no start typed or on
    /// an accept; refused when the organizer would not be told.
    pub fn proposal(&self) -> Result<Option<mp_protocol::calendar::EventProposedTime>, String> {
        let start = self.proposed_start.trim();
        if !self.proposing() || start.is_empty() {
            return Ok(None);
        }
        if !self.send_response {
            return Err("A proposed time needs Send response on".to_string());
        }
        let end = self.proposed_end.trim();
        Ok(Some(mp_protocol::calendar::EventProposedTime {
            start: start.to_string(),
            end: (!end.is_empty()).then(|| end.to_string()),
            duration: None,
            zone: (!self.zone.is_empty()).then(|| self.zone.clone()),
        }))
    }

    /// The comment the answer carries, `None` when blank; refused when the
    /// organizer would not be told, as the daemon refuses it (Graph takes
    /// no comment on an answer it does not send).
    pub fn answer_comment(&self) -> Result<Option<String>, String> {
        let comment = self.comment.trim();
        if comment.is_empty() {
            return Ok(None);
        }
        if self.server && !self.send_response {
            return Err("A comment needs Send response on".to_string());
        }
        Ok(Some(comment.to_string()))
    }
}

/// One message of the conversation shown in the thread overlay (#0008).
///
/// A flat row of display data plus the [`MessageRef`] the Enter key opens.
/// `mailbox` is the store key (`messages.mailbox`), carried so the jump can
/// resolve the sidebar index without a second store read; the overlay renders
/// its sidebar label. `current` marks the message the overlay was opened from,
/// so the reader keeps their place in the conversation.
#[derive(Debug, Clone)]
pub struct ThreadEntry {
    pub msg: MessageRef,
    pub mailbox: String,
    pub from: String,
    pub date_display: String,
    pub read: bool,
    pub answered: bool,
    pub forwarded: bool,
    pub flagged: bool,
    /// True for the message the overlay was opened from.
    pub current: bool,
}

/// State for the conversation (threading) overlay opened with `T` (#0008).
///
/// Read-only list of every message ingest put in the same `thread_id`, oldest
/// first, across every mailbox of the active account. It is the "list the
/// related emails" half of [#TKT-0051]: grouping a conversation, derived from
/// the `In-Reply-To` / `References` chain ingest already resolved. Enter opens
/// the highlighted message (switching mailbox when it lives in another), Esc
/// closes.
pub struct ThreadOverlay {
    /// Subject of the message the overlay was opened from, shown in the title.
    pub subject: String,
    /// The conversation, oldest first.
    pub messages: Vec<ThreadEntry>,
    /// Cursor into `messages`.
    pub selected: usize,
}

/// Data for rendering the confirmation dialog overlay.
#[derive(Debug, Clone)]
pub struct ConfirmDialog {
    pub title: String,
    pub detail: String,
    pub action: ConfirmAction,
}

/// What a command palette row runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCommand {
    /// A KEYMAP action, run as its key would run it.
    Key(super::KeyAction),
    /// Switch to the built-in theme of this [`crate::theme::THEME_NAMES`]
    /// entry and save it to config.toml (PERSO-440).
    Theme(&'static str),
}

/// The group the command palette lists a row under (PERSO-429).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PaletteGroup {
    /// The section of a KEYMAP row.
    Keys(super::KeyCtx),
    /// The rows no key runs, the themes: the desktop palette's `APP`
    /// section, where its own theme rows sit.
    App,
}

impl PaletteGroup {
    /// The heading the palette draws over the group.
    pub fn heading(self) -> String {
        match self {
            Self::Keys(ctx) => ctx.palette_heading(),
            Self::App => "app".to_string(),
        }
    }
}

/// One selectable row of the command palette (#0100): what it runs, the
/// label the list renders, and the section, label and keys a query is scored
/// against ([`super::palette_match_text`]).
#[derive(Debug, Clone)]
pub struct PaletteEntry {
    pub command: PaletteCommand,
    pub label: String,
    pub search: String,
    /// The group the palette lists the entry under: a KEYMAP row's section
    /// ([`super::palette_row`]), or the themes' `app` (PERSO-429).
    pub group: PaletteGroup,
    /// That row's keys, shown on the right of the label.
    pub keys: &'static str,
    /// The row is the state in force (the active theme), which the keys
    /// column says in place of keys (PERSO-440).
    pub current: bool,
}

/// One line of the command palette's list (PERSO-429): a group's heading,
/// or the entry at a position of [`CommandPalette::filtered`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteRow {
    Heading(PaletteGroup),
    Entry(usize),
}

/// Scratch state for the command palette overlay (`:` / `Ctrl+p`, #0100).
///
/// A text-input fuzzy finder over the runnable `KeyAction` catalogue
/// ([`super::palette_actions`]): the user types part of an action name and runs
/// it with Enter, without recalling its chord. It is the recall path the
/// mnemonic families' fast path complements, not a second action list: the
/// entries derive from the same `KEYMAP` the help/hint surfaces read. After
/// them come the rows no key runs, one `Theme: <name>` per built-in theme
/// (PERSO-440).
///
/// Modelled on [`MailboxPicker`]: `entries` is the full catalogue captured when
/// the overlay opens, `filtered` holds the indices that match `query` (best
/// match first, as the desktop palette ranks them), and `selected` is the
/// cursor into `filtered`.
pub struct CommandPalette {
    /// The full runnable catalogue, snapshotted on open.
    pub entries: Vec<PaletteEntry>,
    /// Type-to-filter query (family leaders typed here are literal).
    pub query: String,
    /// Indices into `entries` that match `query`, best match first; catalogue
    /// order while the query is empty.
    pub filtered: Vec<usize>,
    /// Cursor into `filtered`.
    pub selected: usize,
}

impl CommandPalette {
    /// Build the palette from the current [`super::palette_actions`] catalogue
    /// and the built-in themes, `current_theme` (a canonical name) marked,
    /// with an empty query (so every entry is visible) and the cursor at the
    /// top.
    pub fn new(current_theme: &str) -> Self {
        let keys = super::palette_actions().into_iter().map(|(action, label)| {
            let row = super::palette_row(action);
            PaletteEntry {
                command: PaletteCommand::Key(action),
                label: label.to_string(),
                search: super::palette_match_text(action),
                group: PaletteGroup::Keys(row.map_or(super::KeyCtx::Global, |kb| kb.ctx)),
                keys: row.map_or("", |kb| kb.keys),
                current: false,
            }
        });
        // The desktop's wording and section for its own theme rows, and the
        // `"{SECTION} {label} {keys}"` shape a KEYMAP row is scored on.
        let themes = crate::theme::THEME_NAMES.iter().map(|&name| PaletteEntry {
            command: PaletteCommand::Theme(name),
            label: format!("Theme: {name}"),
            search: format!("APP Theme: {name}"),
            group: PaletteGroup::App,
            keys: "",
            current: name == current_theme,
        });
        let entries = keys.chain(themes).collect::<Vec<_>>();
        let filtered = (0..entries.len()).collect();
        Self {
            entries,
            query: String::new(),
            filtered,
            selected: 0,
        }
    }

    /// The command under the cursor, if any.
    pub fn selected_command(&self) -> Option<PaletteCommand> {
        self.filtered
            .get(self.selected)
            .map(|&i| self.entries[i].command)
    }

    /// The list as the palette draws it: each run of `filtered` entries of
    /// one group after that group's heading. Only entries take the cursor.
    pub fn rows(&self) -> Vec<PaletteRow> {
        let mut rows = Vec::with_capacity(self.filtered.len() * 2);
        let mut group = None;
        for (pos, &idx) in self.filtered.iter().enumerate() {
            let entry_group = self.entries[idx].group;
            if group != Some(entry_group) {
                rows.push(PaletteRow::Heading(entry_group));
                group = Some(entry_group);
            }
            rows.push(PaletteRow::Entry(pos));
        }
        rows
    }
}

/// The single active modal overlay, if any (#0032).
///
/// Replaces the former set of independent `Option`/`bool` overlay fields on
/// `App` (`confirm_dialog`, `show_help`, `show_activity_overlay`,
/// `show_search_overlay`, `compose_wizard`, `attachment_picker`, `dir_picker`,
/// `mailbox_picker`, `rsvp_overlay`, `persistent_error`). Exactly one overlay
/// is renderable at a time by construction: `view` matches on this and
/// `handle_key` dispatches on it.
///
/// Variants that carry per-overlay data own their struct payload. The three
/// former bare-`bool` overlays (`Help`, `Activity`, `Search`) are unit
/// variants — their scratch state (scroll offsets, filter strings, server
/// search buffers) still lives in sibling `App` fields, since those buffers
/// outlive a single open/close only as reset-on-open scratch space.
#[derive(Default)]
pub enum Overlay {
    /// No overlay: the normal three-pane mail view has full focus.
    #[default]
    None,
    /// Destructive-action confirmation (`y`/`n`).
    Confirm(ConfirmDialog),
    /// Help overlay (`?`). Scroll/filter state in `App::help_*`.
    Help,
    /// Activity-log overlay (`L`). Scroll/filter state in `App::activity_*`.
    Activity,
    /// Server (IMAP) search overlay (`f`). State in `App::server_search_*`.
    Search,
    /// Compose wizard (new / forward / edit-recipients).
    Compose(ComposeWizard),
    /// Attachment picker (`o` open / `O` save).
    Attachment(AttachmentPicker),
    /// Account picker (`ga`, #0147): the configured accounts, to switch to one.
    Account(AccountPicker),
    /// Directory picker for saving attachments.
    Dir(DirPicker),
    /// Fuzzy mailbox picker for quick-move (`M`).
    Mailbox(MailboxPicker),
    /// Signature management (`cs`, #0107): the account's signature files, the
    /// default marked, with create / rename / edit / delete.
    Signatures(SignaturesOverlay),
    /// The sender's address or its `@domain`, to block (`B`, PERSO-261).
    BlockSender(BlockChooser),
    /// The blocked senders, to unblock one (`sb`, PERSO-261).
    BlockedSenders(BlockedSendersOverlay),
    /// The notes of every account, to edit, drop, copy or send to the coding
    /// agent (`N`, PERSO-315).
    Notes(Box<super::NotesOverlay>),
    /// RSVP overlay for a received invite (`V`, #0029).
    Rsvp(RsvpOverlay),
    /// The event form (`n` in the Calendar view, `E` on an event, PERSO-255).
    EventForm(Box<super::EventForm>),
    /// The cancel or delete confirmation (`D` on an event, PERSO-255).
    EventRemove(Box<EventRemoveOverlay>),
    /// "This occurrence" or "The whole series", asked before `E` or `D`
    /// acts on an occurrence of a series (PERSO-255).
    EventScope(Box<EventScopeChooser>),
    /// The calendars shown or hidden in the Calendar view (`c`, PERSO-200).
    Calendars(CalendarsOverlay),
    /// One event of the Calendar view in full (`Enter`, PERSO-200).
    EventCard(Box<EventCardOverlay>),
    /// The reminders that fired and wait (`R` from any view, PERSO-255).
    Reminders(RemindersOverlay),
    /// Conversation / threading overlay (`T`, #0008).
    Thread(ThreadOverlay),
    /// Command palette (`:` / `Ctrl+p`, #0100): a fuzzy finder over the
    /// runnable `KeyAction` catalogue.
    Palette(CommandPalette),
    /// Persistent error requiring explicit dismissal.
    Error(PersistentError),
}

impl Overlay {
    /// Whether any overlay is currently active.
    pub fn is_active(&self) -> bool {
        !matches!(self, Overlay::None)
    }
}

/// Persistent error notification (requires user action to dismiss).
pub struct PersistentError {
    pub message: String,
}

/// Whether the attachment picker is opening or saving.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachmentPickerMode {
    Open,
    Save,
}

/// The attachments of one message as files, in the order the picker shows
/// them: the real attachments, then the body's inline images (PERSO-165).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttachmentFiles {
    pub files: Vec<PathBuf>,
    /// The index of the first inline image in `files`, `files.len()` when
    /// there is none.
    pub inline_from: usize,
}

impl AttachmentFiles {
    /// Files that are all real attachments: a draft's, a server hit's.
    pub fn real(files: Vec<PathBuf>) -> Self {
        let inline_from = files.len();
        AttachmentFiles { files, inline_from }
    }
}

/// Overlay state for choosing among multiple attachments.
pub struct AttachmentPicker {
    pub files: Vec<PathBuf>,
    /// The index of the first of the body's inline images in `files`, which
    /// the picker tags as such (PERSO-165); `files.len()` when there is none.
    pub inline_from: usize,
    pub selected: usize,
    pub mode: AttachmentPickerMode,
    /// Set of selected indices (used in Save mode for multi-select).
    pub selected_set: HashSet<usize>,
}

/// Overlay state for the account picker (`ga`, #0147): every configured
/// account in `App::accounts` order (the `config.toml` order), with the cursor
/// on `selected`. A plain list with digits, no filter: `j` and `k` move.
pub struct AccountPicker {
    pub selected: usize,
}

/// Overlay state for the fuzzy mailbox picker: a type-to-filter list of
/// mailboxes, opened with `M` to move the selection there (#0018) or with
/// `gf` to open one (#0141), which is how a folder past the nine number keys
/// is reached by name.
pub struct MailboxPicker {
    /// Type-to-filter query.
    pub query: String,
    /// Candidates: `(mailbox index into App::mailboxes, label)`. A move
    /// excludes the mailboxes the rows live in (the active one, and an
    /// expanded conversation member's own) and any mailbox without a
    /// server-side folder; a jump lists every mailbox of the sidebar.
    pub candidates: Vec<(usize, String)>,
    /// Indices into `candidates` matching the current query.
    pub filtered: Vec<usize>,
    /// Cursor position in `filtered`.
    pub selected: usize,
    /// What Enter does with the picked mailbox.
    pub purpose: PickerPurpose,
}

/// What a [`MailboxPicker`] is for.
pub enum PickerPurpose {
    /// Move these emails there (the current selection, or the cursor email).
    Move(Vec<MessageRef>),
    /// Open it in the list.
    Jump,
}

impl MailboxPicker {
    /// The emails a move picker moves; none for a jump.
    pub fn msgs(&self) -> &[MessageRef] {
        match &self.purpose {
            PickerPurpose::Move(msgs) => msgs,
            PickerPurpose::Jump => &[],
        }
    }
}

/// What the signatures overlay is doing right now (#0107).
///
/// The overlay is a list that sometimes needs one line of text from the user
/// (a name to create, a name to rename to). There is no reusable single-line
/// input widget in this codebase, so the overlay carries its own buffer and
/// this mode says which prompt (if any) owns the keyboard, the same shape
/// [`DirPickerMode`] uses for its two list sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignaturesMode {
    /// Browsing the list; every key is a command.
    Browse,
    /// Typing the name of a signature to create.
    New,
    /// Typing the new name of the selected signature.
    Rename,
}

/// Overlay state for signature management (`cs`, #0107).
///
/// The daemon owns the signatures (`signature.*`), so this holds its last
/// listing plus the cursor: `names` is what `signature.list` answered when the
/// overlay last asked, `default` the account's recorded default (only when its
/// file still exists). Every mutation is a daemon call whose answer, or a
/// fresh `signature.list`, is [`SignaturesOverlay::apply`]ed, and the
/// watcher's `signature.changed` and `signature.removed` ask again, so the
/// list never claims a file that is no longer there.
///
/// `Clone` because a delete hands the whole overlay to the confirm dialog and
/// takes it back on either answer (see `ConfirmAction::DeleteSignature`).
#[derive(Debug, Clone)]
pub struct SignaturesOverlay {
    /// The account whose default the overlay edits.
    pub account: String,
    /// Signature names, sorted, as of the last refresh.
    pub names: Vec<String>,
    /// The account's default signature, if it has one on disk.
    pub default: Option<String>,
    /// Cursor into `names`.
    pub selected: usize,
    /// Browsing, or which prompt owns the keyboard.
    pub mode: SignaturesMode,
    /// The prompt's text buffer (unused in [`SignaturesMode::Browse`]).
    pub input: String,
}

impl SignaturesOverlay {
    /// An overlay on `account` with nothing listed yet; the caller applies
    /// the daemon's `signature.list` to it.
    pub fn for_account(account: &str) -> Self {
        Self {
            account: account.to_string(),
            names: Vec::new(),
            default: None,
            selected: 0,
            mode: SignaturesMode::Browse,
            input: String::new(),
        }
    }

    /// Take the daemon's listing, keeping the cursor in range. Applied after
    /// every mutation, including the ones that happen outside the overlay (an
    /// `$EDITOR` round trip, another client's delete).
    pub fn apply(&mut self, listing: mp_protocol::signature::SignatureListing) {
        self.names = listing.names;
        self.default = listing.default;
        if self.selected >= self.names.len() {
            self.selected = self.names.len().saturating_sub(1);
        }
    }

    /// Put the cursor on `name` if the list still holds it.
    pub fn select(&mut self, name: &str) {
        if let Some(idx) = self.names.iter().position(|n| n == name) {
            self.selected = idx;
        }
    }

    /// The name under the cursor, or `None` when there are no signatures yet.
    pub fn selected_name(&self) -> Option<&str> {
        self.names.get(self.selected).map(String::as_str)
    }

    /// Whether the cursor sits on the account's default.
    pub fn selected_is_default(&self) -> bool {
        match (self.selected_name(), self.default.as_deref()) {
            (Some(name), Some(default)) => name == default,
            _ => false,
        }
    }
}

/// The chooser `B` opens on a received message (PERSO-261): the sender's
/// address and its `@domain`, the cursor on one. It is the confirmation too:
/// it names what Enter blocks and says where the mail goes, and nothing is
/// blocked until Enter.
///
/// A row the daemon would refuse is shown with the reason and never picked:
/// an entry the list cannot hold, such as an address whose local part needs
/// its quotes (`"john doe"@example.com`, `mp_core::blocklist::normalize`),
/// and the user's own address or its domain (`mp_core::blocklist::own_mail`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockChooser {
    /// The address a reply goes to, as the list would hold it: lowercase,
    /// and a quoted local part that needs no quotes unquoted.
    pub address: String,
    /// The address's domain with its `@`, lowercase.
    pub domain: String,
    /// Why each row is not offered, `None` for one Enter may block.
    pub refused: [Option<&'static str>; 2],
    /// `0` for the address, `1` for the domain; always an offered row.
    pub selected: usize,
    /// Opened from the server-search results, which it returns to when it
    /// closes, saying what the block came to on their status line.
    pub from_search: bool,
}

impl BlockChooser {
    /// The chooser for a message whose `From` is `from`, on the first row
    /// offered, given the user's own addresses `own`
    /// (`mp_core::blocklist::own_addresses`); else the status line that says
    /// why nothing is offered: no address with a domain, or both rows refused.
    pub fn for_sender(from: &str, own: &[String]) -> Result<Self, String> {
        let address =
            mp_core::parse::comparable_address(mp_core::parse::extract_email_address(from).trim());
        let nothing = || format!("No address to block in '{from}'");
        let Some((local, domain)) = address.rsplit_once('@') else {
            return Err(nothing());
        };
        if local.is_empty() || domain.is_empty() || domain.contains(char::is_whitespace) {
            return Err(nothing());
        }
        let domain = format!("@{domain}");
        let held = |entry: &str| mp_core::blocklist::normalize(entry).is_ok();
        let refused = [
            if !held(&address) {
                Some(if address.contains('"') {
                    "a quoted address the list cannot hold"
                } else {
                    "not an address the list takes"
                })
            } else {
                mp_core::blocklist::own_mail(&address, own).map(|_| "your own address")
            },
            if !held(&domain) {
                Some("not a domain the list takes")
            } else {
                mp_core::blocklist::own_mail(&domain, own).map(|_| "your own domain")
            },
        ];
        let selected = match refused {
            [None, _] => 0,
            [Some(_), None] => 1,
            [Some(why_address), Some(why_domain)] => {
                return Err(format!(
                    "Cannot block {address} ({why_address}) or {domain} ({why_domain})"
                ))
            }
        };
        Ok(Self {
            address,
            domain,
            refused,
            selected,
            from_search: false,
        })
    }

    /// The two entries, in the order the rows show them.
    pub fn entries(&self) -> [&str; 2] {
        [&self.address, &self.domain]
    }

    /// Put the cursor on `row` when it is offered; a refused row keeps it
    /// where it was.
    pub fn select(&mut self, row: usize) {
        if self.refused.get(row).is_some_and(Option::is_none) {
            self.selected = row;
        }
    }

    /// The entry Enter blocks.
    pub fn entry(&self) -> &str {
        self.entries()[self.selected.min(1)]
    }
}

/// The blocked senders overlay (`sb`, PERSO-261): the daemon's one list for
/// every account as `sender.list` last answered it, or as the last
/// `sender.blocklist_changed` carried it, with the cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlockedSendersOverlay {
    /// The entries, lowercase and sorted.
    pub entries: Vec<String>,
    /// Cursor into `entries`.
    pub selected: usize,
}

impl BlockedSendersOverlay {
    /// Take a new list, keeping the cursor on its entry when it is still
    /// there, else in range.
    pub fn apply(&mut self, entries: Vec<String>) {
        let kept = self
            .selected_entry()
            .and_then(|old| entries.iter().position(|e| e == old));
        self.entries = entries;
        self.selected = kept.unwrap_or(self.selected.min(self.entries.len().saturating_sub(1)));
    }

    /// The entry under the cursor, `None` on an empty list.
    pub fn selected_entry(&self) -> Option<&str> {
        self.entries.get(self.selected).map(String::as_str)
    }
}

/// Whether the directory picker is in zoxide or browser mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirPickerMode {
    Zoxide,
    Browser,
}

/// Overlay for picking a target directory (for saving attachments).
pub struct DirPicker {
    pub mode: DirPickerMode,
    /// Text input for zoxide query.
    pub query: String,
    /// Results from `zoxide query --list`.
    pub zoxide_results: Vec<PathBuf>,
    /// Whether zoxide is available on this system.
    pub zoxide_available: bool,
    /// Current directory in browser mode.
    pub current_dir: PathBuf,
    /// Subdirectories of `current_dir` (browser mode listing).
    pub dir_entries: Vec<PathBuf>,
    /// Cursor position in the result/entry list.
    pub selected: usize,
    /// The attachment files to save (carried from the attachment picker).
    pub sources: Vec<PathBuf>,
}

pub const STATUS_LOG_CAPACITY: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusLevel {
    Info,
    Success,
    Warning,
    Error,
    Progress,
}

/// The lowest level the activity overlay lists (PERSO-218): `l` there cycles
/// all, warnings and errors, errors, and back. Success, information and
/// progress lines rank below a warning.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ActivityLevelFilter {
    #[default]
    All,
    Warnings,
    Errors,
}

impl ActivityLevelFilter {
    /// The level `l` moves to.
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Warnings,
            Self::Warnings => Self::Errors,
            Self::Errors => Self::All,
        }
    }

    /// How the overlay names it, the desktop's words.
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Warnings => "warnings and errors",
            Self::Errors => "errors",
        }
    }

    /// Whether a line at `level` is at or above this one.
    pub fn keeps(self, level: &StatusLevel) -> bool {
        let rank = match level {
            StatusLevel::Error => 2,
            StatusLevel::Warning => 1,
            StatusLevel::Info | StatusLevel::Success | StatusLevel::Progress => 0,
        };
        let floor = match self {
            Self::All => 0,
            Self::Warnings => 1,
            Self::Errors => 2,
        };
        rank >= floor
    }
}

#[derive(Debug, Clone)]
pub struct StatusEntry {
    pub timestamp: chrono::DateTime<chrono::Local>,
    pub message: String,
    pub level: StatusLevel,
    /// Whether the entry has been on screen: drawn as the narrow status
    /// line's message, in the activity card or in the activity log, or in
    /// the server-search overlay's line (PERSO-429). An unseen warning or
    /// error raises the narrow status line's pill.
    pub seen: bool,
}

// ---------------------------------------------------------------------------
// Mailbox helpers (free functions)
// ---------------------------------------------------------------------------

pub fn build_mailboxes(config: &mp_core::config::AccountConfig) -> Vec<MailboxInfo> {
    let mut result = vec![
        MailboxInfo {
            label: "Inbox".to_string(),
            icon: glyphs::MAILBOX_INBOX.get(),
            id: MailboxRole::Inbox.as_str().to_string(),
            kind: MailboxKind::Inbox,
            server_name: config.mailboxes.inbox.as_ref().map(|m| m.server.clone()),
        },
        MailboxInfo {
            label: "Drafts".to_string(),
            icon: glyphs::DRAFTS.get(),
            id: mp_core::selector::DRAFTS_MAILBOX.to_string(),
            kind: MailboxKind::Drafts,
            server_name: None,
        },
        MailboxInfo {
            label: "Sent".to_string(),
            icon: glyphs::MAILBOX_SENT.get(),
            id: MailboxRole::Sent.as_str().to_string(),
            kind: MailboxKind::Sent,
            server_name: config.mailboxes.sent.as_ref().map(|m| m.server.clone()),
        },
        MailboxInfo {
            label: "Archive".to_string(),
            icon: glyphs::MAILBOX_ARCHIVE.get(),
            id: MailboxRole::Archive.as_str().to_string(),
            kind: MailboxKind::Archive,
            server_name: config.mailboxes.archive.as_ref().map(|m| m.server.clone()),
        },
    ];

    if let Some(ref extras) = config.mailboxes.extra {
        for m in extras {
            result.push(MailboxInfo {
                label: m.server.clone(),
                icon: glyphs::MAILBOX_OTHER.get(),
                id: MailboxRole::Other(m.server.clone()).as_str().to_string(),
                kind: MailboxKind::Extra,
                server_name: Some(m.server.clone()),
            });
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A member of an expanded conversation carries its own attachment mark,
    /// which is what draws its clip and loads its attachment chips.
    #[test]
    fn a_member_carries_its_own_attachment_mark() {
        let member = |has_attachments| ThreadMessage {
            id: 4,
            mailbox: "inbox".to_string(),
            has_attachments,
            ..Default::default()
        };
        assert!(entry_from_member(&member(true), "<t@example.com>", "S").has_attachments);
        assert!(!entry_from_member(&member(false), "<t@example.com>", "S").has_attachments);
    }

    /// A listed draft's `server` member reaches its row as its sync state
    /// (#0143), and a row without one carries none.
    #[test]
    fn a_listed_drafts_server_state_reaches_its_row() {
        use mp_protocol::state::{DraftServer, DraftSyncState};
        let row = |server: Option<DraftServer>| DraftEntry {
            id: "d1".to_string(),
            selector: "mp://work/drafts/d1".to_string(),
            path: "/x/drafts/d1.md".to_string(),
            status: "draft".to_string(),
            to: None,
            cc: None,
            bcc: None,
            subject: Some("A".to_string()),
            date: None,
            valid: true,
            ready: false,
            server,
            note: None,
        };
        assert_eq!(entry_from_draft(row(None)).draft_sync, None);
        let synced = row(Some(DraftServer {
            state: DraftSyncState::Synced,
            synced_at: None,
        }));
        assert_eq!(
            entry_from_draft(synced).draft_sync,
            Some(DraftSyncState::Synced)
        );
        assert_eq!(draft_sync_word(DraftSyncState::Pending), Some("pending"));
        assert_eq!(draft_sync_word(DraftSyncState::Local), None);
    }

    // -----------------------------------------------------------------------
    // Action::suspends_terminal (#0108)
    // -----------------------------------------------------------------------

    /// The full set of actions whose handler reaches `helpers::edit_file`,
    /// derived by reading `src/tui/actions.rs`. `EditCurrent` and
    /// `SearchResultOpen` go through `open_readonly_view`; `Reply`,
    /// `SearchResultReply`, `SearchResultForward` and
    /// `SearchResultForwardAsAttachment` through `write_draft_and_edit`; `OpenLogFile`, `OpenConfigFile` and
    /// `OpenEventSource` edit inline in their own arm; `SendContactVcard`,
    /// `ComposeEditSignature`, `EditSignatureFile` and `ComposeWizardSubmit`
    /// through their named helpers.
    ///
    /// `actions::tests::edit_file_call_sites_are_accounted_for` is the
    /// tripwire for the other direction: it fails when the call sites change.
    #[test]
    fn suspending_actions_are_all_flagged() {
        let suspending = vec![
            Action::EditCurrent,
            Action::Reply(false),
            Action::Reply(true),
            Action::OpenLogFile,
            Action::OpenConfigFile,
            Action::OpenEventSource {
                msg: MessageRef::new(1),
            },
            Action::SendContactVcard {
                contact: mp_core::contacts::Contact {
                    address: "a@example.com".to_string(),
                    display_name: "A".to_string(),
                    sent_to: 0,
                    sent_cc: 0,
                    received: 0,
                    first_seen: String::new(),
                    last_seen: String::new(),
                    source: Default::default(),
                },
            },
            Action::ComposeEditSignature,
            Action::EditSignatureFile {
                name: "work".to_string(),
            },
            Action::EditEventDescription,
            Action::ComposeWizardSubmit,
            Action::SearchResultOpen,
            Action::SearchResultReply(false),
            Action::SearchResultForward,
            Action::SearchResultForwardAsAttachment,
            Action::HandOffNotes,
        ];
        for action in suspending {
            assert!(
                action.suspends_terminal(),
                "{action:?} reaches edit_file and must stop the event drain"
            );
        }
    }

    /// The navigation and mutation actions a held key actually produces are
    /// the ones the drain exists to batch, so a false positive here would
    /// defeat the whole coalescing.
    #[test]
    fn ordinary_actions_do_not_suspend_the_terminal() {
        let safe = vec![
            Action::Fetch,
            Action::Sync,
            Action::ToggleRead,
            Action::MarkAsRead(MessageRef::new(1)),
            Action::ToggleFlag,
            Action::Archive,
            Action::Delete,
            Action::CopyMessageRef,
            Action::OpenAttachment(std::path::PathBuf::from("/tmp/a.pdf")),
            Action::OpenHtmlInBrowser(std::path::PathBuf::from("/tmp/a.html")),
            Action::OpenComposeWizard(ComposeMode::New),
            Action::ComposeWizardCancel,
            Action::SearchResultJump,
            Action::SearchResultYankPath,
            Action::SearchResultFetch,
            Action::SearchResultExport,
            Action::SearchResultArchive,
            Action::SearchResultOpenInBrowser,
            Action::LoadMailbox {
                mailbox_idx: 0,
                generation: 0,
            },
            Action::AttachFileToDraft {
                path: "/tmp/a.pdf".to_string(),
            },
            Action::CopyNotesExport,
        ];
        for action in safe {
            assert!(
                !action.suspends_terminal(),
                "{action:?} stays inside the alternate screen and must not break the drain"
            );
        }
    }

    // -----------------------------------------------------------------------
    // ComposeField navigation order (#0106)
    // -----------------------------------------------------------------------

    /// The Signature field sits between Subject and Body, and the cycle wraps
    /// Body -> To, so its Enter/Ctrl+g behaviour on Body is unchanged.
    #[test]
    fn compose_field_order_puts_signature_before_body() {
        use ComposeField::*;
        let forward: Vec<ComposeField> = {
            let mut v = vec![To];
            let mut f = To;
            for _ in 0..5 {
                f = f.next();
                v.push(f);
            }
            v
        };
        assert_eq!(forward, vec![To, Cc, Bcc, Subject, Signature, Body]);
        assert_eq!(Body.next(), To, "the cycle wraps back to To");
        // prev is the exact inverse.
        assert_eq!(Signature.prev(), Subject);
        assert_eq!(Body.prev(), Signature);
        assert_eq!(To.prev(), Body);
        // Signature is not an address field, so autocomplete never runs on it.
        assert!(!Signature.is_address());
        assert_eq!(Signature.label(), "Signature");
    }

    /// With no inline body field (Forward / EditDraft), navigation skips Body
    /// but never Signature: Subject -> Signature -> To.
    #[test]
    fn signature_participates_even_without_a_body_field() {
        let wizard = ComposeWizard {
            mode: ComposeMode::EditDraft {
                id: "x".to_string(),
            },
            to: String::new(),
            cc: String::new(),
            bcc: String::new(),
            subject: String::new(),
            body: String::new(),
            focus: ComposeField::Signature,
            signature_name: None,
            signature_initial: None,
            signature_edited: false,
            available_signatures: Vec::new(),
            suggestions: Vec::new(),
            suggestion_idx: 0,
            contacts: None,
        };
        assert!(!wizard.has_body_field());
        assert_eq!(wizard.next_field(), ComposeField::To, "Body is skipped");
        let mut at_subject = ComposeWizard {
            focus: ComposeField::Subject,
            ..wizard
        };
        assert_eq!(at_subject.next_field(), ComposeField::Signature);
        at_subject.focus = ComposeField::To;
        assert_eq!(at_subject.prev_field(), ComposeField::Signature);
    }

    // -----------------------------------------------------------------------
    // PreviewBody content stamp (#0093)
    // -----------------------------------------------------------------------

    /// The wrapped-line memo keys on this stamp, so it must move exactly when
    /// the shown content moves and hold still on an unchanged refill (the
    /// skip-draft and primed paths refill the same text every frame).
    #[test]
    fn preview_body_epoch_bumps_on_change_and_holds_on_refill() {
        let mut pb = PreviewBody::default();
        let start = pb.epoch();

        // A new body bumps the stamp.
        pb.fill(None, "hello".to_string());
        let after_first = pb.epoch();
        assert_ne!(after_first, start, "first fill must bump");

        // Refilling the identical (key, text) must not bump: this is the
        // every-frame skip-draft/primed case.
        pb.fill(None, "hello".to_string());
        assert_eq!(pb.epoch(), after_first, "unchanged refill holds the stamp");

        // Different text bumps.
        pb.fill(None, "world".to_string());
        assert_ne!(pb.epoch(), after_first, "changed text bumps");
    }

    // -----------------------------------------------------------------------
    // Search form -> AST (#0086b)
    // -----------------------------------------------------------------------

    use mp_core::search::{Clause, Term};

    #[test]
    fn search_form_empty_is_noop() {
        // A blank form builds nothing: Enter must not dispatch a search.
        let form = SearchForm::default();
        assert!(form.is_blank());
        assert_eq!(form.build_query().unwrap(), None);
    }

    #[test]
    fn search_form_default_scope_is_current_account() {
        assert_eq!(SearchForm::default().scope.0, SearchScope::CurrentAccount);
    }

    #[test]
    fn search_form_builds_every_structured_field() {
        let form = SearchForm {
            from: "boss@corp.com".to_string(),
            to: "me@corp.com".to_string(),
            subject: "budget".to_string(),
            keywords: "invoice OR receipt".to_string(),
            after: "2026-01-01".to_string(),
            before: "2026-07-01".to_string(),
            attachment: true,
            ..Default::default()
        };
        let q = form.build_query().unwrap().expect("non-blank form");
        // No string concatenation: each field is its own AST clause. `keywords`
        // parses as the positional grammar, so `a OR b` is an Or clause.
        assert!(q
            .clauses
            .contains(&Clause::Single(Term::From("boss@corp.com".into()))));
        assert!(q
            .clauses
            .contains(&Clause::Single(Term::To("me@corp.com".into()))));
        assert!(q
            .clauses
            .contains(&Clause::Single(Term::Subject("budget".into()))));
        assert!(q.clauses.contains(&Clause::Or(vec![
            Term::Text("invoice".into()),
            Term::Text("receipt".into()),
        ])));
        assert!(q
            .clauses
            .contains(&Clause::Single(Term::After("2026-01-01".into()))));
        assert!(q
            .clauses
            .contains(&Clause::Single(Term::Before("2026-07-01".into()))));
        assert!(q.clauses.contains(&Clause::Single(Term::HasAttachment)));
    }

    #[test]
    fn search_form_attachment_toggle_only() {
        // The attachment toggle alone is a real (non-blank) query.
        let form = SearchForm {
            attachment: true,
            ..Default::default()
        };
        assert!(!form.is_blank());
        let q = form.build_query().unwrap().unwrap();
        assert_eq!(q.clauses, vec![Clause::Single(Term::HasAttachment)]);
    }

    #[test]
    fn search_form_rejects_bad_date() {
        let form = SearchForm {
            after: "not-a-date".to_string(),
            ..Default::default()
        };
        let err = form.build_query().unwrap_err();
        assert!(err.contains("after"), "date error surfaced: {err}");
    }

    #[test]
    fn search_form_advanced_overrides_structured_fields() {
        // Rule: a non-blank Advanced line takes over; the structured fields are
        // ignored (greyed in the UI). Here `from`/`subject` are set but the
        // built query is exactly what Advanced parses to.
        let form = SearchForm {
            from: "ignored@corp.com".to_string(),
            subject: "ignored".to_string(),
            advanced: "has:attachment".to_string(),
            ..Default::default()
        };
        assert!(form.advanced_active());
        let q = form.build_query().unwrap().unwrap();
        assert_eq!(q.clauses, vec![Clause::Single(Term::HasAttachment)]);
    }

    #[test]
    fn search_form_advanced_parse_error_surfaces() {
        // A malformed Advanced grammar returns the ParseError Display verbatim
        // (its three-line caret message), for the overlay to show.
        let form = SearchForm {
            advanced: "from:x (invoice OR".to_string(),
            ..Default::default()
        };
        let err = form.build_query().unwrap_err();
        assert!(
            err.contains("invalid search query"),
            "ParseError Display surfaced: {err}"
        );
        assert!(err.contains('^'), "caret present: {err}");
    }

    #[test]
    fn search_field_focus_cycles_through_all_nine() {
        // Tab forward from the first field visits every field once and wraps.
        let mut f = SearchField::Scope;
        let mut seen = vec![f];
        for _ in 0..8 {
            f = f.next();
            seen.push(f);
        }
        assert_eq!(seen.len(), 9);
        assert_eq!(f.next(), SearchField::Scope, "wraps to the start");
        // Shift-Tab is the exact inverse.
        assert_eq!(SearchField::Scope.prev(), SearchField::Advanced);
        assert_eq!(SearchField::From.prev(), SearchField::Scope);
        // Every field is distinct in the cycle.
        let mut uniq = seen.clone();
        uniq.sort_by_key(|f| f.label());
        uniq.dedup_by_key(|f| f.label());
        assert_eq!(uniq.len(), 9);
    }

    #[test]
    fn search_field_toggles_are_not_text() {
        assert!(!SearchField::Scope.is_text());
        assert!(!SearchField::Attachment.is_text());
        assert!(SearchField::From.is_text());
        assert!(SearchField::Advanced.is_text());
    }

    // -----------------------------------------------------------------------
    // extract_display_name
    // -----------------------------------------------------------------------

    #[test]
    fn test_extract_display_name_full_address() {
        assert_eq!(extract_display_name("John Doe <john@x.com>"), "John Doe");
    }

    #[test]
    fn test_extract_display_name_bare_email() {
        assert_eq!(extract_display_name("john@x.com"), "john@x.com");
    }

    #[test]
    fn test_extract_display_name_no_name() {
        assert_eq!(extract_display_name("<john@x.com>"), "john@x.com");
    }

    #[test]
    fn test_extract_display_name_quoted() {
        assert_eq!(
            extract_display_name("\"John Doe\" <john@x.com>"),
            "John Doe"
        );
    }

    #[test]
    fn test_extract_display_name_empty() {
        assert_eq!(extract_display_name(""), "");
    }

    #[test]
    fn a_quoted_display_name_is_shown_unquoted_and_unescaped() {
        assert_eq!(
            extract_display_name(r#""Doe, Jane" <jane@x.com>"#),
            "Doe, Jane"
        );
        assert_eq!(
            extract_display_name(r#""Jane \"JJ\" Doe" <jane@x.com>"#),
            r#"Jane "JJ" Doe"#
        );
        // The name of the mailbox the last `<...>` holds, never one a
        // quoted name carries.
        assert_eq!(
            extract_display_name(r#""Bob <bob@x.com>" <alice@y.com>"#),
            "Bob <bob@x.com>"
        );
        // Graph's name that only repeats the address.
        assert_eq!(
            extract_display_name(r#""jane@x.com" <jane@x.com>"#),
            "jane@x.com"
        );
    }

    #[test]
    fn a_recipient_list_shows_its_first_recipient_unquoted() {
        assert_eq!(
            first_recipient_name(r#""Doe, Jane" <jane@x.com>, Bob <bob@y.com>"#),
            "Doe, Jane"
        );
        assert_eq!(first_recipient_name("bob@y.com, c@z.com"), "bob@y.com");
        assert_eq!(first_recipient_name(""), "");
    }

    /// The key the sidebar queries the store with is the key the sync path
    /// hands to ingest, for every mailbox including the unmapped ones.
    ///
    /// It used to be the leaf of a directory path, and for an unmapped mailbox
    /// that leaf was a *slug*: an extra mailbox called `INBOX.Archive` listed
    /// under `inbox-archive` while ingest filed its rows under
    /// `INBOX.Archive`, so it showed empty and counted zero (#0064).
    #[test]
    fn the_sidebar_key_is_the_key_ingest_writes() {
        let mapping = |server: &str| mp_core::config::MailboxMapping {
            server: server.to_string(),
        };
        let config = mp_core::config::AccountConfig {
            name: "tum".to_string(),
            mailboxes: mp_core::config::MailboxesConfig {
                inbox: Some(mapping("INBOX")),
                archive: Some(mapping("Archive")),
                sent: Some(mapping("Sent")),
                extra: Some(vec![mapping("INBOX.Archive")]),
                ..Default::default()
            },
            ..Default::default()
        };

        let keys: Vec<String> = build_mailboxes(&config).iter().map(mailbox_key).collect();
        assert_eq!(
            keys,
            ["inbox", "drafts", "sent", "archive", "INBOX.Archive"]
        );

        for (role, _) in mp_core::config::all_configured_mailboxes(&config) {
            assert!(
                keys.contains(&role.as_str().to_string()),
                "the sidebar has no slot for the rows ingest files under '{role}'"
            );
        }
    }

    /// The `status` string the headers pane shows is derived from the mailbox,
    /// and that derivation lives in exactly one place now that `EmailStatus`
    /// no longer carries the file-era placement states (#0064).
    #[test]
    fn status_is_derived_from_the_mailbox() {
        assert_eq!(status_for_mailbox("inbox"), "inbox");
        assert_eq!(status_for_mailbox("archive"), "archived");
        assert_eq!(status_for_mailbox("sent"), "sent");
        assert_eq!(status_for_mailbox("drafts"), "draft");
        assert_eq!(status_for_mailbox("some-folder"), "inbox");
        // The role reading is case-insensitive, so a mailbox synced as
        // `--mailbox INBOX` shows the inbox status, not the extra one.
        assert_eq!(status_for_mailbox("INBOX"), "inbox");
        assert_eq!(status_for_mailbox("Archive"), "archived");
    }
}
