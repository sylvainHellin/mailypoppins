//! The message listing row, typed, plus the two shapes P5-U10c adds around it
//! (#0126).
//!
//! `message.list` has answered with a row since P2, and every client has read
//! that row by indexing a `serde_json::Value` with string literals. The TUI
//! cannot: `src/tui/app/types.rs`'s `entry_from_row` takes a
//! `store::read::MessageRow`, which is the store's own type and the last
//! reason `src/tui/` imports `crate::store`. This module is the wire type that
//! replaces it, so a client builds a list entry from what the daemon sent and
//! never opens a store to do it.
//!
//! Three rules run through the file:
//!
//! - **Every field but the identity defaults.** The fixture committed at P2
//!   predates `selector`, and a client that refused a row over a field it
//!   would have rendered as empty turns an additive protocol change into a
//!   list that will not paint.
//! - **`cc`, `reply_to` and `bcc` are `Option<String>` and `from`, `to`,
//!   `subject` and `date_display` are `String`.** That is the split
//!   `docs/daemon-protocol.md` documents: an absent Cc is a different fact
//!   from an empty one, and an absent `From:` is not.
//! - **`selector` is the daemon's spelling, not a client's.** Rendering
//!   `mp://<account>/<mailbox>/<key>` client-side would be a second
//!   implementation of `mp_core::selector`'s percent-encoding and of the
//!   `message_key` normalisation, and `tests/cli_selector_contract.rs` pins
//!   only the CLI's. One string on the wire, one grammar in the tree.

use serde::{Deserialize, Serialize};

/// The four flag axes the store keeps, as a listing row carries them.
///
/// An object of four booleans rather than a set of strings, because a renderer
/// branches on each axis independently and a missing axis is `false` rather
/// than unknown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MessageFlags {
    /// The server has flagged it `\Seen`.
    #[serde(default)]
    pub seen: bool,
    /// `\Answered`.
    #[serde(default)]
    pub answered: bool,
    /// `$Forwarded`.
    #[serde(default)]
    pub forwarded: bool,
    /// `\Flagged`, the star, which is a marker of its own rather than a state
    /// of the read/answered/forwarded axis (P5-U4).
    #[serde(default)]
    pub flagged: bool,
}

/// One row of a `message.list` answer, and the envelope half of a
/// `message.search` hit.
///
/// The field set is the one `docs/daemon-protocol.md` documents and
/// `crates/mp-protocol/fixtures/message.list.response.json` pins, plus
/// `selector` (P5-U10c).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MessageListRow {
    /// `messages.id`, the synthetic row key a client holds a listed row by and
    /// addresses `message.get` with as `row_id`.
    ///
    /// Per store and per session: it survives no store rebuild, and a client
    /// that persisted one would be naming a row that may since have become
    /// another message.
    pub id: i64,
    /// The server's uid within the mailbox, which with the mailbox makes the
    /// `"<mailbox>/<uid>"` the handle methods take.
    #[serde(default)]
    pub uid: i64,
    /// The `Message-ID:` header verbatim as ingest stored it, angle brackets
    /// included.
    #[serde(default)]
    pub message_id: String,
    /// The `From:` header, `""` when the message carried none.
    #[serde(default)]
    pub from: String,
    /// The `To:` header, `""` when the message carried none.
    #[serde(default)]
    pub to: String,
    /// The `Cc:` header, `null` when the message carried none.
    #[serde(default)]
    pub cc: Option<String>,
    /// The `Reply-To:` header, `null` when the message carried none.
    #[serde(default)]
    pub reply_to: Option<String>,
    /// The `Bcc:` header, `null` when the message carried none.
    #[serde(default)]
    pub bcc: Option<String>,
    /// The `Subject:` header, `""` when the message carried none. A client
    /// renders its own placeholder; the wire does not invent one.
    #[serde(default)]
    pub subject: String,
    /// The UTC sort key every stack orders by, `mp_core::parse::resolve_date`'s.
    #[serde(default)]
    pub date_sort: String,
    /// The `Date:` header as the store holds it, which is the column a listing
    /// prints.
    #[serde(default)]
    pub date_display: String,
    /// The four axes.
    #[serde(default)]
    pub flags: MessageFlags,
    /// Whether the message has user-facing attachments, so a badge costs no
    /// blob read.
    #[serde(default)]
    pub has_attachments: bool,
    /// Whether the row carries an iMIP payload, likewise.
    #[serde(default)]
    pub is_invite: bool,
    /// The canonical `mp://<account>/<mailbox>/<key>` of this message,
    /// rendered daemon-side by `mp_core::selector::Selector::for_listed`
    /// (P5-U10c, `RD-07`), with `/<uid>` appended when its mailbox holds
    /// another row under the same Message-ID, so it names this copy
    /// (PERSO-244).
    ///
    /// `""` for a row a daemon older than P5-U10c produced, which is the only
    /// way the field is ever absent: every row this build serves carries one,
    /// because every row has a mailbox and a `Message-ID` key.
    #[serde(default)]
    pub selector: String,
    /// The state of the note on this message (PERSO-315), absent when it has
    /// none, so a list draws the note glyph beside the star with no second
    /// call. A note is on the message's account and Message-ID, so every copy
    /// carries it: in the Inbox and in Sent, under a label, and both copies
    /// of a Message-ID held twice in one mailbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub note: Option<crate::note::NoteState>,
}

/// The whole `message.list` answer in its default `projection: "list"` form.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MessageListing {
    /// The account that was listed.
    pub account: String,
    /// The mailbox id the daemon resolved, not the spelling that was sent.
    pub mailbox: String,
    /// How many messages the mailbox holds, ignoring `limit`.
    #[serde(default)]
    pub total: u64,
    /// The rows, in `date_sort DESC, id DESC`.
    #[serde(default)]
    pub messages: Vec<MessageListRow>,
}

/// The windowed listing: a run of about two hundred rows of one mailbox
/// around a place, with the mailbox's total and the run's position, instead
/// of the whole mailbox.
pub const METHOD_MESSAGE_LIST_WINDOW: &str = "message.list_window";

/// The most rows one `message.list_window` answer carries: `after` is cut to
/// it, then `before` to what is left.
pub const LIST_WINDOW_MAX_ROWS: u32 = 1000;

/// `ord[0]` of a row stored without a stamp, `-2^53`: below every stamp
/// the daemon writes (no parsed date reaches it) and the lowest integer a
/// double holds with its neighbours, so a JavaScript client sends it back
/// as it came.
pub const ORD_UNDATED: i64 = -(1 << 53);

/// The flags of a [`ListRow`]: the four axes of [`MessageFlags`], each sent
/// only when set, so a row with none set carries `{}` and an absent member
/// reads as `false`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ListFlags {
    /// As [`MessageFlags::seen`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub seen: bool,
    /// As [`MessageFlags::answered`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub answered: bool,
    /// As [`MessageFlags::forwarded`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub forwarded: bool,
    /// As [`MessageFlags::flagged`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub flagged: bool,
}

impl From<MessageFlags> for ListFlags {
    fn from(flags: MessageFlags) -> Self {
        Self {
            seen: flags.seen,
            answered: flags.answered,
            forwarded: flags.forwarded,
            flagged: flags.flagged,
        }
    }
}

impl From<ListFlags> for MessageFlags {
    fn from(flags: ListFlags) -> Self {
        Self {
            seen: flags.seen,
            answered: flags.answered,
            forwarded: flags.forwarded,
            flagged: flags.flagged,
        }
    }
}

/// One row of a `message.list_window` answer: the fields a list draws, its
/// selector key and its place in the order.
///
/// Leaner than [`MessageListRow`]: no `message_id`, `cc`, `reply_to` or
/// `bcc`, which only a reading pane shows, no `date_sort`, whose instant is
/// `ord[0]`, the selector without the account and mailbox every row of one
/// answer shares, and a `false` member left out rather than sent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ListRow {
    /// As [`MessageListRow::date_display`]: the `Date:` header as it came,
    /// `""` when the message carried none.
    #[serde(default)]
    pub date_display: String,
    /// The four axes, each present only when set.
    #[serde(default)]
    pub flags: ListFlags,
    /// The `From:` header, `""` when the message carried none.
    #[serde(default)]
    pub from: String,
    /// As [`MessageListRow::has_attachments`]; sent only when `true`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub has_attachments: bool,
    /// As [`MessageListRow::id`].
    pub id: i64,
    /// As [`MessageListRow::is_invite`]; sent only when `true`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub is_invite: bool,
    /// The last segment of the row's selector, already percent-encoded: the
    /// `Message-ID` key, with `/<uid>` when its mailbox holds another row
    /// under the same one. The selector is the answer's `selector_prefix`
    /// followed by this key, and a client joins the two and nothing else.
    pub key: String,
    /// As [`MessageListRow::note`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub note: Option<crate::note::NoteState>,
    /// The row's place in the order, `[date, id]`: the integer stamp the
    /// mailbox sorts by and the row id. A row is above another when its `ord`
    /// is the greater pair, compared member by member. Both members are
    /// integers a double holds exactly, so a JavaScript client sends them
    /// back unchanged.
    ///
    /// `ord[0]` is the `Date:` header's instant in unix seconds (UTC), the
    /// instant `message.list`'s `date_sort` spells, which a client formats in
    /// its own time zone. `0` (a header the daemon could not parse) and
    /// [`ORD_UNDATED`] (`-2^53`, a row stored without a stamp, below every
    /// dated row) carry no date to show;
    /// a client that wants one for such a row parses `date_display`.
    pub ord: [i64; 2],
    /// The `Subject:` header, `""` when the message carried none.
    #[serde(default)]
    pub subject: String,
    /// The `To:` header, `""` when the message carried none.
    #[serde(default)]
    pub to: String,
}

/// The optional capability a daemon names at the handshake when every change
/// it makes to a flat list publishes a [`ListPatch`], with the exceptions the
/// protocol document names: a client holding a list whole may then fold the
/// patches instead of reading the list again on a `state.invalidate`.
pub const LIST_PATCH_COMPLETE: &str = "list.patch.complete";

/// The optional capability a daemon names at the handshake when every change
/// it makes to a conversation list publishes a [`ConversationPatch`], drafts
/// and notes included, with the exceptions the protocol document names: a
/// client holding conversations whole may then fold the patches instead of
/// reading them again on a `state.invalidate`, a `draft.changed` or a
/// `note.changed`.
pub const CONVERSATION_PATCH_COMPLETE: &str = "conversation.patch.complete";

/// The most ops one [`ListPatch`] carries: past it the patch is one
/// [`ListPatchOp::Reset`].
pub const LIST_PATCH_MAX_OPS: usize = 200;

/// The most bytes the serialised `ops` of one [`ListPatch`] take: past it the
/// patch is one [`ListPatchOp::Reset`].
pub const LIST_PATCH_MAX_BYTES: usize = 64 * 1024;

/// The payload of a `list.patch` event: the rows one user action changed in
/// one mailbox, after the store committed them.
///
/// A client that holds a window of `mailbox` applies `ops` in order to the
/// rows it holds; one that holds none ignores it. A move is two patches, a
/// `remove` from the source and an `insert` into the destination.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ListPatch {
    /// The account the rows belong to.
    pub account: String,
    /// The mailbox id, as `message.list_window` answers it.
    pub mailbox: String,
    /// How many messages the mailbox holds after the change, unfiltered:
    /// the `total` of a `message.list_window` answer with no filter.
    /// Required: a payload without it is not a patch.
    pub total: u64,
    /// What changed, in order.
    #[serde(default)]
    pub ops: Vec<ListPatchOp>,
}

/// One change of a [`ListPatch`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum ListPatchOp {
    /// A row joined the mailbox, at its `ord`.
    Insert { row: ListRow },
    /// A row the mailbox holds changed, its `ord` with it: the client
    /// replaces the row of the same `id`.
    Update { row: ListRow },
    /// The row `id` left the mailbox. `ord` is the place it had, so a client
    /// that holds a window knows whether the row was in it, above it or below
    /// it without holding the row.
    Remove { id: i64, ord: [i64; 2] },
    /// More changed than a patch carries: the client reads its window again.
    Reset,
    /// An op this build does not know, from a later daemon: the client
    /// applies it as [`ListPatchOp::Reset`], so one new kind of op never
    /// makes it refuse the whole patch. The daemon never sends it.
    #[serde(other)]
    Unknown,
}

/// The payload of a `conversation.patch` event: the conversations one change
/// altered in one mailbox, as `message.list_conversations` lists them, after
/// the store committed the change.
///
/// A client that holds the conversation list of `mailbox` applies `ops` in
/// order and ends with the list a fresh `message.list_conversations` answers:
/// the same rows in the same order. One that holds none ignores it. The ops
/// past [`LIST_PATCH_MAX_OPS`] or [`LIST_PATCH_MAX_BYTES`] are one
/// [`ConversationPatchOp::Reset`], as a [`ListPatch`]'s are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ConversationPatch {
    /// The account the conversations belong to.
    pub account: String,
    /// The mailbox id, as `message.list_conversations` takes it.
    pub mailbox: String,
    /// What changed, in order.
    #[serde(default)]
    pub ops: Vec<ConversationPatchOp>,
}

/// One change of a [`ConversationPatch`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum ConversationPatchOp {
    /// The conversations keyed `thread_id` as the mailbox lists them now,
    /// whole: the client drops every row it holds with that `thread_id` and
    /// places each of `rows` by its `ord` among the rows it holds. Nearly
    /// always one row; more when copies of one message without a thread, or
    /// such a copy and a thread named after it, share the key.
    Set {
        thread_id: String,
        rows: Vec<ConversationRow>,
    },
    /// The mailbox no longer lists the conversation `thread_id`; a client
    /// not holding it does nothing.
    Remove { thread_id: String },
    /// More changed than a patch carries: the client reads the mailbox's
    /// conversations again.
    Reset,
    /// An op this build does not know, from a later daemon: the client
    /// applies it as [`ConversationPatchOp::Reset`]. The daemon never sends
    /// it.
    #[serde(other)]
    Unknown,
}

/// The end of a mailbox a `message.list_window` anchor names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum WindowEdge {
    /// The newest row.
    Start,
    /// The oldest row.
    End,
}

/// Where a `message.list_window` is read around: the gap between two rows its
/// `before` rows are read above and its `after` rows below.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(untagged)]
pub enum WindowAnchor {
    /// Just above row `id`; when the mailbox no longer holds it, the place
    /// `ord` names (the `ord` the row had), else the top.
    Id {
        id: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts", ts(optional))]
        ord: Option<[i64; 2]>,
    },
    /// The top or the bottom.
    Edge { edge: WindowEdge },
    /// `YYYY-MM-DD`: just above the newest row dated on or before that UTC
    /// day.
    Date { date: String },
    /// Just above the row at this index of the order, the bottom past the
    /// last row.
    Position { position: u64 },
    /// A cursor of an earlier answer; `after` and `before` name the same gap,
    /// and the request's own `before` and `after` say which way to read.
    After { after: String },
    /// As `After`.
    Before { before: String },
}

/// What a `message.list_window` lists: one row per message, the only view
/// this build serves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum WindowView {
    #[default]
    Messages,
}

/// The `params` of `message.list_window`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MessageListWindowParams {
    pub account: String,
    pub mailbox: String,
    #[serde(default)]
    pub view: WindowView,
    pub anchor: WindowAnchor,
    /// How many rows to read above the anchor's gap.
    #[serde(default)]
    pub before: u32,
    /// How many rows to read below it, the anchor's own row first.
    #[serde(default)]
    pub after: u32,
    /// The rows to list, the whole mailbox when absent. Every place the
    /// answer names (`position`, `anchor_index`, the edges) is then in the
    /// filtered order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub filter: Option<ListFilter>,
}

/// The in-list filter of `message.list_window` and `message.window_ids`: the
/// rows that match every condition set, the whole mailbox for none.
///
/// `text` is matched by the one rule every client shares
/// (`mp_core::list_filter`): a row matches when its subject, sender,
/// first recipient or date, as the list shows them and lowercased, contains
/// the text lowercased.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ListFilter {
    /// The typed text, at most [`LIST_FILTER_MAX_CHARS`] characters; empty
    /// matches every row.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    #[cfg_attr(feature = "ts", ts(as = "Option<String>", optional))]
    pub text: String,
    /// Only flagged rows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub flagged: bool,
    /// Only rows with a note.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub noted: bool,
}

/// The longest [`ListFilter::text`] accepted, in characters.
pub const LIST_FILTER_MAX_CHARS: usize = 1024;

/// The `message.list_window` answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MessageListWindow {
    /// The account that was listed.
    pub account: String,
    /// The cursor of the gap just below the last row, which a request
    /// anchored on it reads on downwards from with `after`.
    pub after_cursor: String,
    /// How many of `rows` are above the anchor's gap: the index of the
    /// anchor's own row when it has one.
    #[serde(default)]
    pub anchor_index: u64,
    /// The daemon's event revision, read before the rows: a later event with a
    /// revision at or below it is already in them.
    #[serde(default)]
    pub as_of: u64,
    /// Whether the last row is the mailbox's last: nothing is below the
    /// window.
    #[serde(default)]
    pub at_end: bool,
    /// Whether `rows[0]` is the mailbox's first row: nothing is above the
    /// window.
    #[serde(default)]
    pub at_start: bool,
    /// The cursor of the gap just above `rows[0]`, which a request anchored
    /// on it reads on upwards from with `before`. Both cursors name the
    /// anchor's gap when no row was read.
    pub before_cursor: String,
    /// How many of the mailbox's messages the request's `filter` keeps, sent
    /// only when the request had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub filtered_total: Option<u64>,
    /// The mailbox id the daemon resolved, not the spelling that was sent.
    pub mailbox: String,
    /// The index of `rows[0]` in the mailbox's order (the filtered order
    /// under a `filter`), of the anchor's gap when no row was read.
    #[serde(default)]
    pub position: u64,
    /// The rows, in `date_sort DESC, id DESC`.
    #[serde(default)]
    pub rows: Vec<ListRow>,
    /// `mp://<account>/<mailbox>/`, which each row's `key` completes into its
    /// selector.
    pub selector_prefix: String,
    /// How many messages the mailbox holds.
    #[serde(default)]
    pub total: u64,
    /// Whether a change of the account may be in the rows while its
    /// `list.patch` is still to come above `as_of`: the client then reads the
    /// window again at the first `list.patch` of the mailbox above `as_of`
    /// instead of applying it. Sent only when `true`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(feature = "ts", ts(as = "Option<bool>", optional))]
    pub unsettled: bool,
}

/// The ids of every message of one mailbox a filter keeps, in the listing's
/// order: what select all acts on.
pub const METHOD_MESSAGE_WINDOW_IDS: &str = "message.window_ids";

/// The `params` of `message.window_ids`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MessageWindowIdsParams {
    pub account: String,
    pub mailbox: String,
    /// As `message.list_window`'s; every message of the mailbox when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub filter: Option<ListFilter>,
}

/// The `message.window_ids` answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MessageWindowIds {
    /// The account that was listed.
    pub account: String,
    /// The daemon's event revision, read before the ids, as
    /// [`MessageListWindow::as_of`].
    #[serde(default)]
    pub as_of: u64,
    /// The ids of the messages the filter keeps, in `date_sort DESC, id DESC`:
    /// a filtered window's rows are a run of them.
    #[serde(default)]
    pub ids: Vec<i64>,
    /// The mailbox id the daemon resolved, not the spelling that was sent.
    pub mailbox: String,
    /// How many messages the mailbox holds, filtered or not.
    #[serde(default)]
    pub total: u64,
}

/// The operation that streams one whole mailbox to the calling connection
/// (#0138).
///
/// A twin of `message.list` named after how it differs, as
/// `message.search_server` is: it answers [`MessageListStreamStarted`] at
/// once and then sends the rows as [`MessageRowsChunk`] notifications of method
/// [`crate::METHOD_MESSAGE_ROWS`], so a mailbox past the 16 MiB response cap
/// still lists.
pub const METHOD_MESSAGE_LIST_STREAM: &str = "message.list_stream";

/// The immediate answer of `message.list_stream` (#0138).
///
/// An operation answer with members beside the id, on the precedent of
/// `send.draft`'s `{operation_id, held}`: the daemon reads the whole mailbox
/// before it answers, so `total` is the exact number of rows the stream will
/// carry, and a client checks the stream against it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MessageListStreamStarted {
    /// The operation the rows and the finish belong to.
    pub operation_id: String,
    /// The account that is being listed.
    pub account: String,
    /// The mailbox id the daemon resolved, not the spelling that was sent.
    pub mailbox: String,
    /// How many rows the stream carries, which is the mailbox's row count at
    /// the one read the daemon made.
    #[serde(default)]
    pub total: u64,
}

/// The `params` of one `message.rows` notification: a contiguous run of a
/// streamed listing (#0138).
///
/// `offset` is the position of the first row in the stream, not a request
/// parameter: the first chunk starts at `0`, each next one where the last one
/// ended, and the last one ends at the answer's `total`. A client that sees a
/// gap, or a row past `total`, holds a broken stream and keeps the list it had.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct MessageRowsChunk {
    /// The position of `rows[0]` in the stream.
    pub offset: u64,
    /// The `message.list_stream` operation this chunk belongs to.
    pub operation_id: String,
    /// The rows, `message.list` rows byte for byte, newest first.
    #[serde(default)]
    pub rows: Vec<MessageListRow>,
}

/// How every `message.rows` frame a daemon writes begins: the envelope's keys
/// sorted and compact, the bytes `frame::encode` of the same notification
/// produces and the daemon's chunk encoder writes by hand (#0138).
pub const MESSAGE_ROWS_FRAME_PREFIX: &str = r#"{"jsonrpc":"2.0","method":"message.rows","params":"#;

impl MessageRowsChunk {
    /// One frame line decoded straight into the chunk it carries, without the
    /// `serde_json::Value` tree a generic frame decode builds (PERSO-106).
    ///
    /// `None` for a line that is not a `message.rows` frame in the daemon's
    /// own spelling ([`MESSAGE_ROWS_FRAME_PREFIX`]) or that does not decode as
    /// one: the caller then decodes the line generically, so a chunk spelled
    /// differently still arrives, and a malformed one is reported by whoever
    /// reads it rather than lost here.
    pub fn from_frame_line(line: &str) -> Option<MessageRowsChunk> {
        /// The envelope around the params; `jsonrpc` and `method` are what
        /// the prefix already matched.
        #[derive(Deserialize)]
        struct Frame {
            params: MessageRowsChunk,
        }
        if !line.starts_with(MESSAGE_ROWS_FRAME_PREFIX) {
            return None;
        }
        serde_json::from_str::<Frame>(line)
            .ok()
            .map(|frame| frame.params)
    }
}

/// The operation that streams one mailbox as conversations to the calling
/// connection (#0142, PERSO-138).
///
/// A twin of [`METHOD_MESSAGE_LIST_STREAM`] named after how it differs: it
/// answers [`MessageListStreamStarted`] at once, with `total` the number of
/// conversations, and then sends the rows as [`ConversationRowsChunk`]
/// notifications of method [`crate::METHOD_MESSAGE_CONVERSATIONS`], on every
/// rule of the flat stream.
pub const METHOD_MESSAGE_LIST_CONVERSATIONS: &str = "message.list_conversations";

/// One conversation of a mailbox, as `message.list_conversations` streams it
/// (#0142, PERSO-138).
///
/// The fields are declared in key order on purpose, as the daemon's own wire
/// row is: `serde_json` without `preserve_order` sorts an object's keys, so
/// this order is the one the hand-built frame and `frame::encode` of the same
/// value both put on the wire.
///
/// A conversation is the set of rows ingest gave one `thread_id`, across every
/// mailbox, the rows of the account's `drafts` mailbox excluded; a row with no
/// `thread_id` is a conversation of one keyed by its own `Message-ID`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ConversationRow {
    /// The conversation's messages across every mailbox, one per `Message-ID`.
    #[serde(default)]
    pub count: u64,
    /// The `Date:` of the newest member across every mailbox, which is the
    /// date the row prints: a reply sent today lifts an inbox conversation.
    #[serde(default)]
    pub date_display: String,
    /// The UTC sort key of that newest member, spelled as a listing row's.
    #[serde(default)]
    pub date_sort: String,
    /// Whether a member in the listed mailbox is flagged, the members the flag
    /// action on the row toggles.
    #[serde(default)]
    pub flagged: bool,
    /// Whether any member, in any mailbox, has an attachment.
    #[serde(default)]
    pub has_attachments: bool,
    /// Whether an indexed draft answers or forwards a member.
    #[serde(default)]
    pub has_draft: bool,
    /// The newest copy of a member in the listed mailbox, a `message.list` row
    /// byte for byte; the row a collapsed conversation previews.
    #[serde(default)]
    pub latest: MessageListRow,
    /// The distinct mailboxes the members live in, sorted.
    #[serde(default)]
    pub mailboxes: Vec<String>,
    /// The `messages.id` of every member row in the listed mailbox, newest
    /// first, two copies of one `Message-ID` included: each is a server copy
    /// an action on the row has to reach.
    #[serde(default)]
    pub member_ids: Vec<i64>,
    /// The most pressing state among the notes on the members, in any
    /// mailbox (PERSO-315): `open` before `handed_off` before `done`, absent
    /// when no member has a note. `latest.note` is the latest message's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub note: Option<crate::note::NoteState>,
    /// The row's place in the listing, `[date_sort, id]` of the newest
    /// member's stamp across every mailbox and of `latest`, the order the
    /// listing sorts by, descending: what a `conversation.patch` upsert is
    /// placed by. Absent from a daemon older than the conversation patch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub ord: Option<[i64; 2]>,
    /// The members' `From:` headers verbatim, one per address compared
    /// case-insensitively, newest first, at most five.
    #[serde(default)]
    pub participants: Vec<String>,
    /// The `thread_id` the members share, which `message.thread` and a
    /// client's selection hold the row by.
    pub thread_id: String,
    /// The `Message-ID`s with an unseen copy in the listed mailbox.
    #[serde(default)]
    pub unread: u64,
}

/// The `params` of one `message.conversations` notification: a contiguous run
/// of a `message.list_conversations` stream, under the rules of
/// [`MessageRowsChunk`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ConversationRowsChunk {
    /// The position of `rows[0]` in the stream.
    pub offset: u64,
    /// The `message.list_conversations` operation this chunk belongs to.
    pub operation_id: String,
    /// The conversations, newest first.
    #[serde(default)]
    pub rows: Vec<ConversationRow>,
}

/// How every `message.conversations` frame a daemon writes begins, the twin of
/// [`MESSAGE_ROWS_FRAME_PREFIX`].
pub const CONVERSATION_ROWS_FRAME_PREFIX: &str =
    r#"{"jsonrpc":"2.0","method":"message.conversations","params":"#;

impl ConversationRowsChunk {
    /// One frame line decoded straight into the chunk it carries, as
    /// [`MessageRowsChunk::from_frame_line`] does for the flat stream.
    ///
    /// `None` for a line that is not a `message.conversations` frame in the
    /// daemon's own spelling or that does not decode as one, which the caller
    /// then decodes generically.
    pub fn from_frame_line(line: &str) -> Option<ConversationRowsChunk> {
        /// The envelope around the params.
        #[derive(Deserialize)]
        struct Frame {
            params: ConversationRowsChunk,
        }
        if !line.starts_with(CONVERSATION_ROWS_FRAME_PREFIX) {
            return None;
        }
        serde_json::from_str::<Frame>(line)
            .ok()
            .map(|frame| frame.params)
    }
}

/// One whole `message.list_conversations` stream, collected: the twin of
/// [`MessageListing`] a client holds a grouped mailbox in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ConversationListing {
    /// The account that was listed.
    pub account: String,
    /// The mailbox id the daemon resolved, not the spelling that was sent.
    pub mailbox: String,
    /// How many conversations the stream carried.
    #[serde(default)]
    pub total: u64,
    /// The conversations, newest first.
    #[serde(default)]
    pub conversations: Vec<ConversationRow>,
}

/// One message of a conversation, as `message.thread` answers it (P5-U10d,
/// `LST-10`).
///
/// A row of its own rather than a [`MessageListRow`], because a conversation
/// crosses mailboxes: a listing names its mailbox once and every row of it is
/// in that mailbox, while a thread holds the Inbox copy and the archived
/// original side by side and the overlay switches mailbox when it opens one.
/// It carries what the overlay and an expanded conversation row use, which is
/// why there is no `date_sort` here: the daemon orders the conversation oldest
/// first, and a client that shows it newest first reverses that order rather
/// than inventing one of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ThreadMessage {
    /// `messages.id`, the same synthetic row key [`MessageListRow`] carries
    /// under the same name, which is what the overlay opens the message with.
    pub id: i64,
    /// The mailbox this copy lives in, as the store holds it.
    ///
    /// The one field a listing row has no use for: the overlay prints it and
    /// its `Enter` switches mailbox when the highlighted message is in another
    /// one.
    #[serde(default)]
    pub mailbox: String,
    /// The `Message-ID:` header verbatim, which is the identity the
    /// conversation is deduped over: one logical message is one row even when
    /// the store holds it twice.
    #[serde(default)]
    pub message_id: String,
    /// The `From:` header, `""` when the message carried none. The display
    /// name is extracted client-side, as it is for a listing row.
    #[serde(default)]
    pub from: String,
    /// Whether the member is the user's own message (PERSO-179), which
    /// is what a client draws the user's own messages apart by.
    ///
    /// Decided daemon-side on the address, or on the Sent mailbox: a copy of a
    /// message the user sent to themselves sits in the Inbox and is still
    /// theirs, a Sent copy is theirs whatever address it went out from, and
    /// the daemon is the one side that holds the configuration naming the
    /// addresses. A draft member is always the account's own.
    /// `false` from a daemon older than the field.
    #[serde(default)]
    pub own: bool,
    /// The `Date:` header as the store holds it, which is the column the
    /// overlay prints.
    #[serde(default)]
    pub date_display: String,
    /// The four flag axes, which draw the same markers a list row draws.
    #[serde(default)]
    pub flags: MessageFlags,
    /// Whether this member carries an attachment, the `has_attachments` a
    /// listing row carries for the same copy, so a client draws the clip on
    /// the message that holds the file rather than on the whole
    /// conversation. `false` for a draft member and from a daemon older than
    /// the field.
    #[serde(default)]
    pub has_attachments: bool,
    /// Whether this is the message the conversation was opened from.
    ///
    /// Decided daemon-side on the `Message-ID`, not on the row id: the store
    /// may hold two copies of the addressed message and the dedup keeps the
    /// first one ingest saw, so the row marked `current` can carry an `id`
    /// other than the one the call addressed.
    #[serde(default)]
    pub current: bool,
    /// The draft id of a draft member, which `message.thread` answers with
    /// `include_drafts` (#0142); absent for a message, so an answer without
    /// drafts is the one it was before the field existed.
    ///
    /// A draft member carries `id: 0`, `mailbox: "drafts"`, an empty
    /// `message_id`, the account's address as `from` and the frontmatter
    /// `date` as `date_display`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_id: Option<String>,
    /// The `mp://` selector of this member, the one a listing row carries
    /// for the same copy, a UID-qualified one included (PERSO-244):
    /// `mp://<account>/drafts/<id>` for a draft member (#0142).
    ///
    /// It is what `y` copies on an expanded member; spelled by the daemon so
    /// every client applies the one encoding rule. `""` from a daemon older
    /// than the field.
    #[serde(default)]
    pub selector: String,
    /// The file of a draft member, the path `y` copies on a draft in the
    /// desktop (#0142); absent for a message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The state of the note on this member, a message by its `Message-ID`
    /// in any mailbox or a draft by its id (PERSO-315); absent when it has
    /// none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts", ts(optional))]
    pub note: Option<crate::note::NoteState>,
}

/// The whole `message.thread` answer: one conversation, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ThreadListing {
    /// The account the conversation was read from.
    pub account: String,
    /// The `thread_id` ingest assigned, which is the `Message-ID` of the root
    /// the `In-Reply-To` / `References` chain resolved to, and the addressed
    /// message's own `Message-ID` when ingest assigned it none.
    #[serde(default)]
    pub thread_id: String,
    /// The `Subject:` of the message the conversation was opened from, `""`
    /// when it carried none: the overlay's title renders its own placeholder,
    /// and the wire does not invent one.
    #[serde(default)]
    pub subject: String,
    /// The conversation, oldest first (`date_sort ASC, id ASC`), one row per
    /// `Message-ID`, and always including the addressed message.
    ///
    /// A message with no relatives is therefore a one-row answer rather than
    /// an empty one: "this message is its own conversation" is a fact the
    /// client renders its own sentence for, and an empty list would make it
    /// indistinguishable from a thread whose rows were all evicted.
    #[serde(default)]
    pub messages: Vec<ThreadMessage>,
}

/// One hit of the `message.search_server` operation, as the `message.server_hit`
/// event carries it (P5-U10c, `LST-08`).
///
/// It is a server envelope rather than a store row: the message may never have
/// been ingested, so there is no `messages.id` for it and no selector that
/// would name it for the CLI. What the overlay renders today is exactly this
/// set, plus the two body renditions it previews and hands to a browser.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ServerSearchHit {
    /// The account the search ran against.
    pub account: String,
    /// The sidebar label of the mailbox the hit came from, which is the
    /// overlay's `source_label` column.
    #[serde(default)]
    pub mailbox: String,
    /// The `Message-ID:` header, `null` for a server that returned none. It is
    /// the dedup key and the address `message.fetch` takes, so a hit without
    /// one can be read and not fetched.
    #[serde(default)]
    pub message_id: Option<String>,
    /// The row this hit resolved to in the account's local store, `null` for a
    /// server-only hit.
    ///
    /// The resolution is the daemon's, by `Message-ID`, and it is what makes
    /// the local pass and the server leg one list: a hit the local pass
    /// already showed arrives with the same `row_id` and is dropped.
    #[serde(default)]
    pub row_id: Option<i64>,
    /// The selector of `row_id`'s row, the one a listing row carries for it
    /// (PERSO-244), `null` for a server-only hit.
    #[serde(default)]
    pub selector: Option<String>,
    /// The `From:` header.
    #[serde(default)]
    pub from: String,
    /// The `To:` header.
    #[serde(default)]
    pub to: String,
    /// The `Cc:` header, `null` when absent.
    #[serde(default)]
    pub cc: Option<String>,
    /// The `Reply-To:` header, `null` when absent.
    #[serde(default)]
    pub reply_to: Option<String>,
    /// The `Bcc:` header, `null` when absent.
    #[serde(default)]
    pub bcc: Option<String>,
    /// The `Subject:` header.
    #[serde(default)]
    pub subject: String,
    /// The `Date:` header verbatim, which the overlay renders and sorts by
    /// after the daemon has derived `date_sort` from it.
    #[serde(default)]
    pub date_display: String,
    /// The UTC sort key, derived the same way a listing row's is.
    #[serde(default)]
    pub date_sort: String,
    /// The flags the server reported.
    #[serde(default)]
    pub flags: MessageFlags,
    /// Whether the message has attachments.
    #[serde(default)]
    pub has_attachments: bool,
    /// Whether it carries an iMIP payload.
    #[serde(default)]
    pub is_invite: bool,
    /// The flattened text the preview pane shows, `""` when the server sent
    /// none.
    #[serde(default)]
    pub body_text: String,
    /// The sender's markup, `null` when there is none. The overlay's `b` key
    /// renders it for a browser, and for a server-only hit this is the only
    /// copy of it anywhere.
    #[serde(default)]
    pub html_body: Option<String>,
}

/// The payload of one `message.server_hit` event: the hit, the search it
/// belongs to, and its number in that search's stream (PERSO-273), which
/// [`ServerSearchSettled::hit_order`] orders the hits by.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ServerSearchHitEvent {
    /// The `message.search_server` operation the hit belongs to: a fast
    /// retype leaves two searches in flight.
    pub operation_id: String,
    /// The hit's place in its search's stream, from 0.
    #[serde(default)]
    pub seq: u64,
    /// The hit.
    pub hit: ServerSearchHit,
}

/// Whether un-synced mail can be missing from a server search's hits, the
/// `coverage` of [`ServerSearchSettled`] and of `mp mail search --json` (PERSO-122,
/// PERSO-131, PERSO-214).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum SearchCoverage {
    /// The server answered every term.
    #[default]
    Server,
    /// The local store answered at least one term, which `local_terms` names,
    /// or a whole mailbox, which `local_mailboxes` names, so a message the
    /// account has not synced cannot be among the hits.
    Local,
}

/// The order a search's hits come back in: the `order` param of
/// `message.search` and `message.search_server`, and `mp mail search --sort`
/// (PERSO-273).
///
/// Absent means [`SearchOrder::Newest`], so a client that sends nothing lists
/// the newest mail first, as every mailbox listing does. `relevance` is the
/// local index's bm25 rank, newest first among equals; a mail server gives no
/// score, so a server search asked for it answers newest first and its settle
/// says so in [`ServerSearchSettled::order`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum SearchOrder {
    /// The newest `Date` first.
    #[default]
    Newest,
    /// The oldest `Date` first.
    Oldest,
    /// The best match first (bm25 on the local index), the newest first among
    /// equal matches.
    Relevance,
}

impl SearchOrder {
    /// Every order, in the order a picker lists them.
    pub const ALL: [SearchOrder; 3] = [
        SearchOrder::Newest,
        SearchOrder::Oldest,
        SearchOrder::Relevance,
    ];

    /// The wire spelling, `newest`, `oldest` or `relevance`.
    pub fn as_str(self) -> &'static str {
        match self {
            SearchOrder::Newest => "newest",
            SearchOrder::Oldest => "oldest",
            SearchOrder::Relevance => "relevance",
        }
    }

    /// What a listing says its hits are in: `newest first`, `oldest first`
    /// or `best match first`.
    pub fn describe(self) -> &'static str {
        match self {
            SearchOrder::Newest => "newest first",
            SearchOrder::Oldest => "oldest first",
            SearchOrder::Relevance => "best match first",
        }
    }

    /// The order a server search applies: a mail server gives no score, so
    /// `relevance` is answered newest first.
    pub fn on_server(self) -> SearchOrder {
        match self {
            SearchOrder::Relevance => SearchOrder::Newest,
            order => order,
        }
    }

    /// Two dates in this order, `None` (a date that did not parse) last
    /// either way; `relevance` compares them newest first, the tie-break
    /// under a rank.
    pub fn by_date<T: Ord>(self, a: Option<T>, b: Option<T>) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (a, b) {
            (Some(a), Some(b)) => match self {
                SearchOrder::Oldest => a.cmp(&b),
                SearchOrder::Newest | SearchOrder::Relevance => b.cmp(&a),
            },
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    }

    /// Two wire `date_sort` keys in this order, [`Self::by_date`] with an
    /// empty key (a `Date:` that did not parse) as the unknown date: the
    /// comparator the daemon's `hit_order` sorts a server search's hits by.
    pub fn by_date_sort(self, a: &str, b: &str) -> std::cmp::Ordering {
        self.by_date((!a.is_empty()).then_some(a), (!b.is_empty()).then_some(b))
    }

    /// The date order a server search's hits merge into the local pass's in,
    /// `self` being the order the server answers (`on_server`) and `local`
    /// the one the local pass echoed, `None` when it listed no hit.
    ///
    /// Two runs in the same date order are one list in it; under relevance,
    /// or when the two passes echoed different orders, there is no common
    /// order to merge in, so `None`, and the server's hits follow the local
    /// pass's.
    pub fn date_merge(self, local: Option<SearchOrder>) -> Option<SearchOrder> {
        (self != SearchOrder::Relevance && local.is_none_or(|local| local == self)).then_some(self)
    }

    /// Where a hit dated `date_sort` goes in `run`, a list already in this
    /// date order: after every hit dated before it or the same, so a tie
    /// keeps the local hit first and the stream's order among the server's,
    /// which is where the merge of [`ServerSearchSettled::arrange_after`]
    /// puts it once the search settles.
    pub fn date_position<T>(
        self,
        run: &[T],
        date_sort: &str,
        date_of: impl Fn(&T) -> &str,
    ) -> usize {
        run.partition_point(|hit| {
            self.by_date_sort(date_of(hit), date_sort) != std::cmp::Ordering::Greater
        })
    }
}

impl std::fmt::Display for SearchOrder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SearchOrder {
    type Err = String;

    fn from_str(s: &str) -> Result<SearchOrder, String> {
        SearchOrder::ALL
            .into_iter()
            .find(|order| order.as_str() == s)
            .ok_or_else(|| format!("order is one of newest, oldest, relevance, not {s:?}"))
    }
}

/// One mailbox a server search could not search, which does not fail it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UnreachableMailbox {
    /// The sidebar label of the mailbox.
    pub mailbox: String,
    /// What the server answered, as one sentence.
    #[serde(default)]
    pub error: String,
}

/// One mailbox whose server search the local store answered instead
/// (PERSO-214): the server refused the search for a reason the store can
/// stand in for, today a `NO [BADCHARSET]` to a non-ASCII value, so the hits
/// listed under it are the synced mail that matches.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct LocalMailbox {
    /// The sidebar label of the mailbox.
    pub mailbox: String,
    /// Why the server did not answer, as one sentence.
    #[serde(default)]
    pub reason: String,
}

/// The most results a Microsoft Graph `$search` on messages answers across
/// all its pages: "A `$search` request returns up to 1,000 results" (Microsoft
/// Learn, "Use the $search query parameter"). A `$filter` pages on past it.
/// [`ServerSearchSettled::capped`] says a search ran into it.
pub const GRAPH_SEARCH_CAP: usize = 1000;

/// What a `message.search_server` settles with (P5-U10c, `LST-08`).
///
/// The hits are not here: each streamed as a `message.server_hit` event while
/// the search ran, numbered by its `seq`, and `hit_order` lists those numbers
/// in the order the search was asked for (PERSO-273), which
/// [`ServerSearchSettled::arrange`] applies. What settles beside it is the
/// count, the hits dropped because the
/// local pass was already showing them, the mailboxes that refused, the
/// coverage (PERSO-131): on a plain IMAP server `has:attachment` has no search
/// key, so the daemon keeps only the hits the local store marks as carrying an
/// attachment, and an un-synced message cannot be among them; the two fields
/// mean what `mp mail search --json`'s do (PERSO-122). A mailbox whose server
/// cannot run the search for its charset is searched in the store instead,
/// and `local_mailboxes` names it and why (PERSO-214). Last, whether the
/// limit cut the answer and whether Graph's cap did (PERSO-175).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ServerSearchSettled {
    /// The account the search ran against.
    pub account: String,
    /// The query as the caller sent it.
    #[serde(default)]
    pub query: String,
    /// The hits published, one `message.server_hit` each.
    #[serde(default)]
    pub hits: u64,
    /// The hits dropped because `exclude_message_ids` named them.
    #[serde(default)]
    pub deduplicated: u64,
    /// The mailboxes the server refused, in search order.
    #[serde(default)]
    pub unreachable: Vec<UnreachableMailbox>,
    /// `local` when the store answered a term or a mailbox, `server`
    /// otherwise. Absent from a daemon that predates PERSO-131, which reads as
    /// `server`.
    #[serde(default)]
    pub coverage: SearchCoverage,
    /// The terms the store answered, in the grammar's own spelling
    /// (`has:attachment`), and `[]` when the server answered every term.
    #[serde(default)]
    pub local_terms: Vec<String>,
    /// The mailboxes the store searched in the server's stead, in search
    /// order, each with why (PERSO-214); `[]` when the server ran the search
    /// in every mailbox, and from a daemon that predates the field.
    #[serde(default)]
    pub local_mailboxes: Vec<LocalMailbox>,
    /// More matched than the hits hold: a mailbox matched more than the
    /// limit, or the merge of every mailbox's newest hits cut some
    /// (PERSO-175). Absent from an older daemon, which reads as `false`.
    #[serde(default)]
    pub truncated: bool,
    /// Microsoft Graph's [`GRAPH_SEARCH_CAP`] stopped a mailbox's search short
    /// of the limit, which no larger limit gets past: only a narrower query
    /// reaches the rest.
    #[serde(default)]
    pub capped: bool,
    /// The order `hit_order` lists the hits in: the one asked for, except
    /// that `relevance` is answered `newest` (a mail server gives no score).
    #[serde(default)]
    pub order: SearchOrder,
    /// The `seq` of every streamed hit, in `order` (PERSO-273): the hits
    /// stream mailbox by mailbox as each one's survivors download, and this
    /// is the one list every client shows. Empty from a daemon that
    /// predates it.
    #[serde(default)]
    pub hit_order: Vec<u64>,
}

impl ServerSearchSettled {
    /// The streamed hits, each with the `seq` its event carried, in
    /// [`Self::hit_order`]; a hit the order does not name (an older daemon's)
    /// follows in the order it was handed in.
    pub fn arrange<T>(&self, hits: impl IntoIterator<Item = (u64, T)>) -> Vec<T> {
        let rank: std::collections::HashMap<u64, usize> = self
            .hit_order
            .iter()
            .enumerate()
            .map(|(at, seq)| (*seq, at))
            .collect();
        let mut keyed: Vec<(usize, T)> = hits
            .into_iter()
            .map(|(seq, hit)| (rank.get(&seq).copied().unwrap_or(usize::MAX), hit))
            .collect();
        // Stable, so the unnamed keep their arrival order.
        keyed.sort_by_key(|(at, _)| *at);
        keyed.into_iter().map(|(_, hit)| hit).collect()
    }

    /// The one list a settled search shows: the local pass's hits, in the
    /// order the store listed them, and the streamed server hits, each with
    /// its `seq`, [`Self::arrange`]d (PERSO-273).
    ///
    /// Under `newest` and `oldest`, when the local pass echoed the same order
    /// as [`Self::order`] (or listed nothing), the two runs are one list in
    /// that order: a stable merge on `date_sort` with
    /// [`SearchOrder::by_date_sort`], the daemon's own comparator, an
    /// unknown date last and a tie to the local hit. A server-only hit is
    /// usually today's mail the account has not synced, so appending it would
    /// put the newest hit under up to fifty older local ones. Under relevance,
    /// or two different echoes, the server's hits follow the local pass's.
    ///
    /// A settle from a daemon that predates PERSO-273 reads `newest` here,
    /// but that daemon's local pass echoes no order, which reads as
    /// relevance, so nothing merges.
    pub fn arrange_after<T>(
        &self,
        local_order: Option<SearchOrder>,
        local: Vec<T>,
        server: impl IntoIterator<Item = (u64, T)>,
        date_of: impl Fn(&T) -> &str,
    ) -> Vec<T> {
        let server = self.arrange(server);
        let Some(order) = self.order.date_merge(local_order) else {
            return local.into_iter().chain(server).collect();
        };
        let mut merged = Vec::with_capacity(local.len() + server.len());
        let mut local = local.into_iter().peekable();
        let mut server = server.into_iter().peekable();
        loop {
            let from_local = match (local.peek(), server.peek()) {
                (Some(l), Some(s)) => {
                    order.by_date_sort(date_of(l), date_of(s)) != std::cmp::Ordering::Greater
                }
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            merged.extend(if from_local {
                local.next()
            } else {
                server.next()
            });
        }
        merged
    }

    /// The caveat a client appends to its hit count, or `None` when the
    /// server answered every term in every mailbox: the words `mp mail search`
    /// prints in its result header. It names the terms the store answered
    /// (`local store only: has:attachment`), then why it searched a mailbox
    /// in the server's stead, each reason once (`local store only: the server
    /// cannot search for non-ASCII text, only in US-ASCII (BADCHARSET)`,
    /// PERSO-214).
    pub fn local_store_note(&self) -> Option<String> {
        if self.coverage != SearchCoverage::Local {
            return None;
        }
        let mut answered: Vec<&str> = self.local_terms.iter().map(String::as_str).collect();
        for local in &self.local_mailboxes {
            if !answered.contains(&local.reason.as_str()) {
                answered.push(&local.reason);
            }
        }
        (!answered.is_empty()).then(|| format!("local store only: {}", answered.join(", ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A settle that names a locally answered term round-trips and carries
    /// the CLI's caveat; one from a daemon that predates the two fields reads
    /// as a search the server answered whole (PERSO-131).
    #[test]
    fn a_server_search_settle_carries_its_coverage() {
        let settled = ServerSearchSettled {
            account: "tum".to_string(),
            query: "has:attachment".to_string(),
            hits: 3,
            deduplicated: 1,
            unreachable: vec![UnreachableMailbox {
                mailbox: "Archive".to_string(),
                error: "timeout".to_string(),
            }],
            coverage: SearchCoverage::Local,
            local_terms: vec!["has:attachment".to_string()],
            local_mailboxes: Vec::new(),
            truncated: true,
            capped: false,
            order: SearchOrder::Oldest,
            hit_order: vec![2, 0, 1],
        };
        let encoded = serde_json::to_value(&settled).expect("it serialises");
        assert_eq!(encoded["order"], json!("oldest"));
        assert_eq!(encoded["hit_order"], json!([2, 0, 1]));
        assert_eq!(encoded["truncated"], json!(true));
        assert_eq!(encoded["capped"], json!(false));
        assert_eq!(encoded["coverage"], json!("local"));
        assert_eq!(encoded["local_terms"], json!(["has:attachment"]));
        assert_eq!(
            encoded["unreachable"],
            json!([{"mailbox": "Archive", "error": "timeout"}])
        );
        let decoded: ServerSearchSettled = serde_json::from_value(encoded).expect("it decodes");
        assert_eq!(decoded, settled);
        assert_eq!(
            settled.local_store_note().as_deref(),
            Some("local store only: has:attachment")
        );

        let older: ServerSearchSettled = serde_json::from_value(json!({
            "account": "work", "query": "handover", "hits": 2,
            "deduplicated": 0, "unreachable": [],
        }))
        .expect("a settle without the two fields decodes");
        assert_eq!(older.coverage, SearchCoverage::Server);
        assert!(older.local_terms.is_empty());
        assert!(older.local_mailboxes.is_empty());
        assert!(!older.truncated && !older.capped);
        assert_eq!(older.local_store_note(), None);
        assert_eq!(older.order, SearchOrder::Newest);
        assert!(older.hit_order.is_empty());
    }

    /// A mailbox the store searched in the server's stead travels with why,
    /// and the caveat names the reason once however many mailboxes share it,
    /// after any term the store answered (PERSO-214).
    #[test]
    fn a_mailbox_the_store_answered_is_named_with_why() {
        let badcharset =
            "the server cannot search for non-ASCII text, only in US-ASCII (BADCHARSET)";
        let local = |mailbox: &str| LocalMailbox {
            mailbox: mailbox.to_string(),
            reason: badcharset.to_string(),
        };
        let mut settled = ServerSearchSettled {
            account: "tum".to_string(),
            query: "from:Förster".to_string(),
            coverage: SearchCoverage::Local,
            local_mailboxes: vec![local("Inbox"), local("Sent")],
            ..Default::default()
        };
        let encoded = serde_json::to_value(&settled).expect("it serialises");
        assert_eq!(
            encoded["local_mailboxes"],
            json!([
                {"mailbox": "Inbox", "reason": badcharset},
                {"mailbox": "Sent", "reason": badcharset},
            ])
        );
        assert_eq!(
            serde_json::from_value::<ServerSearchSettled>(encoded).expect("it decodes"),
            settled
        );
        assert_eq!(
            settled.local_store_note(),
            Some(format!("local store only: {badcharset}"))
        );

        settled.local_terms = vec!["has:attachment".to_string()];
        assert_eq!(
            settled.local_store_note(),
            Some(format!("local store only: has:attachment, {badcharset}"))
        );
    }

    /// The three orders travel lowercase, absent reads as newest, and an
    /// unknown spelling is refused with the three it could have been
    /// (PERSO-273).
    #[test]
    fn a_search_order_travels_lowercase_and_defaults_to_newest() {
        for order in SearchOrder::ALL {
            assert_eq!(serde_json::to_value(order).unwrap(), json!(order.as_str()));
            assert_eq!(order.as_str().parse::<SearchOrder>(), Ok(order));
        }
        assert_eq!(SearchOrder::default(), SearchOrder::Newest);
        let refused = "date".parse::<SearchOrder>().unwrap_err();
        assert!(refused.contains("newest, oldest, relevance"), "{refused}");
        assert_eq!(SearchOrder::Relevance.on_server(), SearchOrder::Newest);
        assert_eq!(SearchOrder::Oldest.on_server(), SearchOrder::Oldest);
    }

    /// A date that did not parse sorts last whichever way the dates run.
    #[test]
    fn an_unknown_date_sorts_last_in_either_order() {
        let dates = [Some(2), None, Some(1), Some(3)];
        let sorted = |order: SearchOrder| {
            let mut d = dates.to_vec();
            d.sort_by(|a, b| order.by_date(*a, *b));
            d
        };
        assert_eq!(
            sorted(SearchOrder::Newest),
            [Some(3), Some(2), Some(1), None]
        );
        assert_eq!(
            sorted(SearchOrder::Oldest),
            [Some(1), Some(2), Some(3), None]
        );
    }

    /// `arrange` lays the streamed hits out in the settle's order, and a hit
    /// it does not name keeps its arrival place after the named ones.
    #[test]
    fn a_settle_arranges_the_streamed_hits() {
        let settled = ServerSearchSettled {
            hit_order: vec![2, 0, 1],
            ..Default::default()
        };
        let streamed = [(0, "a"), (7, "stray"), (1, "b"), (2, "c")];
        assert_eq!(settled.arrange(streamed), ["c", "a", "b", "stray"]);
        let older = ServerSearchSettled::default();
        assert_eq!(older.arrange([(1, "x"), (0, "y")]), ["x", "y"]);
    }

    /// A hit of the merge cases below: its name and its wire `date_sort`.
    type Dated = (&'static str, &'static str);

    fn names(hits: Vec<Dated>) -> Vec<&'static str> {
        hits.into_iter().map(|(name, _)| name).collect()
    }

    fn date_of(hit: &Dated) -> &str {
        hit.1
    }

    /// Under newest first, a server-only hit dated today lands above the
    /// older local hits rather than under them, a tie goes to the local hit,
    /// and an undated hit of either run sinks to the bottom. The server's run
    /// is taken in `hit_order`, not in the order it streamed.
    #[test]
    fn newest_first_merges_the_server_hits_into_the_local_ones_by_date() {
        let settled = ServerSearchSettled {
            order: SearchOrder::Newest,
            hit_order: vec![1, 0, 2],
            ..Default::default()
        };
        let local = vec![
            ("local-may", "2026-05-01T09:00:00"),
            ("local-march", "2026-03-01T09:00:00"),
            ("local-undated", ""),
        ];
        let server = [
            (0, ("server-march", "2026-03-01T09:00:00")),
            (1, ("server-today", "2026-07-02T08:00:00")),
            (2, ("server-undated", "")),
        ];
        assert_eq!(
            names(settled.arrange_after(Some(SearchOrder::Newest), local, server, date_of)),
            [
                "server-today",
                "local-may",
                "local-march",
                "server-march",
                "local-undated",
                "server-undated"
            ]
        );
    }

    /// Oldest first merges the same way, the other way round.
    #[test]
    fn oldest_first_merges_the_server_hits_into_the_local_ones_by_date() {
        let settled = ServerSearchSettled {
            order: SearchOrder::Oldest,
            hit_order: vec![0, 1],
            ..Default::default()
        };
        let local = vec![
            ("local-march", "2026-03-01T09:00:00"),
            ("local-may", "2026-05-01T09:00:00"),
        ];
        let server = [
            (0, ("server-january", "2026-01-01T09:00:00")),
            (1, ("server-today", "2026-07-02T08:00:00")),
        ];
        assert_eq!(
            names(settled.arrange_after(Some(SearchOrder::Oldest), local, server, date_of)),
            ["server-january", "local-march", "local-may", "server-today"]
        );
    }

    /// With no local hit there is nothing to merge into: the server's run in
    /// `hit_order`.
    #[test]
    fn a_server_run_alone_keeps_its_hit_order() {
        let settled = ServerSearchSettled {
            order: SearchOrder::Newest,
            hit_order: vec![1, 0],
            ..Default::default()
        };
        let server = [
            (0, ("older", "2026-03-01T09:00:00")),
            (1, ("newer", "2026-05-01T09:00:00")),
        ];
        assert_eq!(
            names(settled.arrange_after(None, Vec::new(), server, date_of)),
            ["newer", "older"]
        );
    }

    /// Best match first has no date to merge on, and neither have two passes
    /// that echoed different orders (an older daemon's local pass reads as
    /// relevance): the server's hits follow the local pass's.
    #[test]
    fn relevance_or_two_different_orders_keep_the_local_pass_first() {
        let settled = ServerSearchSettled {
            order: SearchOrder::Newest,
            hit_order: vec![0],
            ..Default::default()
        };
        let local = || vec![("local-march", "2026-03-01T09:00:00")];
        let server = || [(0, ("server-today", "2026-07-02T08:00:00"))];
        for echoed in [SearchOrder::Relevance, SearchOrder::Oldest] {
            assert_eq!(
                names(settled.arrange_after(Some(echoed), local(), server(), date_of)),
                ["local-march", "server-today"],
                "local pass echoed {echoed}"
            );
        }
        assert_eq!(SearchOrder::Relevance.date_merge(None), None);
        assert_eq!(
            SearchOrder::Newest.date_merge(Some(SearchOrder::Relevance)),
            None
        );
        assert_eq!(
            SearchOrder::Oldest.date_merge(Some(SearchOrder::Oldest)),
            Some(SearchOrder::Oldest)
        );
    }

    /// A hit streamed in lands where the settle's merge will put it: after
    /// every hit dated before it or the same, an undated one at the bottom.
    #[test]
    fn a_streamed_hit_takes_its_date_position() {
        let run: Vec<Dated> = vec![
            ("may", "2026-05-01T09:00:00"),
            ("march", "2026-03-01T09:00:00"),
            ("undated", ""),
        ];
        let newest = SearchOrder::Newest;
        assert_eq!(
            newest.date_position(&run, "2026-07-02T08:00:00", date_of),
            0
        );
        assert_eq!(
            newest.date_position(&run, "2026-03-01T09:00:00", date_of),
            2
        );
        assert_eq!(
            newest.date_position(&run, "2026-04-01T09:00:00", date_of),
            1
        );
        assert_eq!(newest.date_position(&run, "", date_of), 3);
        let oldest: Vec<Dated> = run.iter().rev().skip(1).copied().collect();
        assert_eq!(
            SearchOrder::Oldest.date_position(&oldest, "2026-04-01T09:00:00", date_of),
            1
        );
        assert_eq!(newest.date_position(&[], "2026-04-01T09:00:00", date_of), 0);
    }

    /// The committed fixture decodes into the typed row, `selector` included.
    #[test]
    fn the_committed_listing_fixture_decodes_whole() {
        let raw = include_str!("../fixtures/message.list.response.json");
        let response: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let listing: MessageListing =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");

        assert_eq!(listing.account, "work");
        assert_eq!(listing.mailbox, "inbox");
        assert_eq!(listing.messages.len(), 2);

        let first = &listing.messages[0];
        assert_eq!(first.id, 3141);
        assert_eq!(first.uid, 1846);
        assert_eq!(first.message_id, "<Bericht@example.com>");
        assert_eq!(first.cc.as_deref(), Some("team@example.com"));
        assert_eq!(first.reply_to, None);
        assert!(first.flags.seen && first.flags.answered);
        assert!(!first.flags.flagged);
        assert_eq!(
            first.selector, "mp://work/inbox/Bericht@example.com",
            "every row carries the daemon's own spelling of its selector"
        );
    }

    /// The committed `message.list_window` fixtures decode into their typed
    /// shapes and serialise back to the same JSON, and a window row carries
    /// the listing row's fields, its `key` completing `selector_prefix` into
    /// the listing row's selector.
    #[test]
    fn list_row_fixtures_decode_whole_and_join_into_the_listing_selector() {
        let raw = include_str!("../fixtures/message.list_window.request.json");
        let request: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let params: MessageListWindowParams =
            serde_json::from_value(request["params"].clone()).expect("the params decode");
        assert_eq!(params.view, WindowView::Messages);
        assert_eq!(
            params.anchor,
            WindowAnchor::Id {
                id: 3140,
                ord: None
            }
        );
        assert_eq!((params.before, params.after), (1, 1));
        assert_eq!(serde_json::to_value(&params).unwrap(), request["params"]);

        let raw = include_str!("../fixtures/message.list_window.response.json");
        let response: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let window: MessageListWindow =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");
        assert_eq!(serde_json::to_value(&window).unwrap(), response["result"]);
        assert_eq!(window.rows.len(), 2);
        assert_eq!(window.anchor_index, 1);
        assert_eq!(
            window.rows[1].id, 3140,
            "the anchor's row is at anchor_index"
        );
        assert!(
            window.rows[0].ord > window.rows[1].ord,
            "rows run down the order"
        );

        let listing: MessageListing = serde_json::from_str::<serde_json::Value>(include_str!(
            "../fixtures/message.list.response.json"
        ))
        .map(|response| serde_json::from_value(response["result"].clone()).unwrap())
        .unwrap();
        for (lean, full) in window.rows.iter().zip(&listing.messages) {
            assert_eq!(
                format!("{}{}", window.selector_prefix, lean.key),
                full.selector
            );
            assert_eq!(
                (
                    lean.id,
                    utc_spelling(lean.ord[0]),
                    &lean.subject,
                    MessageFlags::from(lean.flags),
                    lean.has_attachments,
                    lean.is_invite,
                    &lean.to,
                ),
                (
                    full.id,
                    full.date_sort.clone(),
                    &full.subject,
                    full.flags,
                    full.has_attachments,
                    full.is_invite,
                    &full.to,
                )
            );
        }
    }

    /// A filtered `message.list_window` carries its `filter` in the request
    /// and `filtered_total` in the answer, both round-tripping; an unfiltered
    /// one spells neither, so its bytes are an older build's.
    #[test]
    fn window_filter_fixtures_round_trip_and_stay_absent_without_a_filter() {
        let request: serde_json::Value = serde_json::from_str(include_str!(
            "../fixtures/message.list_window.filtered.request.json"
        ))
        .unwrap();
        let params: MessageListWindowParams =
            serde_json::from_value(request["params"].clone()).expect("the params decode");
        assert_eq!(
            params.filter,
            Some(ListFilter {
                text: "bericht".into(),
                flagged: false,
                noted: true,
            })
        );
        assert_eq!(serde_json::to_value(&params).unwrap(), request["params"]);

        let response: serde_json::Value = serde_json::from_str(include_str!(
            "../fixtures/message.list_window.filtered.response.json"
        ))
        .unwrap();
        let window: MessageListWindow =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");
        assert_eq!(window.filtered_total, Some(2));
        assert_eq!(serde_json::to_value(&window).unwrap(), response["result"]);

        let plain: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/message.list_window.request.json"))
                .unwrap();
        let params: MessageListWindowParams =
            serde_json::from_value(plain["params"].clone()).unwrap();
        assert_eq!(params.filter, None);
        let plain: serde_json::Value = serde_json::from_str(include_str!(
            "../fixtures/message.list_window.response.json"
        ))
        .unwrap();
        let window: MessageListWindow = serde_json::from_value(plain["result"].clone()).unwrap();
        assert_eq!(window.filtered_total, None);
        assert!(serde_json::to_value(&window).unwrap()["filtered_total"].is_null());

        // An empty filter spells nothing but the object.
        assert_eq!(
            serde_json::to_value(ListFilter::default()).unwrap(),
            serde_json::json!({})
        );
    }

    /// The committed `message.window_ids` fixtures decode into their typed
    /// shapes and serialise back to the same JSON.
    #[test]
    fn window_filter_ids_fixtures_round_trip() {
        let request: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/message.window_ids.request.json"))
                .unwrap();
        assert_eq!(request["method"], METHOD_MESSAGE_WINDOW_IDS);
        let params: MessageWindowIdsParams =
            serde_json::from_value(request["params"].clone()).expect("the params decode");
        assert_eq!(
            params.filter,
            Some(ListFilter {
                text: "bericht".into(),
                flagged: true,
                noted: false,
            })
        );
        assert_eq!(serde_json::to_value(&params).unwrap(), request["params"]);

        let response: serde_json::Value =
            serde_json::from_str(include_str!("../fixtures/message.window_ids.response.json"))
                .unwrap();
        let ids: MessageWindowIds =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");
        assert_eq!(ids.ids, vec![3141, 3140, 2718]);
        assert_eq!(ids.total, 50_000);
        assert_eq!(serde_json::to_value(&ids).unwrap(), response["result"]);
    }

    /// The committed `list.patch` notification decodes into a [`ListPatch`]
    /// and serialises back to the same JSON, and its `update` row is the
    /// window fixture's row of the same id with the star set: one row type
    /// for a window and a patch.
    #[test]
    fn list_patch_fixture_decodes_whole_and_carries_a_window_row() {
        let raw = include_str!("../fixtures/notification.list_patch.json");
        let frame: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        assert_eq!(frame["params"]["kind"], crate::events::KIND_LIST_PATCH);
        let patch: ListPatch = serde_json::from_value(frame["params"]["payload"].clone())
            .expect("the payload decodes");
        assert_eq!(
            serde_json::to_value(&patch).unwrap(),
            frame["params"]["payload"]
        );

        let window: MessageListWindow = serde_json::from_value(
            serde_json::from_str::<serde_json::Value>(include_str!(
                "../fixtures/message.list_window.response.json"
            ))
            .unwrap()["result"]
                .clone(),
        )
        .unwrap();
        let [ListPatchOp::Update { row }] = patch.ops.as_slice() else {
            panic!("one update, got {:?}", patch.ops);
        };
        let mut held = window.rows.iter().find(|r| r.id == row.id).unwrap().clone();
        held.flags.flagged = true;
        assert_eq!(*row, held);
        assert_eq!(patch.total, window.total);
    }

    /// The `conversation.patch` fixture decodes whole and re-encodes to the
    /// same bytes, and its `set` is a `message.conversations` row of the same
    /// conversation after a read, with the `ord` it is placed by.
    #[test]
    fn conversation_patch_fixture_decodes_whole_and_carries_a_conversation_row() {
        let raw = include_str!("../fixtures/notification.conversation_patch.json");
        let frame: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        assert_eq!(
            frame["params"]["kind"],
            crate::events::KIND_CONVERSATION_PATCH
        );
        let patch: ConversationPatch = serde_json::from_value(frame["params"]["payload"].clone())
            .expect("the payload decodes");
        assert_eq!(
            serde_json::to_value(&patch).unwrap(),
            frame["params"]["payload"]
        );

        let listed: ConversationRowsChunk = serde_json::from_value(
            serde_json::from_str::<serde_json::Value>(include_str!(
                "../fixtures/notification.message_conversations.json"
            ))
            .unwrap()["params"]
                .clone(),
        )
        .unwrap();
        let [ConversationPatchOp::Set { thread_id, rows }, ConversationPatchOp::Remove { thread_id: removed }] =
            patch.ops.as_slice()
        else {
            panic!("a set then a remove, got {:?}", patch.ops);
        };
        let [row] = rows.as_slice() else {
            panic!("one row, got {rows:?}");
        };
        assert_eq!(row.thread_id, *thread_id);
        let mut held = listed
            .rows
            .iter()
            .find(|r| r.thread_id == *thread_id)
            .unwrap()
            .clone();
        held.latest.flags.seen = true;
        held.unread = 0;
        held.ord = Some([1_782_889_200, held.latest.id]);
        assert_eq!(*row, held);
        assert!(listed.rows.iter().any(|r| r.thread_id == *removed));
    }

    /// A `conversation.patch` op this build does not know decodes as
    /// `Unknown`, and a `reset` carries nothing but its tag.
    #[test]
    fn conversation_patch_ops_round_trip() {
        let value = serde_json::to_value(vec![ConversationPatchOp::Reset]).unwrap();
        assert_eq!(value, serde_json::json!([{"op": "reset"}]));
        let later: ConversationPatchOp =
            serde_json::from_value(serde_json::json!({"op": "split", "thread_id": "<a@x>"}))
                .unwrap();
        assert_eq!(later, ConversationPatchOp::Unknown);
    }

    /// Each op spells its tag in `op`, a `remove` names the row by `id` and
    /// the place it had by `ord`, and a `reset` carries nothing else.
    #[test]
    fn list_patch_ops_round_trip() {
        let ops = vec![
            ListPatchOp::Remove {
                id: 9,
                ord: [1_700_000_000, 9],
            },
            ListPatchOp::Reset,
        ];
        let value = serde_json::to_value(&ops).unwrap();
        assert_eq!(
            value,
            serde_json::json!([
                {"op": "remove", "id": 9, "ord": [1_700_000_000, 9]},
                {"op": "reset"},
            ])
        );
        assert_eq!(
            serde_json::from_value::<Vec<ListPatchOp>>(value).unwrap(),
            ops
        );
    }

    /// An op a client does not know (a later daemon's) does not make it
    /// refuse the whole patch: it decodes as [`ListPatchOp::Unknown`], which
    /// a client applies as a `reset`, and the ops around it as they are.
    #[test]
    fn list_patch_with_an_op_it_does_not_know_still_decodes() {
        let patch: ListPatch = serde_json::from_value(json!({
            "account": "work",
            "mailbox": "inbox",
            "total": 3,
            "ops": [
                {"op": "remove", "id": 9, "ord": [1_700_000_000, 9]},
                {"op": "move", "id": 3, "to": "archive", "ord": [1, 3]},
                {"op": "reset"},
            ],
        }))
        .expect("a patch with an unknown op decodes");
        assert_eq!(
            patch.ops,
            vec![
                ListPatchOp::Remove {
                    id: 9,
                    ord: [1_700_000_000, 9],
                },
                ListPatchOp::Unknown,
                ListPatchOp::Reset,
            ]
        );
    }

    /// `total` is part of every patch: one without it is not a patch, rather
    /// than a mailbox of 0 messages.
    #[test]
    fn list_patch_without_total_does_not_decode() {
        let missing = serde_json::from_value::<ListPatch>(json!({
            "account": "work",
            "mailbox": "inbox",
            "ops": [{"op": "reset"}],
        }));
        assert!(missing.is_err(), "{missing:?}");
    }

    /// `ord[0]` spelled as `message.list` spells `date_sort`: the UTC
    /// civil time of a unix second, `YYYY-MM-DDTHH:MM:SS`.
    fn utc_spelling(secs: i64) -> String {
        let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
        // Days since 1970-01-01 to a proleptic Gregorian date.
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        let year = yoe + era * 400 + i64::from(month <= 2);
        format!(
            "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}",
            rem / 3600,
            rem % 3600 / 60,
            rem % 60
        )
    }

    /// A row round-trips through JSON, its `ord` as a two-member array, and
    /// every member that is `false` or absent is left out rather than sent:
    /// an unset flag, `has_attachments`, `is_invite` and an absent note. No
    /// `date_sort` is sent at all.
    #[test]
    fn list_row_round_trips() {
        let row = ListRow {
            date_display: "Mon, 30 Jun 2025 23:59:60 +0000".into(),
            flags: ListFlags {
                seen: true,
                ..ListFlags::default()
            },
            from: "a@example.com".into(),
            has_attachments: false,
            id: 7,
            is_invite: false,
            key: "x%2Fy@example.com/12".into(),
            note: None,
            ord: [ORD_UNDATED, 7],
            subject: String::new(),
            to: String::new(),
        };
        let value = serde_json::to_value(&row).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "date_display": "Mon, 30 Jun 2025 23:59:60 +0000",
                "flags": {"seen": true},
                "from": "a@example.com",
                "id": 7,
                "key": "x%2Fy@example.com/12",
                "ord": [ORD_UNDATED, 7],
                "subject": "",
                "to": "",
            })
        );
        assert_eq!(serde_json::from_value::<ListRow>(value).unwrap(), row);

        let set = ListRow {
            flags: ListFlags {
                seen: true,
                answered: true,
                forwarded: true,
                flagged: true,
            },
            has_attachments: true,
            is_invite: true,
            to: "b@example.com".into(),
            ..row
        };
        let value = serde_json::to_value(&set).unwrap();
        assert_eq!(
            value["flags"],
            serde_json::json!({"seen": true, "answered": true, "forwarded": true, "flagged": true})
        );
        assert_eq!(
            (&value["has_attachments"], &value["is_invite"], &value["to"]),
            (
                &serde_json::json!(true),
                &serde_json::json!(true),
                &serde_json::json!("b@example.com")
            )
        );
        assert_eq!(serde_json::from_value::<ListRow>(value).unwrap(), set);
        assert_eq!(
            serde_json::to_value(ListRow::default()).unwrap()["flags"],
            serde_json::json!({})
        );
    }

    /// Each anchor form decodes from the object the protocol documents, and
    /// the view defaults to messages.
    #[test]
    fn list_window_anchors_decode_from_their_documented_objects() {
        let cases = [
            (
                json!({"id": 5, "ord": [10, 5]}),
                WindowAnchor::Id {
                    id: 5,
                    ord: Some([10, 5]),
                },
            ),
            (
                json!({"edge": "end"}),
                WindowAnchor::Edge {
                    edge: WindowEdge::End,
                },
            ),
            (
                json!({"date": "2026-11-01"}),
                WindowAnchor::Date {
                    date: "2026-11-01".into(),
                },
            ),
            (
                json!({"position": 4900}),
                WindowAnchor::Position { position: 4900 },
            ),
            (
                json!({"after": "c"}),
                WindowAnchor::After { after: "c".into() },
            ),
            (
                json!({"before": "c"}),
                WindowAnchor::Before { before: "c".into() },
            ),
        ];
        for (raw, anchor) in cases {
            assert_eq!(
                serde_json::from_value::<WindowAnchor>(raw.clone()).unwrap(),
                anchor
            );
            assert_eq!(serde_json::to_value(&anchor).unwrap(), raw);
        }
        let params: MessageListWindowParams = serde_json::from_value(
            json!({"account": "a", "mailbox": "m", "anchor": {"edge": "start"}}),
        )
        .unwrap();
        assert_eq!(params.view, WindowView::Messages);
        assert_eq!((params.before, params.after), (0, 0));
    }

    /// The two committed `message.list_stream` fixtures decode into their typed
    /// shapes, and a chunk's rows are the listing fixture's rows exactly.
    #[test]
    fn the_committed_stream_fixtures_decode_whole() {
        let raw = include_str!("../fixtures/message.list_stream.response.json");
        let response: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let started: MessageListStreamStarted =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");
        assert_eq!(started.account, "work");
        assert_eq!(started.mailbox, "inbox");
        assert_eq!(started.total, 2);
        assert!(!started.operation_id.is_empty());

        let raw = include_str!("../fixtures/notification.message_rows.json");
        let notification: crate::Notification =
            serde_json::from_str(raw).expect("the fixture is a notification");
        assert_eq!(notification.method, crate::METHOD_MESSAGE_ROWS);
        let chunk: MessageRowsChunk =
            serde_json::from_value(notification.params).expect("the params decode");
        assert_eq!(chunk.offset, 0);
        assert_eq!(chunk.operation_id, started.operation_id);

        let raw = include_str!("../fixtures/message.list.response.json");
        let response: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let listing: MessageListing =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");
        assert_eq!(
            chunk.rows, listing.messages,
            "a streamed row is a message.list row, field for field"
        );
    }

    /// A chunk's frame, encoded the generic way, starts with the prefix and
    /// decodes straight into the chunk; a frame of another method, one spelled
    /// otherwise and a malformed chunk are left to the generic decode.
    #[test]
    fn a_rows_frame_decodes_straight_into_its_chunk() {
        let raw = include_str!("../fixtures/notification.message_rows.json");
        let notification: crate::Notification =
            serde_json::from_str(raw).expect("the fixture is a notification");
        let frame = crate::frame::encode(&notification).expect("encodes");
        let line = std::str::from_utf8(&frame).expect("UTF-8").trim_end();
        assert!(line.starts_with(MESSAGE_ROWS_FRAME_PREFIX), "{line}");
        let typed = MessageRowsChunk::from_frame_line(line).expect("the fast path");
        let generic: MessageRowsChunk =
            serde_json::from_value(notification.params).expect("the params decode");
        assert_eq!(typed, generic);

        let state_event = r#"{"jsonrpc":"2.0","method":"state.event","params":{}}"#;
        assert_eq!(MessageRowsChunk::from_frame_line(state_event), None);
        let spaced = r#"{"jsonrpc": "2.0", "method": "message.rows", "params": {"offset": 0, "operation_id": "x", "rows": []}}"#;
        assert_eq!(MessageRowsChunk::from_frame_line(spaced), None);
        let malformed = format!(
            r#"{MESSAGE_ROWS_FRAME_PREFIX}{{"operation_id":"x","rows":[{{"id":"seven"}}]}}}}"#
        );
        assert_eq!(MessageRowsChunk::from_frame_line(&malformed), None);
    }

    /// The committed conversation fixtures decode into their typed shapes, a
    /// conversation's `latest` is the listing fixture's row exactly, and a
    /// chunk's frame decodes straight into the chunk by its own prefix.
    #[test]
    fn the_committed_conversation_fixtures_decode_whole() {
        let raw = include_str!("../fixtures/message.list_conversations.response.json");
        let response: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let started: MessageListStreamStarted =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");
        assert_eq!(started.total, 2);

        let raw = include_str!("../fixtures/notification.message_conversations.json");
        let notification: crate::Notification =
            serde_json::from_str(raw).expect("the fixture is a notification");
        assert_eq!(notification.method, crate::METHOD_MESSAGE_CONVERSATIONS);
        let chunk: ConversationRowsChunk =
            serde_json::from_value(notification.params.clone()).expect("the params decode");
        assert_eq!(chunk.operation_id, started.operation_id);
        assert_eq!(chunk.rows.len() as u64, started.total);
        assert_eq!(chunk.rows[0].count, 2);
        assert!(chunk.rows[0].has_draft);
        assert_eq!(chunk.rows[0].mailboxes, ["inbox", "sent"]);

        let raw = include_str!("../fixtures/message.list.response.json");
        let response: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let listing: MessageListing =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");
        let latest: Vec<MessageListRow> = chunk.rows.iter().map(|r| r.latest.clone()).collect();
        assert_eq!(latest, listing.messages, "latest is a message.list row");

        let frame = crate::frame::encode(&notification).expect("encodes");
        let line = std::str::from_utf8(&frame).expect("UTF-8").trim_end();
        assert!(line.starts_with(CONVERSATION_ROWS_FRAME_PREFIX), "{line}");
        assert_eq!(ConversationRowsChunk::from_frame_line(line), Some(chunk));
        assert_eq!(
            MessageRowsChunk::from_frame_line(line),
            None,
            "the flat fast path leaves a conversation chunk alone"
        );
        let rows = include_str!("../fixtures/notification.message_rows.json");
        let rows: crate::Notification = serde_json::from_str(rows).expect("a notification");
        let frame = crate::frame::encode(&rows).expect("encodes");
        let line = std::str::from_utf8(&frame).expect("UTF-8").trim_end();
        assert_eq!(ConversationRowsChunk::from_frame_line(line), None);
    }

    /// A conversation row serialises its keys in sorted order, the bytes a
    /// `Value` of it would encode to.
    #[test]
    fn a_conversation_row_serialises_in_key_order() {
        let raw = include_str!("../fixtures/notification.message_conversations.json");
        let notification: crate::Notification = serde_json::from_str(raw).expect("a notification");
        let chunk: ConversationRowsChunk =
            serde_json::from_value(notification.params).expect("the params decode");
        for row in &chunk.rows {
            let typed = serde_json::to_string(row).expect("encodes");
            let value = serde_json::to_value(row).expect("encodes");
            let top: Vec<&str> = value
                .as_object()
                .expect("an object")
                .keys()
                .map(String::as_str)
                .collect();
            let mut sorted = top.clone();
            sorted.sort_unstable();
            assert_eq!(top, sorted);
            let positions: Vec<usize> = top
                .iter()
                .map(|key| typed.find(&format!("\"{key}\":")).expect("the key"))
                .collect();
            assert!(
                positions.windows(2).all(|w| w[0] < w[1]),
                "the struct writes its keys in sorted order: {typed}"
            );
        }
    }

    /// `message.thread` with `include_drafts` carries a draft member with its
    /// id; a message member and an answer without drafts carry no `draft_id`
    /// key at all, so the answer without the new parameters is unchanged.
    #[test]
    fn a_draft_member_carries_its_id_and_a_message_none() {
        let raw = include_str!("../fixtures/message.thread.drafts.response.json");
        let response: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let thread: ThreadListing =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");
        let draft = thread.messages.last().expect("a draft member");
        assert_eq!(draft.draft_id.as_deref(), Some("c3f1a2b4d5e6f708"));
        assert_eq!((draft.id, draft.mailbox.as_str()), (0, "drafts"));
        assert_eq!(draft.message_id, "");
        assert!(draft.own, "a draft member is the account's own");
        let own: Vec<bool> = thread.messages.iter().map(|m| m.own).collect();
        assert_eq!(own, [false, true, true], "the reply from alice is hers");
        assert!(thread.messages[..2].iter().all(|m| m.draft_id.is_none()));
        assert!(response["result"]["messages"][0].get("draft_id").is_none());

        let raw = include_str!("../fixtures/message.thread.response.json");
        let response: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let thread: ThreadListing =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");
        assert_eq!(
            serde_json::to_value(&thread).expect("encodes"),
            response["result"],
            "an answer without drafts re-encodes to the bytes it had"
        );
    }

    /// A row from a daemon that predates `selector` still decodes: a field a
    /// client would have rendered as empty may not stop a list from painting.
    #[test]
    fn a_row_without_a_selector_still_decodes() {
        let row: MessageListRow = serde_json::from_value(json!({"id": 7}))
            .expect("the identity is the only required field");
        assert_eq!(row.id, 7);
        assert_eq!(row.selector, "");
        assert_eq!(row.cc, None);
        assert_eq!(row.subject, "");
        assert_eq!(row.flags, MessageFlags::default());
    }

    /// Round trip, which is what lets a test build a row by hand and trust the
    /// wire.
    #[test]
    fn a_listing_round_trips() {
        let listing = MessageListing {
            account: "work".to_string(),
            mailbox: "inbox".to_string(),
            total: 1,
            messages: vec![MessageListRow {
                id: 12,
                uid: 41,
                message_id: "<a@example.com>".to_string(),
                from: "Ivana <ivana@example.com>".to_string(),
                to: "alice@example.com".to_string(),
                cc: Some("team@example.com".to_string()),
                reply_to: None,
                bcc: None,
                subject: "Bericht".to_string(),
                date_sort: "2026-07-02T11:57:30".to_string(),
                date_display: "Thu, 2 Jul 2026 13:57:30 +0200".to_string(),
                flags: MessageFlags {
                    seen: true,
                    answered: false,
                    forwarded: false,
                    flagged: true,
                },
                has_attachments: true,
                is_invite: false,
                selector: "mp://work/inbox/a@example.com".to_string(),
                note: None,
            }],
        };
        let encoded = serde_json::to_value(&listing).expect("it serialises");
        assert_eq!(encoded["messages"][0]["flags"]["flagged"], json!(true));
        assert_eq!(
            encoded["messages"][0]["selector"],
            json!("mp://work/inbox/a@example.com")
        );
        let decoded: MessageListing = serde_json::from_value(encoded).expect("it decodes");
        assert_eq!(decoded, listing);
    }

    /// A server-only hit has no row and no selector, and says so with `null`
    /// rather than with an empty string: "not in the store" is a fact a client
    /// branches on, and `""` would make it indistinguishable from a row whose
    /// selector the daemon failed to render.
    #[test]
    fn a_server_only_hit_carries_no_row_and_no_selector() {
        let hit: ServerSearchHit = serde_json::from_value(json!({
            "account": "work",
            "mailbox": "Archive",
            "message_id": "<only-on-the-server@example.com>",
            "subject": "Angebot",
            "body_text": "hier ist das Angebot\n",
        }))
        .expect("a hit decodes");
        assert_eq!(hit.row_id, None);
        assert_eq!(hit.selector, None);
        assert_eq!(hit.html_body, None);
        assert_eq!(hit.body_text, "hier ist das Angebot\n");
    }

    /// The committed conversation fixture decodes whole: the rows are oldest
    /// first, exactly one of them is `current`, and each carries the mailbox
    /// its copy lives in.
    #[test]
    fn the_committed_thread_fixture_decodes_whole() {
        let raw = include_str!("../fixtures/message.thread.response.json");
        let response: serde_json::Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let thread: ThreadListing =
            serde_json::from_value(response["result"].clone()).expect("the result decodes");

        assert_eq!(thread.account, "work");
        assert_eq!(thread.thread_id, "<Bericht@example.com>");
        assert_eq!(thread.subject, "Re: Bericht");
        assert_eq!(thread.messages.len(), 3);
        assert_eq!(
            thread.messages[0].mailbox, "inbox",
            "a conversation crosses mailboxes and each row says where it is"
        );
        assert_eq!(thread.messages[1].mailbox, "sent");
        assert_eq!(
            thread
                .messages
                .iter()
                .filter(|message| message.current)
                .count(),
            1,
            "exactly one row is the message the conversation was opened from"
        );
        assert!(thread.messages[2].current);
        assert!(thread.messages[0].flags.seen && thread.messages[0].flags.answered);
    }

    /// A thread row from a daemon that predates a later field still decodes,
    /// and a lone message is a one-row conversation rather than an empty one.
    #[test]
    fn a_lone_message_is_a_one_row_conversation() {
        let thread: ThreadListing = serde_json::from_value(json!({
            "account": "work",
            "thread_id": "<lonely@example.com>",
            "subject": "",
            "messages": [{"id": 7, "current": true}],
        }))
        .expect("the account is the only required field");
        assert_eq!(thread.messages.len(), 1);
        assert_eq!(thread.messages[0].id, 7);
        assert_eq!(thread.messages[0].mailbox, "");
        assert_eq!(thread.messages[0].flags, MessageFlags::default());
        assert!(thread.messages[0].current);
        assert!(
            !thread.messages[0].own,
            "a daemon older than `own` claims no member as the user's"
        );
    }

    /// Round trip, which is what lets a test build a conversation by hand and
    /// trust the wire.
    #[test]
    fn a_thread_round_trips() {
        let thread = ThreadListing {
            account: "work".to_string(),
            thread_id: "<root@example.com>".to_string(),
            subject: "Bericht".to_string(),
            messages: vec![ThreadMessage {
                id: 12,
                mailbox: "Team/Reports".to_string(),
                message_id: "<root@example.com>".to_string(),
                from: "Ivana <ivana@example.com>".to_string(),
                own: true,
                date_display: "Thu, 2 Jul 2026 13:57:30 +0200".to_string(),
                flags: MessageFlags {
                    seen: true,
                    answered: false,
                    forwarded: false,
                    flagged: true,
                },
                has_attachments: true,
                current: false,
                draft_id: None,
                selector: "mp://work/Team%2FReports/root@example.com".to_string(),
                path: None,
                note: None,
            }],
        };
        let encoded = serde_json::to_value(&thread).expect("it serialises");
        assert_eq!(encoded["messages"][0]["mailbox"], json!("Team/Reports"));
        assert_eq!(encoded["messages"][0]["flags"]["flagged"], json!(true));
        assert_eq!(encoded["messages"][0]["own"], json!(true));
        let decoded: ThreadListing = serde_json::from_value(encoded).expect("it decodes");
        assert_eq!(decoded, thread);
    }
}
