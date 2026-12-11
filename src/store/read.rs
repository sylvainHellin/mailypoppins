//! The read path: mailbox listings, per-mailbox counts and Message-ID lookups.
//!
//! Everything the TUI and `mp util dump-mailbox` show comes from here, and nothing
//! here touches the filesystem tree. There is deliberately no fallback to a
//! directory walk: after #0037
//! nothing writes `.md`, so a row that is missing is a bug in ingest, and a
//! walk that quietly produced the message anyway would hide it.
//!
//! ## Ordering
//!
//! Listings are ordered in SQL by `date_sort DESC`, with the row `id` as the
//! tiebreaker so two messages that share a timestamp keep a stable, total
//! order across runs. `date_sort` is the unix timestamp ingest derived from
//! the `Date:` header, and `0` is its "unparseable or absent" marker (see
//! [`crate::ingest`]); undated mail therefore sorts last, which is where the
//! pre-store build put it too.
//!
//! ## Blobs
//!
//! A row carries a `body_blob` hash, not the body, and the listing functions
//! never resolve one: a mailbox load is rows only (#0038 scope item 5). The
//! body is fetched when something actually needs it, by [`load_body`] for the
//! previewed message. The batch reader that once fed the in-list body-search
//! index (`load_bodies`) left with that index (#0088): body search is the FTS
//! path now, so nothing reads a whole mailbox of blobs at once anymore.
//!
//! Both degrade an unreadable blob to an empty body rather than an error: the
//! retention sweep is allowed to evict a body, and an evicted body must not
//! blank a list or fail a search.
//!
//! ## Invites
//!
//! An invite is a row with an attachment blob named [`CALENDAR_SIDECAR_NAME`],
//! and the listing carries that as a boolean column computed by an `EXISTS`
//! subquery ([`MessageRow::is_invite`]). The badge therefore costs one index
//! probe per row inside the query that was already running, and no blob read:
//! the ics is only fetched where its contents are actually rendered, by
//! [`load_invite_ics`] for the previewed message and by [`list_invites`] for
//! the agenda (#0038 scope item 6).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use log::warn;
use rusqlite::OptionalExtension;

use crate::store::blobs::BlobHash;
use crate::store::{BlobStore, Store};
use crate::types::MessageFlags;

/// The sidecar name ingest gives the iMIP payload of an invite. It is an
/// attachment blob like any other, but it is not user-facing attachment: the
/// pre-store build kept it beside the message rather than in the
/// `attachments:` list, and the read path keeps that distinction.
pub use crate::parse::CALENDAR_SIDECAR_NAME;

/// One `messages` row, in the shape the read path wants it.
///
/// Field names follow the columns rather than the display layer, so the
/// mapping into an `EmailEntry` or an envelope record stays visible at the
/// call site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRow {
    /// `messages.id`, the synthetic primary key. This is the identity every
    /// in-process reference holds (see `MessageRef` in the TUI): it survives a
    /// move and a UIDVALIDITY renumbering, which `(mailbox, uid)` does not.
    pub id: i64,
    pub mailbox: String,
    pub uid: i64,
    pub message_id: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub cc: Option<String>,
    /// `Reply-To:` header, when the message carried one (#0096).
    pub reply_to: Option<String>,
    /// `Bcc:` header, when the message carried one (#0096). Usually absent on
    /// received mail; present for Sent/self-copies that kept the header.
    pub bcc: Option<String>,
    pub subject: Option<String>,
    /// The `Date:` header verbatim, as ingest stored it. The display and sort
    /// strings the TUI and the dump use are derived from it by
    /// `parse::resolve_date`, so both stacks apply the same rule.
    pub date_display: Option<String>,
    /// IMAP flag string: the tokens of [`MessageFlags`], space separated.
    pub flags: Option<String>,
    pub has_attachments: bool,
    pub body_blob: Option<String>,
    /// The conversation this message was assigned to at ingest
    /// (`messages.thread_id`, #0008). It is the `Message-ID` of the thread
    /// root: the parent's thread when `In-Reply-To` / `References` resolved to
    /// a known row, otherwise the message's own id. Every message always has
    /// one, so a thread of a single message is its own root. `None` only for a
    /// store written before the column was filled, which re-ingest heals.
    pub thread_id: Option<String>,
    /// True when the row carries an iMIP payload, i.e. an attachment blob
    /// named [`CALENDAR_SIDECAR_NAME`]. Computed in SQL so a mailbox listing
    /// can draw the invite badge without reading a single blob.
    pub is_invite: bool,
}

impl MessageRow {
    /// The second status axis (#TKT-0051), parsed out of the flag string.
    pub fn flags(&self) -> MessageFlags {
        MessageFlags::parse(self.flags.as_deref().unwrap_or_default())
    }

    /// True when the server flagged the message as read.
    pub fn is_read(&self) -> bool {
        self.flags().seen
    }

    /// True when a reply to this message has gone out, from here or from any
    /// other client the server told us about.
    pub fn is_answered(&self) -> bool {
        self.flags().answered
    }

    /// True when this message has been forwarded.
    pub fn is_forwarded(&self) -> bool {
        self.flags().forwarded
    }

    /// True when the message carries `\Flagged`, the user's star (#0007).
    pub fn is_flagged(&self) -> bool {
        self.flags().flagged
    }
}

/// The columns [`MessageRow`] needs, in the order [`row_from_sql`] reads them.
///
/// The last one is not a column: it is the invite predicate, evaluated by the
/// `message_blobs` primary key rather than by a blob read. It is spelled once
/// here so every listing answers the same question the same way.
/// Every name is qualified with `messages.`, because [`super::search`]
/// joins this list against `messages_fts`, which has `subject` and `from_`
/// columns of its own.
pub(super) fn row_columns() -> String {
    format!(
        "messages.id, messages.mailbox, messages.uid, messages.message_id, \
         messages.from_, messages.to_, messages.cc, messages.subject, \
         messages.date_display, messages.flags, messages.has_attachments, \
         messages.body_blob, messages.thread_id, \
         messages.reply_to, messages.bcc, \
         EXISTS (SELECT 1 FROM message_blobs b \
                 WHERE b.message_row = messages.id AND b.kind = 'attachment' \
                   AND b.filename = '{CALENDAR_SIDECAR_NAME}')"
    )
}

pub(super) fn row_from_sql(row: &rusqlite::Row<'_>) -> rusqlite::Result<MessageRow> {
    Ok(MessageRow {
        id: row.get(0)?,
        mailbox: row.get(1)?,
        uid: row.get(2)?,
        message_id: row.get(3)?,
        from: row.get(4)?,
        to: row.get(5)?,
        cc: row.get(6)?,
        subject: row.get(7)?,
        date_display: row.get(8)?,
        flags: row.get(9)?,
        has_attachments: row.get::<_, i64>(10)? != 0,
        body_blob: row.get(11)?,
        thread_id: row.get(12)?,
        reply_to: row.get(13)?,
        bcc: row.get(14)?,
        is_invite: row.get::<_, i64>(15)? != 0,
    })
}

/// Every message in one mailbox, newest first.
///
/// `mailbox` is the [`crate::types::MailboxRole`] key ingest recorded:
/// `inbox`, `sent`, `archive`, or the server name of an extra mailbox. A
/// mailbox that was never synced returns an empty list, not an error: it is a
/// mailbox with no mail yet.
pub fn list_mailbox(store: &Store, account: &str, mailbox: &str) -> Result<Vec<MessageRow>> {
    // This listing is the hot read path (every mailbox switch and every reload
    // after a mutation runs it), so it does not go through `row_columns`:
    // that helper answers `is_invite` with a correlated `EXISTS` subquery that
    // runs once per row, and here the whole mailbox is materialised with no
    // LIMIT. Two changes make it one index walk (#0094): the columns are
    // spelled out with the invite predicate sourced from a `LEFT JOIN` on
    // `message_blobs` rather than a per-row subquery, and the
    // `WHERE (account, mailbox) ORDER BY date_sort DESC, id DESC` is served by
    // the `messages_list` index instead of a temp-B-tree sort. The join is
    // one-to-at-most-one: ingest writes a single iMIP sidecar per message
    // (`CALENDAR_SIDECAR_NAME`, chosen precisely to not collide with real
    // attachment names), so the LEFT JOIN never multiplies a row and the
    // result is byte-identical to the `row_columns` form. The invite boolean
    // stays at index 15 (after reply_to/bcc) so [`row_from_sql`] reads it
    // unchanged; `date_sort` follows it at 16 for [`list_mailbox_dated`].
    listing(store, account, mailbox, None, row_from_sql).map(|(rows, _)| rows)
}

/// A listed row and its `date_sort` column, as [`list_mailbox_dated`] reads
/// them.
pub type DatedRow = (MessageRow, Option<i64>);

/// [`list_mailbox`] or [`list_mailbox_page`], each row paired with its
/// `date_sort` column (unix seconds, `0` for a `Date:` ingest could not parse,
/// `None` for a row written without one).
///
/// For a caller that renders the sort key: the column is what ingest derived
/// from the same header with the same parser, so formatting it costs a fraction
/// of parsing `date_display` again, which is the per-row work `message.list`
/// used to do for every row of a whole-mailbox answer.
pub fn list_mailbox_dated(
    store: &Store,
    account: &str,
    mailbox: &str,
    limit: Option<usize>,
) -> Result<(Vec<DatedRow>, usize)> {
    listing(store, account, mailbox, limit, |row| {
        Ok((row_from_sql(row)?, row.get(16)?))
    })
}

/// The first `limit` rows of [`list_mailbox`]'s order, and how many rows the
/// mailbox has in all.
///
/// What `message.list` with a `limit` wants, without materialising the whole
/// mailbox to keep a page of it: the same statement with a `LIMIT`, and the
/// total from a `COUNT(*)` the `messages_list` index answers on its own. The
/// rows are the prefix [`list_mailbox`] would have returned and the total is
/// its length, because the invite join never multiplies a row. Both statements
/// read one snapshot, so a concurrent ingest cannot make the total disagree
/// with the page.
pub fn list_mailbox_page(
    store: &Store,
    account: &str,
    mailbox: &str,
    limit: usize,
) -> Result<(Vec<MessageRow>, usize)> {
    listing(store, account, mailbox, Some(limit), row_from_sql)
}

/// The one body of the three listings: the whole mailbox, whose length is its
/// total, or a `LIMIT`ed prefix counted separately in the same snapshot.
fn listing<T>(
    store: &Store,
    account: &str,
    mailbox: &str,
    limit: Option<usize>,
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<(Vec<T>, usize)> {
    let Some(limit) = limit else {
        let mut stmt = store.conn().prepare_cached(&list_mailbox_sql())?;
        let rows = stmt.query_map((account, mailbox), map)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.context("reading a message row")?);
        }
        let total = out.len();
        return Ok((out, total));
    };
    let snapshot = store.cached_transaction()?;
    let total: i64 = store.cached_row(MAILBOX_TOTAL_SQL, (account, mailbox), |row| row.get(0))?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let sql = format!("{} LIMIT ?3", list_mailbox_sql());
    let mut out = Vec::new();
    {
        let mut stmt = store.conn().prepare_cached(&sql)?;
        let rows = stmt.query_map((account, mailbox, limit), map)?;
        for row in rows {
            out.push(row.context("reading a message row")?);
        }
    }
    drop(snapshot);
    Ok((out, usize::try_from(total).unwrap_or(0)))
}

/// How many rows one mailbox holds, as [`list_mailbox_page`] counts them.
pub(super) const MAILBOX_TOTAL_SQL: &str =
    "SELECT COUNT(*) FROM messages WHERE account = ?1 AND mailbox = ?2";

/// The SQL [`list_mailbox`] runs, factored out so the query-plan regression
/// test (`the_listing_is_served_by_the_messages_list_index`) checks the exact
/// statement rather than a copy that could drift from it.
fn list_mailbox_sql() -> String {
    format!(
        "{} \
         WHERE messages.account = ?1 AND messages.mailbox = ?2 \
         ORDER BY messages.date_sort DESC, messages.id DESC",
        listing_select()
    )
}

/// The `SELECT ... FROM ... LEFT JOIN` every listing statement shares: the
/// [`row_from_sql`] columns with the invite predicate from the join, then
/// `date_sort` at index 16. No `WHERE` and no `ORDER BY`, which are each
/// statement's own.
pub(super) fn listing_select() -> String {
    listing_select_with("")
}

/// [`listing_select`] with `extra` (empty, or `, <column>...`) selected after
/// `date_sort`, from index 17 on.
pub(super) fn listing_select_with(extra: &str) -> String {
    format!(
        "SELECT messages.id, messages.mailbox, messages.uid, messages.message_id, \
         messages.from_, messages.to_, messages.cc, messages.subject, \
         messages.date_display, messages.flags, messages.has_attachments, \
         messages.body_blob, messages.thread_id, \
         messages.reply_to, messages.bcc, \
         (invite.message_row IS NOT NULL), messages.date_sort{extra} \
         FROM messages \
         LEFT JOIN (SELECT DISTINCT message_row FROM message_blobs \
                     WHERE kind = 'attachment' \
                       AND filename = '{CALENDAR_SIDECAR_NAME}') invite \
           ON invite.message_row = messages.id"
    )
}

// ---------------------------------------------------------------------------
// The conversation listing (#0142)
// ---------------------------------------------------------------------------

/// The mailbox key whose rows no conversation counts: the account's Drafts,
/// where the server copy of a draft lands once #0143 syncs it. The local file
/// is the one draft member of a conversation, so the server copy would show
/// the draft twice.
const DRAFTS_KEY: &str = crate::selector::DRAFTS_MAILBOX;

/// The rows of one mailbox, each with whether its conversation has another
/// member, statement one of [`list_conversations`].
///
/// The flat listing's walk of `messages_list`, with column 17 an index-only
/// probe of `messages_thread_mailbox` per row for a member other than the
/// row itself outside the `drafts` mailbox
/// (`the_conversation_listing_is_served_by_index_walks`). A row with no
/// `thread_id` has none, since `NULL` equals nothing.
fn conversation_rows_sql() -> String {
    format!(
        "{} \
         WHERE messages.account = ?1 AND messages.mailbox = ?2 \
         ORDER BY messages.date_sort DESC, messages.id DESC",
        listing_select_with(&shared_probe())
    )
}

/// Column 17 of statement one: whether the row's conversation has a member
/// other than the row itself outside the `drafts` mailbox.
fn shared_probe() -> String {
    format!(
        ", EXISTS (SELECT 1 FROM messages AS other \
                   WHERE other.account = ?1 AND other.thread_id = messages.thread_id \
                     AND other.mailbox <> '{DRAFTS_KEY}' AND other.id <> messages.id)"
    )
}

/// The members of the conversations statement one found shared, statement two
/// of [`list_conversations`], `?2` their `thread_id`s as a JSON array.
///
/// One probe of `messages_thread` per conversation, in index order, so the
/// rows arrive grouped by `thread_id` and oldest first within a group without
/// a sort, and each conversation is folded while its rows are fresh. The
/// listed rows are read again here rather than kept from statement one:
/// holding them until their conversation's other members arrive costs more
/// than reading them twice, because the fold then walks rows long out of the
/// cache.
fn conversation_members_sql() -> String {
    members_from(&listing_select())
}

/// [`conversation_members_sql`] for [`list_conversations_of`]: the same
/// members with the invite of each probed ([`picked_select_with`]).
fn conversation_members_of_sql() -> String {
    members_from(&picked_select_with(""))
}

/// Statement two on the `SELECT ... FROM messages` of `select`.
fn members_from(select: &str) -> String {
    format!(
        "{select} \
         WHERE messages.account = ?1 AND messages.mailbox <> '{DRAFTS_KEY}' \
           AND messages.thread_id IN (SELECT value FROM json_each(?2)) \
         ORDER BY messages.thread_id, messages.date_sort, messages.id"
    )
}

/// [`listing_select_with`] for a read of a few rows picked by key: the same
/// columns at the same indexes, with the invite predicate of [`row_columns`],
/// one probe of the `message_blobs_invite` partial index per row. The
/// listing's `LEFT JOIN` materialises every invite of the store, which a
/// whole mailbox repays and a handful of rows does not.
fn picked_select_with(extra: &str) -> String {
    format!(
        "SELECT {}, messages.date_sort{extra} FROM messages",
        row_columns()
    )
}

/// One conversation of a mailbox, folded from its member rows (#0142).
///
/// The store-side half of `mp_protocol::listing::ConversationRow`: the daemon
/// sets `has_draft` from the drafts index and renders the wire row from this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversation {
    /// The `thread_id` the members share, or the one row's `Message-ID` for a
    /// row ingest gave none.
    pub thread_id: String,
    /// The newest copy of a member in the listed mailbox, with its stamp.
    pub latest: DatedRow,
    /// The `date_sort` stamp of the newest member across every mailbox, which
    /// orders the listing.
    pub date_sort: Option<i64>,
    /// That newest member's `Date:` header, which the row prints.
    pub date_display: Option<String>,
    /// One per `Message-ID`, across every mailbox.
    pub count: usize,
    /// Those `Message-ID`s, sorted, as the store holds them: what a
    /// conversation's note is read from (PERSO-315), since a note is on a
    /// message wherever its copies are.
    pub message_ids: Vec<String>,
    /// The `Message-ID`s with an unseen copy in the listed mailbox.
    pub unread: usize,
    /// The member rows in the listed mailbox, newest first, copies included.
    pub member_ids: Vec<i64>,
    /// The `From:` headers, one per address, newest first, at most
    /// [`MAX_PARTICIPANTS`].
    pub participants: Vec<String>,
    /// The distinct mailboxes the members live in, sorted.
    pub mailboxes: Vec<String>,
    /// Any member, anywhere, has an attachment.
    pub has_attachments: bool,
    /// A member in the listed mailbox is flagged.
    pub flagged: bool,
    /// An indexed draft answers or forwards a member. The store read leaves
    /// it `false`; the daemon sets it from the drafts index.
    pub has_draft: bool,
}

/// How many participants a conversation row names, so a 300-message
/// mailing-list thread stays a small row.
pub const MAX_PARTICIPANTS: usize = 5;

/// One mailbox as conversations, newest first (#0142).
///
/// Two statements on one snapshot: the mailbox's rows, each flagged when its
/// conversation has another member ([`conversation_rows_sql`]), and the
/// members of the flagged conversations ([`conversation_members_sql`]). An
/// unflagged row is a conversation of one and is folded as it stands, which
/// on a mailbox of such conversations makes the listing one walk of the
/// mailbox plus an index-only probe per row. The fold runs here, one
/// conversation at a time, with the dedup [`thread_messages`] applies: a
/// `Message-ID` held twice counts once, and is unread when any of its copies
/// in the listed mailbox lacks `\Seen`. Keeping it in Rust keeps one spelling
/// of that rule for the list and the expansion.
///
/// The rows of the `drafts` mailbox are no member of anything. Ordered by the
/// newest member's `date_sort` descending, then by the latest row's id
/// descending.
pub fn list_conversations(
    store: &Store,
    account: &str,
    mailbox: &str,
) -> Result<Vec<Conversation>> {
    fold_listed(store, account, mailbox, None)
}

/// The conversations of `mailbox` that `keys` name, as [`list_conversations`]
/// lists them and in its order: the same two statements and the same fold,
/// statement one restricted to the rows of `mailbox` whose `thread_id` is one
/// of `keys`, or which have no `thread_id` and whose `Message-ID` is one.
///
/// What a `conversation.patch` sends: a key with no conversation here is
/// one the mailbox no longer lists. Statement one probes
/// `messages_thread_mailbox` once per key and `messages_message_id` once per
/// key, statement two `messages_thread` once per shared conversation.
pub fn list_conversations_of(
    store: &Store,
    account: &str,
    mailbox: &str,
    keys: &[String],
) -> Result<Vec<Conversation>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let keys = serde_json::to_string(keys).context("listing the conversation keys")?;
    fold_listed(store, account, mailbox, Some(&keys))
}

/// [`conversation_rows_sql`] restricted to the conversations `?3`, a JSON
/// array of keys, names ([`list_conversations_of`]).
///
/// The rows are picked by id from two index probes per key, one per arm of
/// the `UNION ALL`, which are disjoint on `thread_id IS NULL`. Spelt as one
/// `WHERE` with an `OR` of the two, the planner walks the whole mailbox off
/// `messages_list` instead (26 ms a change at 50,000 messages); the unary `+`
/// keeps the second arm off `messages_thread_mailbox`, whose `thread_id IS
/// NULL` range is every unthreaded row of the mailbox, and the invite of
/// each row is a probe rather than a walk of every invite
/// (`a_conversation_patch_read_probes_its_keys`).
fn conversation_rows_of_sql() -> String {
    format!(
        "{} \
         WHERE messages.id IN ( \
             SELECT id FROM messages \
              WHERE account = ?1 AND thread_id IN (SELECT value FROM json_each(?3)) \
                AND mailbox = ?2 \
             UNION ALL \
             SELECT id FROM messages \
              WHERE message_id IN (SELECT value FROM json_each(?3)) \
                AND +thread_id IS NULL AND +account = ?1 AND +mailbox = ?2)",
        picked_select_with(&shared_probe())
    )
}

/// The body of [`list_conversations`] and [`list_conversations_of`]: the
/// whole mailbox when `keys` is `None`, else the conversations the JSON array
/// `keys` names.
fn fold_listed(
    store: &Store,
    account: &str,
    mailbox: &str,
    keys: Option<&str>,
) -> Result<Vec<Conversation>> {
    // The publisher reads several mailboxes in one snapshot of its own.
    let snapshot = if store.conn().is_autocommit() {
        Some(store.cached_transaction()?)
    } else {
        None
    };
    let mut out: Vec<Conversation> = Vec::new();
    let mut shared: Vec<String> = Vec::new();
    {
        let sql = match keys {
            None => conversation_rows_sql(),
            Some(_) => conversation_rows_of_sql(),
        };
        let mut stmt = store.conn().prepare_cached(&sql)?;
        let params: Vec<&dyn rusqlite::ToSql> = match &keys {
            None => vec![&account, &mailbox],
            Some(keys) => vec![&account, &mailbox, keys],
        };
        // A flagged row is decoded no further than its `thread_id`, since
        // statement two reads it again with the other members.
        let rows = stmt.query_map(params.as_slice(), |row| {
            let threaded = row.get_ref(12)? != rusqlite::types::ValueRef::Null;
            Ok(if threaded && mailbox == DRAFTS_KEY {
                // A threaded row of the drafts mailbox is a member of nothing.
                Listed::Nothing
            } else if threaded && row.get::<_, bool>(17)? {
                Listed::Shared(row.get(12)?)
            } else {
                Listed::One((row_from_sql(row)?, row.get(16)?))
            })
        })?;
        for row in rows {
            match row.context("reading a listed row")? {
                Listed::One(row) => out.extend(fold_one(row, mailbox)),
                Listed::Shared(thread_id) => shared.push(thread_id),
                Listed::Nothing => {}
            }
        }
    }
    shared.sort_unstable();
    shared.dedup();
    if !shared.is_empty() {
        let threads = serde_json::to_string(&shared).context("listing the shared threads")?;
        let sql = match keys {
            None => conversation_members_sql(),
            Some(_) => conversation_members_of_sql(),
        };
        let mut stmt = store.conn().prepare_cached(&sql)?;
        let rows = stmt.query_map((account, threads), |row| {
            Ok((row_from_sql(row)?, row.get::<_, Option<i64>>(16)?))
        })?;
        let mut group: Vec<DatedRow> = Vec::new();
        for row in rows {
            let row = row.context("reading a conversation member")?;
            if group
                .last()
                .is_some_and(|(last, _)| last.thread_id != row.0.thread_id)
            {
                out.extend(fold_conversation(&mut group, mailbox));
            }
            group.push(row);
        }
        out.extend(fold_conversation(&mut group, mailbox));
    }
    drop(snapshot);
    out.sort_by_key(|c| std::cmp::Reverse((c.date_sort, c.latest.0.id)));
    Ok(out)
}

/// A row of [`conversation_rows_sql`], as [`list_conversations`] reads it.
#[expect(
    clippy::large_enum_variant,
    reason = "one value per row, moved out of the row iterator at once; a box would cost an allocation per row"
)]
enum Listed {
    /// A conversation of one: the row, folded as it stands.
    One(DatedRow),
    /// The `thread_id` of a conversation with other members.
    Shared(String),
    /// A threaded row of the drafts mailbox.
    Nothing,
}

/// One conversation out of its members, oldest first, or `None` when none of
/// them is in `mailbox` (which a conversation listed off a row of `mailbox`
/// rules out, and an empty group is). `members` is left empty, so one buffer
/// serves every group.
///
/// Nothing is cloned but what the conversation keeps: the latest row moves out
/// of the group, the newest member lends its `Date:`, and the dedup sorts
/// borrowed `Message-ID`s rather than hashing them.
fn fold_conversation(members: &mut Vec<DatedRow>, mailbox: &str) -> Option<Conversation> {
    let folded = fold_members(members, mailbox);
    members.clear();
    folded
}

/// [`fold_conversation`]'s body, which leaves the clearing to it.
fn fold_members(members: &mut Vec<DatedRow>, mailbox: &str) -> Option<Conversation> {
    if members.len() == 1 {
        return members.pop().and_then(|row| fold_one(row, mailbox));
    }
    let latest_at = members
        .iter()
        .rposition(|(row, _)| row.mailbox == mailbox)?;
    let (newest, date_sort) = members.last()?;
    let date_sort = *date_sort;
    let date_display = newest.date_display.clone();

    let mut ids: Vec<&str> = Vec::with_capacity(members.len());
    let mut unread_ids: Vec<&str> = Vec::new();
    let mut participants: Vec<String> = Vec::new();
    let mut addresses: Vec<&str> = Vec::new();
    let mut mailboxes: Vec<String> = Vec::new();
    let mut member_ids: Vec<i64> = Vec::new();
    let mut has_attachments = false;
    let mut flagged = false;
    for (row, _) in members.iter().rev() {
        ids.push(row.message_id.as_str());
        has_attachments |= row.has_attachments;
        if !mailboxes.contains(&row.mailbox) {
            mailboxes.push(row.mailbox.clone());
        }
        if participants.len() < MAX_PARTICIPANTS {
            if let Some(from) = row.from.as_deref().filter(|f| !f.trim().is_empty()) {
                let key = address_key(from);
                if !addresses.iter().any(|held| same_address(held, key)) {
                    addresses.push(key);
                    participants.push(from.to_string());
                }
            }
        }
        if row.mailbox == mailbox {
            member_ids.push(row.id);
            let flags = row.flags();
            flagged |= flags.flagged;
            if !flags.seen {
                unread_ids.push(row.message_id.as_str());
            }
        }
    }
    mailboxes.sort();
    let count = distinct(&mut ids);
    let mut message_ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    message_ids.dedup();
    let unread = distinct(&mut unread_ids);
    drop((ids, unread_ids, addresses));

    let latest = members.swap_remove(latest_at);
    let thread_id = latest
        .0
        .thread_id
        .clone()
        .unwrap_or_else(|| latest.0.message_id.clone());
    Some(Conversation {
        thread_id,
        latest,
        date_sort,
        date_display,
        count,
        message_ids,
        unread,
        member_ids,
        participants,
        mailboxes,
        has_attachments,
        flagged,
        has_draft: false,
    })
}

/// A conversation of one message, the common case of most mailboxes, without
/// the dedup's buffers.
fn fold_one((row, date_sort): DatedRow, mailbox: &str) -> Option<Conversation> {
    if row.mailbox != mailbox {
        return None;
    }
    let flags = row.flags();
    let participants = row
        .from
        .as_deref()
        .filter(|from| !from.trim().is_empty())
        .map(|from| vec![from.to_string()])
        .unwrap_or_default();
    Some(Conversation {
        thread_id: row
            .thread_id
            .clone()
            .unwrap_or_else(|| row.message_id.clone()),
        date_sort,
        date_display: row.date_display.clone(),
        count: 1,
        message_ids: vec![row.message_id.clone()],
        unread: usize::from(!flags.seen),
        member_ids: vec![row.id],
        participants,
        mailboxes: vec![row.mailbox.clone()],
        has_attachments: row.has_attachments,
        flagged: flags.flagged,
        has_draft: false,
        latest: (row, date_sort),
    })
}

/// How many distinct strings `values` holds, sorting it in place.
fn distinct(values: &mut [&str]) -> usize {
    if values.len() < 2 {
        return values.len();
    }
    values.sort_unstable();
    1 + values.windows(2).filter(|pair| pair[0] != pair[1]).count()
}

/// The address of a `From:` header, the comparison key of
/// [`Conversation::participants`]: what the angle brackets enclose when there
/// are any, the whole header otherwise.
fn address_key(from: &str) -> &str {
    match (from.rfind('<'), from.rfind('>')) {
        (Some(open), Some(close)) if open < close => &from[open + 1..close],
        _ => from,
    }
    .trim()
}

/// Whether two [`address_key`]s name one address, compared case-insensitively
/// without allocating a folded copy of either.
fn same_address(a: &str, b: &str) -> bool {
    a.chars()
        .flat_map(char::to_lowercase)
        .eq(b.chars().flat_map(char::to_lowercase))
}

/// Every message of one account, newest first within each mailbox.
///
/// Used by the envelope dump, which needs the whole account in one pass and
/// applies its own total order afterwards.
pub fn list_account(store: &Store, account: &str) -> Result<Vec<MessageRow>> {
    let columns = row_columns();
    let sql = format!(
        "SELECT {columns} FROM messages
         WHERE account = ?1
         ORDER BY mailbox ASC, date_sort DESC, id DESC"
    );
    let mut stmt = store.conn().prepare_cached(&sql)?;
    let rows = stmt.query_map([account], row_from_sql)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.context("reading a message row")?);
    }
    Ok(out)
}

/// The address headers of one message the account holds or once held, as the
/// contacts rebuild reads them ([`list_sightings`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sighting {
    pub mailbox: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub cc: Option<String>,
    pub bcc: Option<String>,
    pub date_display: Option<String>,
}

/// Every message the account holds and every one it deleted, by its address
/// headers: what the contacts rebuild counts, the mail ever seen (PERSO-237).
///
/// One statement over `messages` and
/// [`super::schema::DELETED_ADDRESSES_TABLE`], so it reads one snapshot: a
/// row deleted while it runs is either still a row or already in the table,
/// never both and never neither.
pub fn list_sightings(store: &Store, account: &str) -> Result<Vec<Sighting>> {
    let deleted = super::schema::DELETED_ADDRESSES_TABLE;
    let sql = format!(
        "SELECT mailbox, from_, to_, cc, bcc, date_display FROM messages WHERE account = ?1
         UNION ALL
         SELECT mailbox, from_, to_, cc, bcc, date_display FROM {deleted} WHERE account = ?1"
    );
    let mut stmt = store.conn().prepare_cached(&sql)?;
    let rows = stmt.query_map([account], |row| {
        Ok(Sighting {
            mailbox: row.get(0)?,
            from: row.get(1)?,
            to: row.get(2)?,
            cc: row.get(3)?,
            bcc: row.get(4)?,
            date_display: row.get(5)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.context("reading a message's address headers")?);
    }
    Ok(out)
}

/// Message count per mailbox for one account, as one grouped query.
///
/// Replaces the second directory walk the pre-store build ran at startup
/// (`count_all_emails`). Mailboxes with no rows are absent from the map;
/// callers index by name and treat a miss as zero, which keeps the result
/// aligned with a mailbox list that includes never-synced mailboxes.
pub fn mailbox_counts(store: &Store, account: &str) -> Result<HashMap<String, usize>> {
    let mut stmt = store.conn().prepare_cached(
        "SELECT mailbox, COUNT(*) FROM messages WHERE account = ?1 GROUP BY mailbox",
    )?;
    let rows = stmt.query_map([account], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (mailbox, count) = row.context("reading a mailbox count")?;
        out.insert(mailbox, count.max(0) as usize);
    }
    Ok(out)
}

/// One mailbox's two counts, as [`mailbox_read_counts`] groups them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MailboxReadCounts {
    /// Every row of the mailbox.
    pub total: usize,
    /// The rows the server has not flagged `\Seen`.
    pub unread: usize,
}

/// Message and unread counts per mailbox for one account, as one grouped query.
///
/// [`mailbox_counts`] with the read flag beside the total, for the caller that
/// needs both and would otherwise either run two queries or list every row of
/// the account to count the unread ones. Mailboxes with no rows are absent,
/// exactly as there.
///
/// The unread test is SQL's half of [`MessageRow::is_read`]: `flags` is a
/// whitespace-separated token list, so the column is padded and matched against
/// `% \Seen %` rather than searched for a substring, which keeps a
/// hypothetical `$NotSeen` from reading as `\Seen`. `LIKE` is
/// case-insensitive over ASCII in SQLite and [`MessageFlags::parse`] compares
/// case-insensitively too, so the two agree on `\seen`.
pub fn mailbox_read_counts(
    store: &Store,
    account: &str,
) -> Result<HashMap<String, MailboxReadCounts>> {
    let mut stmt = store.conn().prepare_cached(
        "SELECT mailbox, COUNT(*), \
                SUM(CASE WHEN ' ' || IFNULL(flags, '') || ' ' LIKE '% \\Seen %' THEN 0 ELSE 1 END) \
         FROM messages WHERE account = ?1 GROUP BY mailbox",
    )?;
    let rows = stmt.query_map([account], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (mailbox, total, unread) = row.context("reading a mailbox read count")?;
        out.insert(
            mailbox,
            MailboxReadCounts {
                total: total.max(0) as usize,
                unread: unread.max(0) as usize,
            },
        );
    }
    Ok(out)
}
/// The normalized `Message-ID`s an account has synced that carry an attachment.
///
/// This is the store side of the plain-IMAP `has:attachment` post-filter
/// (#0086a): RFC 3501 has no attachment search key, so the caller runs the rest
/// of the query server-side and keeps only the hits whose `Message-ID` this set
/// contains, warning that un-synced mail is not covered. Keys are stripped of
/// their angle brackets and lower-cased so the caller can compare against a
/// server header without caring which spelling either side used.
pub fn message_ids_with_attachments(
    store: &Store,
    account: &str,
) -> Result<std::collections::HashSet<String>> {
    let mut stmt = store.conn().prepare_cached(
        "SELECT message_id FROM messages WHERE account = ?1 AND has_attachments = 1",
    )?;
    let rows = stmt.query_map([account], |row| row.get::<_, String>(0))?;
    let mut out = std::collections::HashSet::new();
    for row in rows {
        let mid = row.context("reading an attachment Message-ID")?;
        out.insert(normalize_message_id_key(&mid));
    }
    Ok(out)
}

/// Strip one layer of angle brackets and lower-case, the comparison key the
/// attachment post-filter uses on both sides.
pub fn normalize_message_id_key(raw: &str) -> String {
    let t = raw.trim();
    t.strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(t)
        .to_ascii_lowercase()
}

/// The lookup [`find_by_message_id`] runs, kept apart so the query-plan test
/// asserts against the exact SQL. `+account` keeps the planner off the
/// account indexes, which walk the whole account where `messages_message_id`
/// answers from a row or two.
fn find_by_message_id_sql() -> String {
    let columns = row_columns();
    format!(
        "SELECT {columns} FROM messages
         WHERE +account = ?1 AND message_id IN (?2, '<' || ?2 || '>')
         ORDER BY mailbox ASC, uid ASC, id ASC"
    )
}

/// The rows an account holds for one `Message-ID`, in `(mailbox, uid)` order.
///
/// This is the store-side replacement for the `message_id_index` the TUI used
/// to build by walking every mailbox directory at startup: the same question,
/// answered by the non-unique `messages_message_id` index at the moment it is
/// asked. More than one row is normal and not an error, because the same
/// message can sit in several mailboxes (a copy, an archived original).
///
/// Ingest stores the header verbatim, so one message can sit under `<key>` in
/// one row and under the bare `key` in another; `message_id` is asked in both
/// forms whichever it is given in, and every copy comes back once, ordered by
/// mailbox, UID and row id (PERSO-247).
pub fn find_by_message_id(
    store: &Store,
    account: &str,
    message_id: &str,
) -> Result<Vec<MessageRow>> {
    let mut stmt = store.conn().prepare_cached(&find_by_message_id_sql())?;
    let key = crate::selector::message_key(message_id);
    let rows = stmt.query_map((account, key), row_from_sql)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.context("reading a message row")?);
    }
    Ok(out)
}

/// The [`Twins`](crate::selector::Twins) among `rows`, asked of the store
/// rather than of the rows (PERSO-244): which of them share their mailbox
/// with another row under the same `Message-ID`, whether or not that row is
/// among `rows`.
///
/// For a listing that holds part of a mailbox (a page, search hits, a
/// conversation folded to one copy per `Message-ID`), where a copy's twin can
/// be left out of the rows while still making its canonical selector name
/// two. One probe of `messages_message_id` per distinct pair, so the cost is
/// the listing's length, not the mailbox's; a caller holding the whole
/// mailbox asks [`Twins::among`](crate::selector::Twins::among) instead.
///
/// The probe is [`TWINS_SQL`], pinned to `messages_message_id`
/// (`the_twins_probe_is_served_by_the_message_id_index`).
pub fn twins_of<'r>(
    store: &Store,
    account: &str,
    rows: impl IntoIterator<Item = &'r MessageRow>,
) -> Result<crate::selector::Twins> {
    let mut twins = crate::selector::Twins::default();
    let mut asked: HashSet<(&str, &str)> = HashSet::new();
    let mut stmt = store.conn().prepare_cached(TWINS_SQL)?;
    for row in rows {
        let key = crate::selector::message_key(&row.message_id);
        if !asked.insert((&row.mailbox, key)) {
            continue;
        }
        let shared: bool = stmt
            .query_row((key, account, &row.mailbox), |r| r.get(0))
            .with_context(|| format!("counting the copies of {}", row.message_id))?;
        if shared {
            twins.insert(&row.mailbox, &row.message_id);
        }
    }
    Ok(twins)
}

/// Whether a mailbox holds more than one row under a `Message-ID`: the probe of
/// [`twins_of`]. `?1` is the identifier without angle brackets, and a row
/// counts whichever of the two forms it stores, since ingest keeps the header
/// verbatim and two copies of one message can differ there (PERSO-247).
///
/// Pinned to `messages_message_id`: left to itself, SQLite takes
/// `messages_list` for the two equalities on `account` and `mailbox`, which
/// walks the whole mailbox per probe and made a 10 000-row page of a 50 000-row
/// mailbox take minutes, where the `Message-ID` lookup answers from a row or
/// two. `INDEXED BY` fails at prepare time rather than fall back.
const TWINS_SQL: &str = "SELECT COUNT(*) > 1 FROM messages INDEXED BY messages_message_id \
     WHERE message_id IN (?1, '<' || ?1 || '>') AND account = ?2 AND mailbox = ?3";

/// The `In-Reply-To` and `References` header values one message carried, as
/// ingest stored them, or `None` when the account holds no row for it
/// (PERSO-137).
///
/// What a reply to that message needs to write its own `References`. Every
/// copy of one `Message-ID` carries the same headers, so the first row with
/// either value set answers for all of them.
pub fn threading_headers_of(
    store: &Store,
    account: &str,
    message_id: &str,
) -> Result<Option<(Option<String>, Option<String>)>> {
    store
        .cached_row(
            "SELECT in_reply_to, references_ FROM messages
             WHERE +account = ?1 AND message_id IN (?2, '<' || ?2 || '>')
             ORDER BY (in_reply_to IS NULL AND references_ IS NULL), id
             LIMIT 1",
            (account, crate::selector::message_key(message_id)),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .context("reading a message's threading headers")
}

/// The conversation read [`thread_messages`] runs, kept apart so the
/// query-plan test asserts against the exact SQL.
fn thread_messages_sql() -> String {
    let columns = row_columns();
    format!(
        "SELECT {columns}, date_sort FROM messages
         WHERE account = ?1 AND thread_id = ?2 AND mailbox <> '{DRAFTS_KEY}'
         ORDER BY date_sort ASC, id ASC"
    )
}

/// Every message of one conversation, oldest first (#0008).
///
/// The thread is the set of rows ingest gave the same `thread_id`, which is
/// the `Message-ID` of the root the `In-Reply-To` / `References` chain
/// resolved to (see [`crate::ingest`]). The assignment is done once at ingest
/// and read straight off the `messages_thread` index
/// ([`crate::store::schema::THREAD_INDEX`]) here; nothing is recomputed and no
/// headers are re-parsed on the read path.
///
/// The same message can sit in several mailboxes (an inbox copy and its
/// archived original), so a `Message-ID` that appears more than once is
/// collapsed to a single conversation entry: the earliest row `id` wins, which
/// is the first copy ingest saw. That keeps the conversation one line per
/// logical message while still naming a concrete row to open.
///
/// Ordered by `date_sort ASC` with the row `id` as the tiebreaker, the reverse
/// of a mailbox listing: a conversation reads oldest to newest, the way a mail
/// client threads one.
pub fn thread_messages(store: &Store, account: &str, thread_id: &str) -> Result<Vec<MessageRow>> {
    Ok(thread_messages_preferring(store, account, thread_id, None)?
        .into_iter()
        .map(|(row, _)| row)
        .collect())
}

/// [`thread_messages`], each row with its `date_sort` column, keeping the copy
/// in `prefer` of a `Message-ID` held more than once (#0142).
///
/// The conversation's order is the one [`thread_messages`] answers: a message
/// keeps the place its first copy took, and only which copy stands there
/// changes. With `prefer: None`, or a message with no copy in `prefer`, the
/// first copy stays, which is [`thread_messages`] exactly. The rows of the
/// `drafts` mailbox are no member, as in [`list_conversations`].
pub fn thread_messages_preferring(
    store: &Store,
    account: &str,
    thread_id: &str,
    prefer: Option<&str>,
) -> Result<Vec<DatedRow>> {
    let mut stmt = store.conn().prepare_cached(&thread_messages_sql())?;
    let rows = stmt.query_map((account, thread_id), |row| {
        Ok((row_from_sql(row)?, row.get::<_, Option<i64>>(16)?))
    })?;
    let mut out: Vec<DatedRow> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let row = row.context("reading a message row")?;
        match at.get(&row.0.message_id) {
            None => {
                at.insert(row.0.message_id.clone(), out.len());
                out.push(row);
            }
            Some(&index) => {
                let preferred = |candidate: &MessageRow| Some(candidate.mailbox.as_str()) == prefer;
                if preferred(&row.0) && !preferred(&out[index].0) {
                    out[index] = row;
                }
            }
        }
    }
    Ok(out)
}

/// One row addressed by its synthetic id.
pub fn find_by_id(store: &Store, id: i64) -> Result<Option<MessageRow>> {
    let columns = row_columns();
    let sql = format!("SELECT {columns} FROM messages WHERE id = ?1");
    let row = store
        .cached_row(&sql, [id], row_from_sql)
        .optional()
        .context("reading a message row by id")?;
    Ok(row)
}

/// The Graph id a listing bound row `id` to (PERSO-245), `None` on an IMAP
/// row and on one no listing has bound since it was synced or moved.
pub fn graph_id(store: &Store, id: i64) -> Result<Option<String>> {
    let graph_id = store
        .cached_row("SELECT graph_id FROM messages WHERE id = ?1", [id], |row| {
            row.get::<_, Option<String>>(0)
        })
        .optional()
        .context("reading a message's Graph id")?;
    Ok(graph_id.flatten())
}

/// The `Message-ID` of row `id`, `None` for a row without one.
pub fn message_id(store: &Store, id: i64) -> Result<Option<String>> {
    let message_id = store
        .cached_row(
            "SELECT message_id FROM messages WHERE id = ?1",
            [id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .context("reading a message's Message-ID")?;
    Ok(message_id
        .flatten()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty()))
}

/// The row id of one message addressed the way a client holds it: the account,
/// the mailbox it was listed in and its UID.
///
/// `(account, mailbox, uid)` is the store's own `UNIQUE` key, and the mailbox is
/// taken literally rather than resolved through the account's configured roles:
/// a message in a mailbox the configuration no longer lists is still a message
/// the store holds.
pub fn find_row_by_uid(
    store: &Store,
    account: &str,
    mailbox: &str,
    uid: i64,
) -> Result<Option<i64>> {
    let row = store
        .cached_row(
            "SELECT id FROM messages WHERE account = ?1 AND mailbox = ?2 AND uid = ?3",
            rusqlite::params![account, mailbox, uid],
            |row| row.get(0),
        )
        .optional()
        .context("reading a message row by uid")?;
    Ok(row)
}

/// One attachment of a message: the name it was sent under and its byte length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentRow {
    pub name: String,
    pub size: u64,
    pub hash: String,
    /// Whether ingest marked it an inline image of the body
    /// (`message_blobs.is_inline`, PERSO-165): a signature logo, a pasted
    /// screenshot, a photo the body shows by `cid:` URL. A reference no build
    /// has classified yet reads `false`.
    pub inline: bool,
}

/// The user-facing attachments of one message, in ingest order.
///
/// The iMIP sidecar is excluded: ingest stores it as an attachment blob so the
/// read path can find an invite without re-walking the MIME tree, but the
/// pre-store build never listed it as an attachment either, and surfacing it
/// as one would be a visible change rather than a storage detail. Use
/// [`is_invite`] for that bit.
///
/// The body's inline images (`message_blobs.is_inline`, PERSO-165) are
/// listed too, each carrying [`AttachmentRow::inline`]: an Outlook
/// signature's `image001.png` is part of the body rather than a file the
/// sender attached, but an iPhone photo or a pasted screenshot is sent the
/// same way and has to stay reachable for saving, opening and hooks. The
/// readers show the inline ones in their own group; the forward and the
/// paperclip leave them out. The position in this list is the `part` index
/// the daemon addresses an attachment by, so it covers every row in stored
/// order and does not move when the backfill classifies a row.
pub fn attachments_for(store: &Store, message_row: i64) -> Result<Vec<AttachmentRow>> {
    Ok(attachment_rows(store, message_row)?
        .into_iter()
        .map(|(row, _)| row)
        .collect())
}

/// Every attachment reference of one message but the iMIP sidecar, in ingest
/// order, with its `is_inline` column.
fn attachment_rows(store: &Store, message_row: i64) -> Result<Vec<(AttachmentRow, Option<bool>)>> {
    let mut stmt = store.conn().prepare_cached(
        "SELECT filename, size, hash, is_inline FROM message_blobs
         WHERE message_row = ?1 AND kind = 'attachment'
         ORDER BY ordinal ASC",
    )?;
    let rows = stmt.query_map([message_row], |row| {
        Ok((
            row.get::<_, Option<String>>(0)?,
            row.get::<_, Option<i64>>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Option<i64>>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (name, size, hash, inline) = row.context("reading an attachment reference")?;
        let Some(name) = name else { continue };
        if name == CALENDAR_SIDECAR_NAME {
            continue;
        }
        let inline = inline.map(|v| v != 0);
        out.push((
            AttachmentRow {
                name,
                size: size.unwrap_or(0).max(0) as u64,
                hash,
                inline: inline == Some(true),
            },
            inline,
        ));
    }
    Ok(out)
}

/// One inline reference of a message as the store lists it: the attachment
/// blob the markup shows by `cid:` (PERSO-165).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineReference {
    pub filename: Option<String>,
    pub hash: String,
    pub content_id: String,
    pub size: Option<i64>,
}

/// The inline references of one message in their stored order, or `None` when
/// a reference has not been classified yet and the caller must fall back on
/// the raw message (PERSO-165).
///
/// What lets the renderer show the inline images of a Graph row, which has no
/// raw message to re-parse: every reference ingest marked `is_inline` carries
/// its `Content-ID`, and its bytes are the part's ([`inline_images_of`]).
///
/// Two queries and no blob: what [`inline_images_of`] reads is a function of
/// this list, which is what lets the daemon keep a rendition with its images
/// embedded and check it against the store on the next request.
pub fn inline_references(store: &Store, message_row: i64) -> Result<Option<Vec<InlineReference>>> {
    let unclassified: bool = store.cached_row(
        "SELECT EXISTS (SELECT 1 FROM message_blobs
                        WHERE message_row = ?1 AND kind = 'attachment' AND is_inline IS NULL
                          AND filename IS NOT ?2)",
        rusqlite::params![message_row, CALENDAR_SIDECAR_NAME],
        |row| row.get(0),
    )?;
    if unclassified {
        return Ok(None);
    }
    let mut stmt = store.conn().prepare_cached(
        "SELECT filename, hash, content_id, size FROM message_blobs
         WHERE message_row = ?1 AND kind = 'attachment' AND is_inline = 1
           AND content_id IS NOT NULL
         ORDER BY ordinal ASC",
    )?;
    let rows = stmt.query_map([message_row], |row| {
        Ok(InlineReference {
            filename: row.get(0)?,
            hash: row.get(1)?,
            content_id: row.get(2)?,
            size: row.get(3)?,
        })
    })?;
    let mut references = Vec::new();
    for row in rows {
        references.push(row.context("reading an inline reference")?);
    }
    Ok(Some(references))
}

/// The inline images `references` name, out of their blobs, with the hashes
/// read and whether every blob it went to could be read.
///
/// The media type is the blob's own ([`crate::parse::image_media_type`], the
/// test ingest marked it by), and a blob above
/// [`crate::parse::MAX_INLINE_IMAGE_BYTES`] or one that cannot be read is left
/// out, as the raw path leaves it out. `false` means the answer stands for a
/// file that is missing now, which a repair can write back under its hash.
pub fn inline_images_of(
    blobs: &BlobStore,
    message_row: i64,
    references: &[InlineReference],
) -> (Vec<crate::parse::InlineImage>, Vec<String>, bool) {
    let mut images = Vec::new();
    let mut hashes = Vec::new();
    let mut readable = true;
    for reference in references {
        if reference.size.unwrap_or(0) as u64 > crate::parse::MAX_INLINE_IMAGE_BYTES as u64 {
            continue;
        }
        let Some(content) = read_blob(blobs, message_row, &reference.hash) else {
            readable = false;
            continue;
        };
        let filename = reference.filename.clone().unwrap_or_default();
        let Some(media_type) = crate::parse::image_media_type(&filename, &content) else {
            continue;
        };
        hashes.push(reference.hash.clone());
        images.push(crate::parse::InlineImage {
            filename,
            content_id: reference.content_id.clone(),
            media_type: media_type.to_string(),
            content,
        });
    }
    (images, hashes, readable)
}

/// Every invite of one account: the row plus the hash of its ics blob.
///
/// This is the agenda's and the reconciler's source (#0038 scope item 6). It
/// replaced a walk of every `.md` under the account root, so the shape is
/// deliberately the whole account in one query: an invite is a rare row, and
/// both callers need every mailbox at once to collapse the Inbox / Sent /
/// Archive copies of one event into a single agenda row.
///
/// Ordered by `(mailbox, uid)`, which is the identity tiebreak both callers
/// use once sequence and `DTSTAMP` have tied, so the result is stable across
/// runs without a sort at the call site.
pub fn list_invites(store: &Store, account: &str) -> Result<Vec<(MessageRow, String)>> {
    let columns = row_columns();
    let sql = format!(
        "SELECT {columns}, b.hash FROM messages
         JOIN message_blobs b ON b.message_row = messages.id
         WHERE account = ?1 AND b.kind = 'attachment' AND b.filename = ?2
         ORDER BY mailbox ASC, uid ASC"
    );
    let mut stmt = store.conn().prepare_cached(&sql)?;
    let rows = stmt.query_map((account, CALENDAR_SIDECAR_NAME), |row| {
        Ok((row_from_sql(row)?, row.get::<_, String>(16)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.context("reading an invite row")?);
    }
    Ok(out)
}

/// The raw ics bytes of one message, or `None` when it carries no iMIP
/// payload (or the blob is unreadable, which is logged).
///
/// One row, one blob: this is what the preview pane calls for the message
/// under the cursor, so the event card is paid for by the message on screen
/// and not by the mailbox behind it.
pub fn load_invite_ics(store: &Store, blobs: &BlobStore, message_row: i64) -> Option<Vec<u8>> {
    let hash: String = store
        .cached_row(
            "SELECT hash FROM message_blobs
             WHERE message_row = ?1 AND kind = 'attachment' AND filename = ?2",
            rusqlite::params![message_row, CALENDAR_SIDECAR_NAME],
            |row| row.get(0),
        )
        .optional()
        .unwrap_or_else(|e| {
            warn!("[store] reading the ics hash of message {message_row}: {e:#}");
            None
        })?;
    read_blob(blobs, message_row, &hash)
}

/// The hash of a message's first blob of `kind` (`html`, `raw`, `body`, ...),
/// or `None` when it has none.
///
/// The lookup [`load_html`] and [`load_raw`] make, exposed for a caller that
/// needs the *identity* of the blob a read went through rather than its bytes:
/// the daemon pins the hashes a materialisation read against the retention
/// sweep, and cannot pin what it cannot name.
pub fn blob_hash_of_kind(store: &Store, message_row: i64, kind: &str) -> Option<String> {
    store
        .cached_row(
            "SELECT hash FROM message_blobs
             WHERE message_row = ?1 AND kind = ?2 ORDER BY ordinal LIMIT 1",
            rusqlite::params![message_row, kind],
            |row| row.get(0),
        )
        .optional()
        .unwrap_or_else(|e| {
            warn!("[store] reading the {kind} hash of message {message_row}: {e:#}");
            None
        })
}

/// Read one blob by its hash string, degrading to `None` with a log line.
pub fn read_blob(blobs: &BlobStore, message_row: i64, hash: &str) -> Option<Vec<u8>> {
    let hash = match BlobHash::parse(hash) {
        Ok(h) => h,
        Err(e) => {
            warn!("[store] message {message_row}: {e:#}");
            return None;
        }
    };
    match blobs.read(&hash) {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            warn!("[store] message {message_row}: blob unreadable: {e:#}");
            None
        }
    }
}

/// Materialise one message's attachments into `dest`, returning the files
/// written.
///
/// Attachments are blobs in the account's content-addressed store (#0037), so
/// this is the one place that turns them back into files: `mp attachment save`, `mp attachment open`
/// and the forward path that needs real paths in a draft's `attachments:`
/// list (through [`materialise_forward_attachments`], which leaves the body's
/// inline images out) all come through here.
///
/// A missing blob is an error rather than a skipped file: a forward that
/// silently dropped an attachment would be a worse answer than one that says
/// which blob is gone.
///
/// The stored filename is sanitised again here rather than trusted. Ingest
/// sanitises what it parses out of a MIME part, so a `../` in a
/// Content-Disposition never reaches the column, but this is the seam that
/// turns a stored name into a path, and a write seam that depends on an
/// upstream guarantee is one migration away from writing outside `dest`.
/// Two attachments sharing a name are disambiguated with the `_1` rule
/// [`crate::parse::save_attachment`] uses, so the second no longer
/// overwrites the first.
pub fn materialise_attachments(
    store: &Store,
    blobs: &BlobStore,
    row_id: i64,
    dest: &Path,
) -> Result<Vec<PathBuf>> {
    write_attachments(blobs, row_id, attachments_for(store, row_id)?, dest)
}

/// Materialise the attachments a forward carries: every attachment except the
/// image parts the HTML body references by `cid:` URL.
///
/// Those parts are the body's inline graphics, typically an Outlook
/// signature's `image001.png` / `image002.png`, and ingest lists them as
/// attachments because they are MIME parts with a filename. A forward that
/// copied them into `attachments:` sent the recipient a stack of logos beside
/// the one real PDF. An image the HTML does not point at (an attached photo)
/// stays.
///
/// Since PERSO-165 ingest marks those parts (`message_blobs.is_inline`) for
/// both backends, so the forward leaves out every row [`attachments_for`]
/// flags [`AttachmentRow::inline`] and a Graph row forwards only its real
/// attachments too.
///
/// A row an older build stored has unmarked references until the backfill
/// reaches it, and for those the raw message is re-parsed, as before the
/// mark: the match is by content hash, not by filename, so a real attachment
/// that happens to share a logo's name is not dropped, and it is a multiset
/// match, so a logo whose exact bytes are also attached a second time drops
/// only one copy. With no raw message (an unmarked Graph row) or no HTML
/// body there is nothing to decide by, and every attachment is kept.
pub fn materialise_forward_attachments(
    store: &Store,
    blobs: &BlobStore,
    row_id: i64,
    dest: &Path,
) -> Result<Vec<PathBuf>> {
    let rows = attachment_rows(store, row_id)?;
    let unclassified = rows.iter().any(|(_, inline)| inline.is_none());
    let mut attachments: Vec<AttachmentRow> = rows
        .into_iter()
        .filter(|(_, inline)| *inline != Some(true))
        .map(|(row, _)| row)
        .collect();
    if !unclassified {
        return write_attachments(blobs, row_id, attachments, dest);
    }
    let mut inline: HashMap<String, usize> = HashMap::new();
    if let (Some(raw), Some(html)) = (
        load_raw(store, blobs, row_id),
        load_html(store, blobs, row_id),
    ) {
        for content in crate::parse::cid_referenced_image_contents(&raw, &html) {
            *inline
                .entry(BlobHash::of(&content).as_str().to_string())
                .or_default() += 1;
        }
    }
    attachments.retain(|att| match inline.get_mut(&att.hash) {
        Some(left) if *left > 0 => {
            *left -= 1;
            false
        }
        _ => true,
    });
    write_attachments(blobs, row_id, attachments, dest)
}

/// Write `attachments` of `row_id` into `dest`, the shared tail of
/// [`materialise_attachments`] and [`materialise_forward_attachments`].
fn write_attachments(
    blobs: &BlobStore,
    row_id: i64,
    attachments: Vec<AttachmentRow>,
    dest: &Path,
) -> Result<Vec<PathBuf>> {
    crate::config::create_private_dir_all(dest)
        .with_context(|| format!("creating {}", dest.display()))?;
    let mut written = Vec::new();
    let mut used: Vec<String> = Vec::new();
    for att in attachments {
        let Some(bytes) = read_blob(blobs, row_id, &att.hash) else {
            return Err(anyhow!(
                "the blob for attachment {} is missing or unreadable",
                att.name
            ));
        };
        let name =
            crate::parse::unique_in(crate::parse::sanitize_attachment_filename(&att.name), &used);
        let out = dest.join(&name);
        used.push(name);
        std::fs::write(&out, &bytes).with_context(|| format!("writing {}", out.display()))?;
        written.push(out);
    }
    Ok(written)
}

/// The body of one message, or `None` when the row itself is gone.
///
/// `Some("")` and `None` are different answers: the first is a row whose body
/// blob is unreadable (evicted, or never written), the second is a reference
/// to a row that no longer exists, which is a caller-side staleness bug rather
/// than a storage state.
pub fn load_body(store: &Store, blobs: &BlobStore, id: i64) -> Option<String> {
    let hash: Option<String> = store
        .cached_row(
            "SELECT body_blob FROM messages WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()
        .unwrap_or_else(|e| {
            warn!("[store] reading the body hash of message {id}: {e:#}");
            None
        })?;
    Some(blob_text(blobs, id, hash.as_deref()))
}

/// The HTML rendition of one message, or `None` when it has none.
///
/// This is what the quoted companion of a reply or a forward is built from:
/// the pre-store build wrote a `.html` file beside every received `.md` and
/// `mp draft reply` copied it, so without this the store build would send a
/// plain-text-only quote where the file build sent the sender's own markup.
///
/// Two shapes carry it, because ingest stores whichever it was given: the
/// Graph path has no RFC822 and writes an `html` blob of its own, the IMAP
/// path writes the raw message and the HTML part lives inside it. The blob is
/// preferred because it needs no parse; the raw is parsed only when there is
/// no blob, and only for the one message being replied to.
pub fn load_html(store: &Store, blobs: &BlobStore, message_row: i64) -> Option<String> {
    let html = blob_hash_of_kind(store, message_row, "html");
    let raw = blob_hash_of_kind(store, message_row, "raw");
    html_of(blobs, message_row, html.as_deref(), raw.as_deref())
}

/// [`load_html`] from the row's `html` and `raw` blob hashes, for a caller
/// that looked them up already.
///
/// Only the HTML part of the raw message is taken out of it
/// ([`crate::parse::html_body_of`]): the attachments, the calendar part and
/// the plain text of the whole parse are not wanted here, and on a message
/// with attachments they are most of its cost.
pub fn html_of(
    blobs: &BlobStore,
    message_row: i64,
    html: Option<&str>,
    raw: Option<&str>,
) -> Option<String> {
    html_of_read(blobs, message_row, html, raw).0
}

/// [`html_of`], with whether every blob it named could be read.
///
/// `false` means the answer stands for a file that is missing now, not for
/// the message: a repair that writes the file back under the same hash
/// changes it, so a caller that keeps answers by hash must not keep this one.
pub fn html_of_read(
    blobs: &BlobStore,
    message_row: i64,
    html: Option<&str>,
    raw: Option<&str>,
) -> (Option<String>, bool) {
    let mut readable = true;
    if let Some(hash) = html {
        match read_blob(blobs, message_row, hash) {
            Some(bytes) => return (Some(String::from_utf8_lossy(&bytes).into_owned()), true),
            None => readable = false,
        }
    }
    let Some(hash) = raw else {
        return (None, readable);
    };
    match read_blob(blobs, message_row, hash) {
        Some(raw) => (crate::parse::html_body_of(&raw), readable),
        None => (None, false),
    }
}

/// The raw RFC822 bytes of one message, or `None` when it has none.
///
/// Only the IMAP path stores them: a Graph row has no RFC822 at all (#0042),
/// so a caller that needs the MIME tree, like the `b` / `tb` browser
/// rendition's inline-image scan, gets `None` there and must degrade rather
/// than guess.
pub fn load_raw(store: &Store, blobs: &BlobStore, message_row: i64) -> Option<Vec<u8>> {
    let hash: Option<String> = store
        .cached_row(
            "SELECT hash FROM message_blobs
             WHERE message_row = ?1 AND kind = 'raw' ORDER BY ordinal LIMIT 1",
            [message_row],
            |row| row.get(0),
        )
        .optional()
        .unwrap_or_else(|e| {
            warn!("[store] reading the raw hash of message {message_row}: {e:#}");
            None
        })?;
    read_blob(blobs, message_row, hash.as_deref()?)
}

/// Whether the row's body blob is gone: no hash recorded, or a hash whose file
/// cannot be read, which is what the retention sweep leaves behind.
///
/// The question [`load_body`] cannot answer, since it reads both a gone body
/// and a body sent empty as `Some("")`.
pub fn body_is_missing(blobs: &BlobStore, row: &MessageRow) -> bool {
    row.body_blob
        .as_deref()
        .and_then(|hash| read_blob(blobs, row.id, hash))
        .is_none()
}

/// The plain-text body of one message re-derived from the blobs the
/// retention sweep never evicts (PERSO-205), or `None` when the row holds
/// neither readable.
///
/// An IMAP row keeps its raw message, parsed here as the sync parses it; a
/// Graph row with an HTML body keeps that HTML, flattened as the Graph
/// download flattens it. Either way the text is the one ingest stored, so it
/// hashes to the row's own `body_blob`.
pub fn rederive_body(store: &Store, blobs: &BlobStore, message_row: i64) -> Option<String> {
    load_raw(store, blobs, message_row)
        .and_then(|raw| crate::parse::parse_rfc822_to_fetched_email(&raw))
        .map(|email| email.body_text)
        .or_else(|| {
            let hash = blob_hash_of_kind(store, message_row, "html")?;
            let html = read_blob(blobs, message_row, &hash)?;
            Some(crate::parse::html_to_plain(&String::from_utf8_lossy(&html)))
        })
}

/// Read one body blob as text, degrading to the empty string.
///
/// A blob that cannot be read is reported as an empty body and logged, not
/// propagated: the retention sweep is allowed to evict a body, and one evicted
/// body must not blank the whole mailbox list.
fn blob_text(blobs: &BlobStore, id: i64, hash: Option<&str>) -> String {
    hash.and_then(|h| read_blob(blobs, id, h))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// The Markdown rendition (#0075)
// ---------------------------------------------------------------------------

/// The frontmatter of a message rendered back to Markdown.
///
/// The key names and their order are the file era's: this is what ingest
/// wrote at the head of every received `.md` before #0037 deleted the files.
/// Three keys differ. `answered` and `forwarded` are new, because the axis they
/// belong to did not exist when the files did (#TKT-0051), and `mailbox`
/// replaces the file era's `status:`, which named the directory a message sat
/// in and is now the store's mailbox key.
#[derive(Debug, serde::Serialize)]
struct ViewFrontmatter {
    from: String,
    to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cc: Option<String>,
    subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    mailbox: String,
    read: bool,
    answered: bool,
    forwarded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    attachments: Option<Vec<String>>,
}

/// A stored header value with the empty string read as absent.
///
/// The rule `mp util dump-mailbox` applies to the same columns: ingest writes
/// whatever the parser produced, and an absent header arrives as an empty
/// string rather than as SQL `NULL`, while the file era could only ever write
/// the key or omit it.
fn present(value: Option<&str>) -> Option<String> {
    value.filter(|v| !v.is_empty()).map(str::to_string)
}

/// One stored message rendered as Markdown with YAML frontmatter (#0075).
///
/// A rendition, like the browser `.html` and the invite `.ics` the TUI already
/// materialises: the store is the source of truth and nothing reads this back.
/// That is what lets it be handed to `$EDITOR` as a read-only file rather than
/// as something a user could save into.
///
/// The body is the stored plain text, which is either the sender's own
/// `text/plain` or the `html_to_plain` of their markup, exactly as the preview
/// pane shows it. An evicted body renders as an empty one, for the same reason
/// [`load_body`] degrades rather than fails.
pub fn render_markdown(store: &Store, blobs: &BlobStore, row: &MessageRow) -> String {
    let flags = row.flags();
    let attachments: Vec<String> = attachments_for(store, row.id)
        .unwrap_or_else(|e| {
            warn!("[store] attachments of message {}: {e:#}", row.id);
            Vec::new()
        })
        .into_iter()
        .map(|att| att.name)
        .collect();

    let frontmatter = ViewFrontmatter {
        from: row.from.clone().unwrap_or_default(),
        to: row.to.clone().unwrap_or_default(),
        cc: present(row.cc.as_deref()),
        subject: row.subject.clone().unwrap_or_default(),
        date: present(row.date_display.as_deref()),
        message_id: present(Some(row.message_id.as_str())),
        mailbox: row.mailbox.clone(),
        read: flags.seen,
        answered: flags.answered,
        forwarded: flags.forwarded,
        attachments: (!attachments.is_empty()).then_some(attachments),
    };
    view_markdown(
        &frontmatter,
        &load_body(store, blobs, row.id).unwrap_or_default(),
    )
}

/// [`render_markdown`] of a message the store holds no row for: a
/// server-search hit, parsed from the server's copy, found in `mailbox`.
///
/// The same frontmatter and body a stored row of `mailbox` would render, so
/// the read-only view of a hit reads like the one of the row a fetch of it
/// would land as.
pub fn render_fetched_markdown(email: &crate::parse::FetchedEmail, mailbox: &str) -> String {
    let attachments: Vec<String> = email
        .attachments
        .iter()
        .map(|att| att.filename.clone())
        .collect();
    let frontmatter = ViewFrontmatter {
        from: email.from.clone(),
        to: email.to.clone(),
        cc: present(email.cc.as_deref()),
        subject: email.subject.clone(),
        date: present(Some(email.date.as_str())),
        message_id: present(email.message_id.as_deref()),
        mailbox: mailbox.to_string(),
        read: email.flags.seen,
        answered: email.flags.answered,
        forwarded: email.flags.forwarded,
        attachments: (!attachments.is_empty()).then_some(attachments),
    };
    view_markdown(&frontmatter, &email.body_text)
}

/// The read-only view's text: the frontmatter fenced, a blank line, the body
/// as a reader sees it ([`mp_core::body::for_reading`], PERSO-291), and a
/// final newline.
fn view_markdown(frontmatter: &ViewFrontmatter, body: &str) -> String {
    let body = mp_core::body::for_reading(body);
    // A struct of owned strings and bools has no serialization failure mode;
    // `dump::to_ndjson` leans on the same fact.
    let yaml = serde_yaml::to_string(frontmatter).expect("the view frontmatter serializes");

    // serde_yaml 0.9 emits no document markers, so the fences are added here,
    // which is what the file-era writer did too.
    let mut out = format!("---\n{yaml}---\n\n{body}");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::{ingest_message, IngestInput};
    use crate::parse::FetchedEmail;
    use tempfile::TempDir;

    /// A store plus its blob store, both under one temp directory.
    struct Fixture {
        _dir: TempDir,
        store: Store,
        blobs: BlobStore,
    }

    fn fixture() -> Fixture {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        Fixture {
            _dir: dir,
            store,
            blobs,
        }
    }

    fn email(subject: &str, date: &str) -> FetchedEmail {
        FetchedEmail {
            from: "Ada Lovelace <ada@example.com>".into(),
            to: "b@example.com".into(),
            cc: None,
            reply_to: None,
            bcc: None,
            subject: subject.into(),
            date: date.into(),
            body_text: format!("body of {subject}"),
            html_body: None,
            has_attachments: false,
            server_has_attachments: None,
            message_id: Some(format!("<{subject}@example.com>")),
            attachments: Vec::new(),
            flags: Default::default(),
            calendar_ics: None,
            event: None,
        }
    }

    /// Ingest one message through the real ingest API, so the fixture rows are
    /// exactly the rows the sync path writes.
    fn ingest(fx: &Fixture, mailbox: &str, uid: i64, email: &FetchedEmail) -> i64 {
        ingest_message(
            &fx.store,
            &fx.blobs,
            &IngestInput {
                account: "alice",
                mailbox,
                uid,
                email,
                raw: None,
            },
        )
        .unwrap()
        .row_id
    }

    #[test]
    fn a_mailbox_lists_newest_first() {
        let fx = fixture();
        ingest(
            &fx,
            "inbox",
            1,
            &email("older", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        ingest(
            &fx,
            "inbox",
            2,
            &email("newer", "Mon, 01 Jan 2024 17:00:00 +0000"),
        );
        ingest(
            &fx,
            "archive",
            3,
            &email("elsewhere", "Mon, 01 Jan 2024 12:00:00 +0000"),
        );

        let rows = list_mailbox(&fx.store, "alice", "inbox").unwrap();
        let subjects: Vec<_> = rows.iter().map(|r| r.subject.clone().unwrap()).collect();
        assert_eq!(subjects, vec!["newer", "older"]);
    }

    /// Undated mail sorts last rather than disappearing, and two runs agree:
    /// the `id` tiebreaker makes the order total even when `date_sort` ties.
    #[test]
    fn ordering_is_total_and_undated_mail_sorts_last() {
        let fx = fixture();
        ingest(
            &fx,
            "inbox",
            1,
            &email("tie-a", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        ingest(
            &fx,
            "inbox",
            2,
            &email("tie-b", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        ingest(&fx, "inbox", 3, &email("undated", "not a date"));

        let first: Vec<_> = list_mailbox(&fx.store, "alice", "inbox")
            .unwrap()
            .into_iter()
            .map(|r| r.subject.unwrap())
            .collect();
        let second: Vec<_> = list_mailbox(&fx.store, "alice", "inbox")
            .unwrap()
            .into_iter()
            .map(|r| r.subject.unwrap())
            .collect();
        assert_eq!(first, second, "the order must not vary between runs");
        assert_eq!(first, vec!["tie-b", "tie-a", "undated"]);
    }

    #[test]
    fn counts_group_by_mailbox_and_omit_empty_ones() {
        let fx = fixture();
        ingest(
            &fx,
            "inbox",
            1,
            &email("a", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        ingest(
            &fx,
            "inbox",
            2,
            &email("b", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        ingest(
            &fx,
            "archive",
            1,
            &email("c", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );

        let counts = mailbox_counts(&fx.store, "alice").unwrap();
        assert_eq!(counts.get("inbox"), Some(&2));
        assert_eq!(counts.get("archive"), Some(&1));
        assert_eq!(counts.get("sent"), None, "an empty mailbox has no row");
        assert!(mailbox_counts(&fx.store, "nobody").unwrap().is_empty());
    }

    /// The grouped counts with the read flag: one query answers both numbers,
    /// and its unread test is `MessageRow::is_read`'s, token by token, so a
    /// flag string that merely contains the letters of `\Seen` does not count
    /// as read.
    #[test]
    fn read_counts_group_totals_and_unread_together() {
        let fx = fixture();
        let mut seen = email("a", "Mon, 01 Jan 2024 09:00:00 +0000");
        seen.flags = MessageFlags::seen(true);
        ingest(&fx, "inbox", 1, &seen);
        ingest(
            &fx,
            "inbox",
            2,
            &email("b", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        ingest(
            &fx,
            "inbox",
            3,
            &email("c", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        let mut flagged = email("d", "Mon, 01 Jan 2024 09:00:00 +0000");
        flagged.flags = MessageFlags {
            seen: true,
            flagged: true,
            ..Default::default()
        };
        ingest(&fx, "archive", 1, &flagged);

        let counts = mailbox_read_counts(&fx.store, "alice").unwrap();
        assert_eq!(
            counts.get("inbox"),
            Some(&MailboxReadCounts {
                total: 3,
                unread: 2
            })
        );
        assert_eq!(
            counts.get("archive"),
            Some(&MailboxReadCounts {
                total: 1,
                unread: 0
            }),
            "`\\Seen` beside another flag is still read"
        );
        assert_eq!(counts.get("sent"), None, "an empty mailbox has no row");
        assert!(mailbox_read_counts(&fx.store, "nobody").unwrap().is_empty());

        // The totals are `mailbox_counts`', which is what lets one query stand
        // in for both, and the unread half agrees with the row-by-row answer
        // the daemon used to compute.
        let totals = mailbox_counts(&fx.store, "alice").unwrap();
        for (mailbox, count) in &totals {
            assert_eq!(counts.get(mailbox).map(|c| c.total), Some(*count));
        }
        let rows = list_account(&fx.store, "alice").unwrap();
        for (mailbox, count) in &counts {
            assert_eq!(
                rows.iter()
                    .filter(|row| &row.mailbox == mailbox && !row.is_read())
                    .count(),
                count.unread,
                "{mailbox}: the grouped unread count differs from the listed one"
            );
        }
    }
    /// The cross-mailbox lookup the deleted `build_message_id_index` startup
    /// walk used to answer. The same message in two mailboxes is two rows, and
    /// both come back.
    #[test]
    fn a_message_id_resolves_across_mailboxes() {
        let fx = fixture();
        let mut e = email("copy", "Mon, 01 Jan 2024 09:00:00 +0000");
        e.message_id = Some("<shared@example.com>".into());
        ingest(&fx, "inbox", 1, &e);
        ingest(&fx, "archive", 7, &e);

        let hits = find_by_message_id(&fx.store, "alice", "<shared@example.com>").unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].mailbox, "archive");
        assert_eq!(hits[1].mailbox, "inbox");
        assert!(find_by_message_id(&fx.store, "alice", "<nope@x>")
            .unwrap()
            .is_empty());
    }

    /// PERSO-247: a `Message-ID` asked in either bracketing finds every copy,
    /// stored with angle brackets or without, and so do its threading
    /// headers.
    #[test]
    fn a_message_id_resolves_in_either_bracketing() {
        let fx = fixture();
        let mut e = email("copy", "Mon, 01 Jan 2024 09:00:00 +0000");
        e.message_id = Some("<shared@example.com>".into());
        ingest(&fx, "inbox", 1, &e);
        ingest(&fx, "archive", 7, &e);
        fx.store
            .conn()
            .execute(
                "UPDATE messages SET message_id = 'shared@example.com' WHERE mailbox = 'archive'",
                [],
            )
            .unwrap();

        for asked in ["<shared@example.com>", "shared@example.com"] {
            let hits = find_by_message_id(&fx.store, "alice", asked).unwrap();
            let mailboxes: Vec<&str> = hits.iter().map(|row| row.mailbox.as_str()).collect();
            assert_eq!(mailboxes, ["archive", "inbox"], "{asked}");
        }
        fx.store
            .conn()
            .execute("DELETE FROM messages WHERE mailbox = 'inbox'", [])
            .unwrap();
        assert!(
            threading_headers_of(&fx.store, "alice", "<shared@example.com>")
                .unwrap()
                .is_some(),
            "the bare copy answers the bracketed form"
        );

        let plan: Vec<String> = fx
            .store
            .conn()
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {}",
                super::find_by_message_id_sql()
            ))
            .unwrap()
            .query_map(("alice", "shared@example.com"), |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let plan = plan.join("\n");
        assert!(
            plan.contains("messages_message_id"),
            "the lookup must use the Message-ID index, got:\n{plan}"
        );
    }

    /// Ingest with raw bytes so `In-Reply-To` / `References` reach the thread
    /// resolver, the same way the sync path hands ingest the RFC822.
    fn ingest_raw(fx: &Fixture, mailbox: &str, uid: i64, email: &FetchedEmail, raw: &[u8]) -> i64 {
        ingest_message(
            &fx.store,
            &fx.blobs,
            &IngestInput {
                account: "alice",
                mailbox,
                uid,
                email,
                raw: Some(raw),
            },
        )
        .unwrap()
        .row_id
    }

    /// A reply joins its parent's thread, and the conversation reads oldest
    /// first regardless of the order the messages arrived (#0008).
    #[test]
    fn a_reply_shares_the_root_thread_oldest_first() {
        let fx = fixture();
        // Root arrives first; no In-Reply-To, so it roots its own thread.
        let root = email("root", "Mon, 01 Jan 2024 09:00:00 +0000");
        let root_id = ingest(&fx, "inbox", 1, &root);
        let thread = find_by_id(&fx.store, root_id)
            .unwrap()
            .unwrap()
            .thread_id
            .unwrap();
        assert_eq!(
            thread, "<root@example.com>",
            "a lone message roots its own thread"
        );

        // A reply points at the root through In-Reply-To in its raw headers.
        let reply = email("reply", "Mon, 01 Jan 2024 11:00:00 +0000");
        let raw = b"In-Reply-To: <root@example.com>\r\nMessage-ID: <reply@example.com>\r\n\r\nbody";
        ingest_raw(&fx, "inbox", 2, &reply, raw);

        let convo = thread_messages(&fx.store, "alice", &thread).unwrap();
        let subjects: Vec<_> = convo.iter().map(|r| r.subject.clone().unwrap()).collect();
        assert_eq!(subjects, vec!["root", "reply"], "oldest first");
    }

    /// The same logical message copied into a second mailbox is one
    /// conversation entry, not two: the dedup keeps the thread one line per
    /// Message-ID (#0008).
    #[test]
    fn a_thread_collapses_a_cross_mailbox_copy() {
        let fx = fixture();
        let root = email("root", "Mon, 01 Jan 2024 09:00:00 +0000");
        ingest(&fx, "inbox", 1, &root);
        // Archived copy of the very same message: same Message-ID, other box.
        ingest(&fx, "archive", 5, &root);

        let convo = thread_messages(&fx.store, "alice", "<root@example.com>").unwrap();
        assert_eq!(
            convo.len(),
            1,
            "a copy of one message is one conversation entry"
        );
    }

    #[test]
    fn bodies_come_back_from_the_blob_store() {
        let fx = fixture();
        ingest(
            &fx,
            "inbox",
            1,
            &email("hello", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        ingest(
            &fx,
            "inbox",
            2,
            &email("second", "Mon, 01 Jan 2024 10:00:00 +0000"),
        );
        let rows = list_mailbox(&fx.store, "alice", "inbox").unwrap();
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();

        assert_eq!(ids.len(), 2);
        for row in &rows {
            let expected = format!("body of {}", row.subject.as_deref().unwrap());
            assert_eq!(load_body(&fx.store, &fx.blobs, row.id).unwrap(), expected);
        }
    }

    /// The quoted companion of a reply or a forward comes from here, so both
    /// shapes ingest writes have to answer: the Graph path's own `html` blob
    /// and the IMAP path's raw message, whose HTML part is inside it.
    #[test]
    fn the_html_rendition_is_read_from_the_blob_or_from_the_raw_message() {
        let fx = fixture();

        // Graph shape: no RFC822, so ingest wrote an `html` blob.
        let mut graph = email("graph", "Mon, 01 Jan 2024 09:00:00 +0000");
        graph.html_body = Some("<p>markup the sender wrote</p>".to_string());
        let graph_id = ingest(&fx, "inbox", 1, &graph);
        assert_eq!(
            load_html(&fx.store, &fx.blobs, graph_id).as_deref(),
            Some("<p>markup the sender wrote</p>")
        );

        // IMAP shape: the raw message carries the HTML part.
        let raw = b"From: ada@example.com\r\nTo: b@example.com\r\nSubject: raw\r\n\
Message-ID: <raw@example.com>\r\nDate: Mon, 01 Jan 2024 10:00:00 +0000\r\n\
Content-Type: text/html; charset=utf-8\r\n\r\n<p>html inside the raw</p>\r\n";
        let raw_id = ingest_message(
            &fx.store,
            &fx.blobs,
            &IngestInput {
                account: "alice",
                mailbox: "inbox",
                uid: 2,
                email: &crate::parse::parse_rfc822_to_fetched_email(raw).unwrap(),
                raw: Some(raw),
            },
        )
        .unwrap()
        .row_id;
        let html = load_html(&fx.store, &fx.blobs, raw_id).expect("the raw message has html");
        assert!(html.contains("html inside the raw"), "{html}");

        // A plain-text message has none, and says so rather than inventing one.
        let plain_id = ingest(
            &fx,
            "inbox",
            3,
            &email("plain", "Mon, 01 Jan 2024 11:00:00 +0000"),
        );
        assert_eq!(load_html(&fx.store, &fx.blobs, plain_id), None);
    }

    /// A reference to a row that no longer exists is `None`, not an empty
    /// body: the caller is holding a stale id, which is a different problem
    /// from an evicted blob.
    #[test]
    fn a_missing_row_reads_back_as_none() {
        let fx = fixture();
        let id = ingest(
            &fx,
            "inbox",
            1,
            &email("x", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        assert_eq!(load_body(&fx.store, &fx.blobs, id + 999), None);
    }

    /// An unreadable body blob yields an empty body for that one row instead
    /// of failing the whole listing: retention is allowed to evict a body.
    #[test]
    fn an_unreadable_body_blob_does_not_blank_the_list() {
        let fx = fixture();
        let id = ingest(
            &fx,
            "inbox",
            1,
            &email("kept", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        fx.store
            .conn()
            .execute(
                "UPDATE messages SET body_blob = 'not-a-hash' WHERE id = ?1",
                [id],
            )
            .unwrap();

        assert_eq!(load_body(&fx.store, &fx.blobs, id).unwrap(), "");
        assert_eq!(
            list_mailbox(&fx.store, "alice", "inbox").unwrap().len(),
            1,
            "the listing itself is untouched by the unreadable blob"
        );
    }

    /// The iMIP sidecar is an attachment blob but not a user-facing
    /// attachment, exactly as the pre-store build had it: it lived in the
    /// `_attachments/` directory and never in the `attachments:` list.
    #[test]
    fn the_invite_sidecar_is_a_flag_not_an_attachment() {
        let fx = fixture();
        let mut e = email("invite", "Mon, 01 Jan 2024 09:00:00 +0000");
        e.calendar_ics = Some("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into());
        e.attachments = vec![crate::parse::AttachmentData {
            filename: "agenda.pdf".into(),
            content: b"%PDF-1.4".to_vec(),
            content_id: None,
        }];
        let id = ingest(&fx, "inbox", 1, &e);

        assert!(find_by_id(&fx.store, id).unwrap().unwrap().is_invite);
        let atts = attachments_for(&fx.store, id).unwrap();
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].name, "agenda.pdf");
        assert_eq!(atts[0].size, 8);

        let plain = ingest(
            &fx,
            "inbox",
            2,
            &email("plain", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        assert!(!find_by_id(&fx.store, plain).unwrap().unwrap().is_invite);
        assert!(attachments_for(&fx.store, plain).unwrap().is_empty());
    }

    /// Materialising is a write seam, so it sanitises the stored filename
    /// rather than trusting ingest to have done it, and two attachments
    /// sharing a name both survive.
    ///
    /// The hostile name is ingested as-is, which is what the column holds if
    /// a future writer skips `parse`'s sanitisation: the guarantee under test
    /// is that no byte lands outside `dest` whatever the column says.
    #[test]
    fn materialising_sanitises_the_stored_name_and_keeps_a_collision() {
        let fx = fixture();
        let att = |filename: &str, content: &[u8]| crate::parse::AttachmentData {
            filename: filename.into(),
            content: content.to_vec(),
            content_id: None,
        };
        let mut e = email("files", "Mon, 01 Jan 2024 09:00:00 +0000");
        e.attachments = vec![
            att("../../escape.txt", b"hostile"),
            att("notes.txt", b"first"),
            att("notes.txt", b"second"),
        ];
        let id = ingest(&fx, "inbox", 1, &e);

        let dest = TempDir::new().unwrap();
        let files = materialise_attachments(&fx.store, &fx.blobs, id, dest.path()).unwrap();

        let names: Vec<String> = files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![".._.._escape.txt", "notes.txt", "notes_1.txt"]);
        for file in &files {
            assert_eq!(file.parent().unwrap(), dest.path(), "{file:?}");
        }
        assert_eq!(std::fs::read(&files[0]).unwrap(), b"hostile");
        assert_eq!(std::fs::read(&files[1]).unwrap(), b"first");
        assert_eq!(std::fs::read(&files[2]).unwrap(), b"second");
    }

    /// The listing is served by an index scan, not a temp-B-tree sort, and
    /// pays no correlated subquery per row (#0094). Asserted against the exact
    /// SQL `list_mailbox` runs, via EXPLAIN QUERY PLAN.
    #[test]
    fn the_listing_is_served_by_the_messages_list_index() {
        let fx = fixture();
        ingest(
            &fx,
            "inbox",
            1,
            &email("a", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );

        let sql = super::list_mailbox_sql();
        let mut stmt = fx
            .store
            .conn()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let plan: Vec<String> = stmt
            .query_map(("alice", "inbox"), |row| row.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let plan = plan.join("\n");

        assert!(
            plan.contains("messages_list"),
            "the listing must be served by the messages_list index, got:\n{plan}"
        );
        assert!(
            !plan.to_uppercase().contains("TEMP B-TREE"),
            "the ORDER BY must not fall back to a temp-B-tree sort, got:\n{plan}"
        );
        assert!(
            !plan.to_uppercase().contains("CORRELATED"),
            "no correlated subquery may run per row, got:\n{plan}"
        );

        // The invite set is read off its partial index, one entry per invite,
        // rather than by a full scan of message_blobs. (The planner still
        // indexes the small materialised set for the join; that is over the
        // invites alone.)
        let invite_scan = format!(
            "SCAN message_blobs USING COVERING INDEX {}",
            crate::store::schema::INVITE_INDEX
        );
        assert!(
            plan.lines().any(|line| line.trim() == invite_scan),
            "the invite subquery must be `{invite_scan}`, got:\n{plan}"
        );

        // The limited form and its count are served by the same index.
        for (sql, params) in [
            (format!("{sql} LIMIT ?3"), 3),
            (super::MAILBOX_TOTAL_SQL.to_string(), 2),
        ] {
            let mut stmt = fx
                .store
                .conn()
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            let query = |row: &rusqlite::Row<'_>| row.get::<_, String>(3);
            let plan: Vec<String> = if params == 3 {
                stmt.query_map(("alice", "inbox", 10), query)
                    .unwrap()
                    .map(|r| r.unwrap())
                    .collect()
            } else {
                stmt.query_map(("alice", "inbox"), query)
                    .unwrap()
                    .map(|r| r.unwrap())
                    .collect()
            };
            let plan = plan.join("\n");
            assert!(
                plan.contains("messages_list"),
                "{sql} must use messages_list, got:\n{plan}"
            );
            assert!(
                !plan.to_uppercase().contains("TEMP B-TREE"),
                "{sql} must not sort in a temp B-tree, got:\n{plan}"
            );
        }
    }

    /// The twins probe looks the `Message-ID` up rather than walking the
    /// mailbox, which `messages_list` would do for its two equalities; and it
    /// finds a twin whether or not the twin is among the rows asked about
    /// (PERSO-244).
    #[test]
    fn the_twins_probe_is_served_by_the_message_id_index() {
        let fx = fixture();
        let lone = ingest(
            &fx,
            "inbox",
            1,
            &email("a", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        let copy = ingest(
            &fx,
            "inbox",
            2,
            &email("b", "Mon, 01 Jan 2024 10:00:00 +0000"),
        );
        // A second copy of `b`, ingested under its own id and renamed, since
        // ingest would rebind it onto `b`'s row.
        let twin = ingest(
            &fx,
            "inbox",
            3,
            &email("c", "Mon, 01 Jan 2024 11:00:00 +0000"),
        );
        fx.store
            .conn()
            .execute(
                "UPDATE messages SET message_id = '<b@example.com>' WHERE id = ?1",
                [twin],
            )
            .unwrap();
        let lone = find_by_id(&fx.store, lone).unwrap().unwrap();
        let copy = find_by_id(&fx.store, copy).unwrap().unwrap();

        let twins = twins_of(&fx.store, "alice", [&lone, &copy]).unwrap();
        assert!(twins.holds("inbox", &copy.message_id));
        assert!(!twins.holds("inbox", &lone.message_id));

        let plan: Vec<String> = fx
            .store
            .conn()
            .prepare(&format!("EXPLAIN QUERY PLAN {}", super::TWINS_SQL))
            .unwrap()
            .query_map((&copy.message_id, "alice", "inbox"), |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let plan = plan.join("\n");
        assert!(
            plan.contains("messages_message_id"),
            "the probe must look the Message-ID up, got:\n{plan}"
        );
    }

    /// A conversation read walks the messages_thread index in order rather
    /// than scanning messages and sorting into a temp B-tree.
    #[test]
    fn the_thread_read_is_served_by_the_messages_thread_index() {
        let fx = fixture();
        ingest(
            &fx,
            "inbox",
            1,
            &email("a", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );

        let sql = super::thread_messages_sql();
        let mut stmt = fx
            .store
            .conn()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        let plan: Vec<String> = stmt
            .query_map(("alice", "<a@example.com>"), |row| row.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        let plan = plan.join("\n");

        let expected = format!(
            "SEARCH messages USING INDEX {} (account=? AND thread_id=?)",
            crate::store::schema::THREAD_INDEX
        );
        // The row columns' per-row invite subquery follows; a thread is a
        // handful of rows, so only the messages access is pinned here.
        assert_eq!(
            plan.lines().next().map(str::trim),
            Some(expected.as_str()),
            "got:\n{plan}"
        );
        assert!(!plan.to_uppercase().contains("TEMP B-TREE"), "got:\n{plan}");
    }

    /// The two statements of the conversation listing are index walks with no
    /// temp B-tree, on the precedent of
    /// `the_listing_is_served_by_the_messages_list_index`: the listed rows off
    /// `messages_list` as the flat listing reads them, each with an index-only
    /// probe of `messages_thread_mailbox` for another member, and the
    /// members of the shared conversations off `messages_thread`, one probe
    /// per conversation in index order.
    #[test]
    fn the_conversation_listing_is_served_by_index_walks() {
        use crate::store::schema::{THREAD_INDEX, THREAD_MAILBOX_INDEX};
        let fx = fixture();
        ingest(
            &fx,
            "inbox",
            1,
            &email("a", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        let plan_of = |sql: &str, params: &[&str]| -> Vec<String> {
            let mut stmt = fx
                .store
                .conn()
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap();
            stmt.query_map(rusqlite::params_from_iter(params), |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .map(|r| r.unwrap().trim().to_string())
            .collect()
        };
        let has = |plan: &[String], line: &str| plan.iter().any(|l| l == line);
        let sorts = |plan: &[String]| {
            plan.iter()
                .any(|l| l.to_uppercase().contains("TEMP B-TREE"))
        };

        let rows = plan_of(&super::conversation_rows_sql(), &["alice", "inbox"]);
        let walk = "SEARCH messages USING INDEX messages_list (account=? AND mailbox=?)";
        assert!(has(&rows, walk), "the flat listing's walk, got:\n{rows:#?}");
        let probe = format!(
            "SEARCH other USING COVERING INDEX {THREAD_MAILBOX_INDEX} (account=? AND thread_id=?)"
        );
        assert!(
            has(&rows, &probe),
            "the other member is an index-only probe, got:\n{rows:#?}"
        );
        assert!(
            !sorts(&rows),
            "the ORDER BY is the index order, got:\n{rows:#?}"
        );

        let members = plan_of(
            &super::conversation_members_sql(),
            &["alice", r#"["<a@example.com>"]"#],
        );
        let probe =
            format!("SEARCH messages USING INDEX {THREAD_INDEX} (account=? AND thread_id=?)");
        assert!(
            has(&members, &probe),
            "the members are probed off {THREAD_INDEX}, got:\n{members:#?}"
        );
        assert!(
            !sorts(&members),
            "the ORDER BY is the index order, got:\n{members:#?}"
        );
        assert!(
            !members
                .iter()
                .any(|l| l.to_uppercase().contains("CORRELATED")),
            "no correlated subquery runs per member, got:\n{members:#?}"
        );
    }

    /// The conversation rows a `conversation.patch` sends are read off index
    /// probes of its keys, never a walk of the mailbox: the threaded keys off
    /// `messages_thread_mailbox`, the unthreaded ones off `messages_message_id`,
    /// and each row by id.
    #[test]
    fn a_conversation_patch_read_probes_its_keys() {
        use crate::store::schema::THREAD_MAILBOX_INDEX;
        let fx = fixture();
        ingest(
            &fx,
            "inbox",
            1,
            &email("a", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        let mut stmt = fx
            .store
            .conn()
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {}",
                super::conversation_rows_of_sql()
            ))
            .unwrap();
        let plan: Vec<String> = stmt
            .query_map(
                rusqlite::params!["alice", "inbox", r#"["<a@example.com>"]"#],
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .map(|r| r.unwrap().trim().to_string())
            .collect();
        let has = |line: &str| plan.iter().any(|l| l.starts_with(line));
        assert!(
            has("SEARCH messages USING INTEGER PRIMARY KEY (rowid=?)"),
            "each row by id, got:\n{plan:#?}"
        );
        assert!(
            has(&format!(
                "SEARCH messages USING COVERING INDEX {THREAD_MAILBOX_INDEX} (account=? AND thread_id=? AND mailbox=?)"
            )),
            "the threaded keys probe {THREAD_MAILBOX_INDEX}, got:\n{plan:#?}"
        );
        assert!(
            has("SEARCH messages USING INDEX messages_message_id (message_id=?)"),
            "the unthreaded keys probe messages_message_id, got:\n{plan:#?}"
        );
        assert!(
            !plan
                .iter()
                .any(|l| l.contains("messages_list") || l.starts_with("SCAN messages")),
            "no walk of the mailbox, got:\n{plan:#?}"
        );
        assert!(
            !plan.iter().any(|l| l.starts_with("SCAN message_blobs")),
            "the invite of each row is a probe, not a walk of every invite, got:\n{plan:#?}"
        );

        let mut stmt = fx
            .store
            .conn()
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {}",
                super::conversation_members_of_sql()
            ))
            .unwrap();
        let members: Vec<String> = stmt
            .query_map(
                rusqlite::params!["alice", r#"["<a@example.com>"]"#],
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .map(|r| r.unwrap().trim().to_string())
            .collect();
        assert!(
            members.iter().any(|l| l
                == &format!(
                    "SEARCH messages USING INDEX {} (account=? AND thread_id=?)",
                    crate::store::schema::THREAD_INDEX
                )),
            "the members are probed off their thread, got:\n{members:#?}"
        );
        assert!(
            !members
                .iter()
                .any(|l| l.starts_with("SCAN message") || l.to_uppercase().contains("TEMP B-TREE")),
            "no walk of the messages or the invites and no sort, got:\n{members:#?}"
        );
        for plan in [&plan, &members] {
            assert!(
                plan.iter()
                    .any(|l| l
                        == "SEARCH b USING COVERING INDEX message_blobs_invite (message_row=?)"),
                "the invite of each row is probed, got:\n{plan:#?}"
            );
        }
    }

    /// The keyed read answers `is_invite` as the listing does, for a
    /// conversation of one and for the members of a shared one.
    #[test]
    fn a_conversation_patch_read_flags_invites_as_the_listing_does() {
        let fx = fixture();
        let mut invite = email("inv", "Mon, 01 Jan 2024 09:00:00 +0000");
        invite.calendar_ics = Some("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into());
        ingest(&fx, "inbox", 1, &invite);
        let root = email("root", "Mon, 01 Jan 2024 10:00:00 +0000");
        ingest(&fx, "inbox", 2, &root);
        let mut answer = email("answer", "Tue, 02 Jan 2024 10:00:00 +0000");
        answer.calendar_ics = invite.calendar_ics.clone();
        ingest_reply(&fx, "archive", 1, &answer, "<root@example.com>");
        ingest(
            &fx,
            "inbox",
            3,
            &email("plain", "Wed, 03 Jan 2024 10:00:00 +0000"),
        );
        for mailbox in ["inbox", "archive"] {
            let full = list_conversations(&fx.store, "alice", mailbox).unwrap();
            let keys: Vec<String> = full.iter().map(|c| c.thread_id.clone()).collect();
            let keyed = list_conversations_of(&fx.store, "alice", mailbox, &keys).unwrap();
            assert_eq!(keyed, full, "{mailbox}");
        }
        let inbox = list_conversations(&fx.store, "alice", "inbox").unwrap();
        let invites: Vec<bool> = inbox.iter().map(|c| c.latest.0.is_invite).collect();
        assert_eq!(invites, vec![false, false, true], "{inbox:#?}");
        let archive = list_conversations(&fx.store, "alice", "archive").unwrap();
        assert!(archive[0].latest.0.is_invite, "{archive:#?}");
    }

    /// The keyed read answers `is_invite` as the listing and the flat list do
    /// for every shape of row: an invite alone, one with several blobs, a
    /// plain row with an attachment and a body blob named as the sidecar, an
    /// unthreaded invite keyed by its Message-ID, an invite as the older or
    /// the newest member of a shared conversation, one held elsewhere only,
    /// and the same invite held twice; read one key at a time and all at once.
    #[test]
    fn a_conversation_patch_read_flags_every_shape_of_invite_as_the_listing_does() {
        let fx = fixture();
        let ics: Option<Vec<u8>> = Some(b"BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".to_vec());
        let conn = fx.store.conn();
        // An invite alone.
        let mut a = email("inv", "Mon, 01 Jan 2024 09:00:00 +0000");
        a.calendar_ics = ics.clone();
        ingest(&fx, "inbox", 1, &a);
        // An invite with several blobs: a second sidecar row, a plain
        // attachment, and a body blob named like the sidecar.
        let mut b = email("multi", "Mon, 01 Jan 2024 09:30:00 +0000");
        b.calendar_ics = ics.clone();
        let multi = ingest(&fx, "inbox", 2, &b);
        conn.execute(
            "INSERT INTO message_blobs (message_row, kind, ordinal, hash, filename, size) \
             SELECT message_row, kind, ordinal + 100, hash, filename, size FROM message_blobs \
              WHERE message_row = ?1 AND kind = 'attachment'",
            [multi],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message_blobs (message_row, kind, ordinal, hash, filename, size) \
             VALUES (?1, 'attachment', 200, 'h', 'report.pdf', 1)",
            [multi],
        )
        .unwrap();
        // A plain row with an attachment that is no invite, and a body blob
        // named as the sidecar.
        let plain = ingest(
            &fx,
            "inbox",
            3,
            &email("plainatt", "Mon, 01 Jan 2024 10:00:00 +0000"),
        );
        conn.execute(
            &format!(
                "INSERT INTO message_blobs (message_row, kind, ordinal, hash, filename, size) \
                 VALUES (?1, 'attachment', 300, 'h', 'x.pdf', 1), \
                        (?1, 'html', 301, 'h', '{CALENDAR_SIDECAR_NAME}', 1)"
            ),
            [plain],
        )
        .unwrap();
        // An unthreaded invite, keyed by its Message-ID.
        let mut c = email("loose", "Mon, 01 Jan 2024 11:00:00 +0000");
        c.calendar_ics = ics.clone();
        let loose = ingest(&fx, "inbox", 4, &c);
        conn.execute(
            "UPDATE messages SET thread_id = NULL WHERE id = ?1",
            [loose],
        )
        .unwrap();
        // A shared conversation whose older member in the mailbox is the invite.
        let mut r = email("root", "Tue, 02 Jan 2024 10:00:00 +0000");
        r.calendar_ics = ics.clone();
        ingest(&fx, "inbox", 5, &r);
        ingest_reply(
            &fx,
            "inbox",
            6,
            &email("rep", "Tue, 02 Jan 2024 12:00:00 +0000"),
            "<root@example.com>",
        );
        // A shared conversation whose newest member in the mailbox is the
        // invite, with a plain member elsewhere, and one whose invite is
        // elsewhere only.
        ingest(
            &fx,
            "archive",
            1,
            &email("root2", "Wed, 03 Jan 2024 10:00:00 +0000"),
        );
        let mut d = email("rep2", "Wed, 03 Jan 2024 12:00:00 +0000");
        d.calendar_ics = ics.clone();
        ingest_reply(&fx, "inbox", 7, &d, "<root2@example.com>");
        ingest(
            &fx,
            "inbox",
            8,
            &email("root3", "Thu, 04 Jan 2024 10:00:00 +0000"),
        );
        let mut e = email("rep3", "Thu, 04 Jan 2024 12:00:00 +0000");
        e.calendar_ics = ics.clone();
        ingest_reply(&fx, "archive", 2, &e, "<root3@example.com>");
        // The same invite held twice: a copy of `inv` in archive.
        ingest(&fx, "archive", 3, &a);

        let mut flagged = 0;
        for mailbox in ["inbox", "archive"] {
            let flat: std::collections::HashMap<i64, bool> =
                list_mailbox(&fx.store, "alice", mailbox)
                    .unwrap()
                    .into_iter()
                    .map(|r| (r.id, r.is_invite))
                    .collect();
            let full = list_conversations(&fx.store, "alice", mailbox).unwrap();
            for conv in &full {
                assert_eq!(
                    conv.latest.0.is_invite, flat[&conv.latest.0.id],
                    "{conv:#?}"
                );
                flagged += usize::from(conv.latest.0.is_invite);
                let one = list_conversations_of(
                    &fx.store,
                    "alice",
                    mailbox,
                    std::slice::from_ref(&conv.thread_id),
                )
                .unwrap();
                assert_eq!(one, vec![conv.clone()], "{mailbox} {}", conv.thread_id);
            }
            let keys: Vec<String> = full.iter().map(|c| c.thread_id.clone()).collect();
            let keyed = list_conversations_of(&fx.store, "alice", mailbox, &keys).unwrap();
            assert_eq!(keyed, full, "{mailbox}");
        }
        assert!(flagged >= 5, "the fixture holds invites: {flagged}");
        let inbox = list_conversations(&fx.store, "alice", "inbox").unwrap();
        assert!(
            inbox
                .iter()
                .any(|c| c.thread_id == "<loose@example.com>" && c.latest.0.is_invite),
            "{inbox:#?}"
        );
    }

    /// One message ingested as a reply to `parent`, which is what threads it.
    fn ingest_reply(fx: &Fixture, mailbox: &str, uid: i64, email: &FetchedEmail, parent: &str) {
        let raw = format!("In-Reply-To: {parent}\r\nReferences: {parent}\r\n\r\n");
        ingest_message(
            &fx.store,
            &fx.blobs,
            &IngestInput {
                account: "alice",
                mailbox,
                uid,
                email,
                raw: Some(raw.as_bytes()),
            },
        )
        .unwrap();
    }

    /// An inbox root held twice (inbox and archive), a reply in Sent, an
    /// unread and flagged inbox reply with an attachment, a draft-mailbox copy
    /// and a lone inbox message: the inbox lists two conversations, the thread
    /// newest first by its Sent reply, and Sent lists the same thread as one
    /// row whose members are its Sent rows alone.
    #[test]
    fn a_conversation_folds_its_members_across_mailboxes() {
        let fx = fixture();
        let root = email("root", "Mon, 01 Jan 2024 09:00:00 +0000");
        let mut root_unseen = root.clone();
        root_unseen.flags.seen = false;
        let root_inbox = ingest(&fx, "inbox", 1, &root_unseen);
        let mut archived = root.clone();
        archived.flags.seen = true;
        let root_archive = ingest(&fx, "archive", 1, &archived);

        let mut answer = email("answer", "Mon, 01 Jan 2024 10:00:00 +0000");
        answer.from = "Bob <BOB@example.com>".into();
        answer.flags.seen = false;
        answer.flags.flagged = true;
        answer.has_attachments = true;
        ingest_reply(&fx, "inbox", 2, &answer, "<root@example.com>");
        let mut sent = email("sent", "Mon, 01 Jan 2024 11:00:00 +0000");
        sent.from = "Me <me@example.com>".into();
        sent.flags.seen = true;
        ingest_reply(&fx, "sent", 1, &sent, "<answer@example.com>");
        let mut server_draft = email("server-draft", "Mon, 01 Jan 2024 12:00:00 +0000");
        server_draft.from = "Me <me@example.com>".into();
        ingest_reply(&fx, DRAFTS_KEY, 1, &server_draft, "<sent@example.com>");
        let mut lone = email("lone", "Mon, 01 Jan 2024 10:30:00 +0000");
        lone.flags.seen = true;
        let lone_id = ingest(&fx, "inbox", 3, &lone);

        let inbox = list_conversations(&fx.store, "alice", "inbox").unwrap();
        assert_eq!(inbox.len(), 2, "{inbox:#?}");
        let thread = &inbox[0];
        assert_eq!(thread.thread_id, "<root@example.com>");
        assert_eq!(thread.count, 3, "root, answer and sent, once each");
        assert_eq!(
            thread.unread, 2,
            "the root and the answer lack \\Seen in the inbox"
        );
        let answer_id = thread.latest.0.id;
        assert_eq!(thread.latest.0.message_id, "<answer@example.com>");
        assert_eq!(thread.member_ids, [answer_id, root_inbox]);
        assert_eq!(
            thread.date_display.as_deref(),
            Some("Mon, 01 Jan 2024 11:00:00 +0000"),
            "the date of the Sent reply, the newest member"
        );
        assert_eq!(thread.mailboxes, ["archive", "inbox", "sent"]);
        assert_eq!(
            thread.participants,
            [
                "Me <me@example.com>",
                "Bob <BOB@example.com>",
                "Ada Lovelace <ada@example.com>"
            ]
        );
        assert!(thread.flagged && thread.has_attachments);
        assert_eq!(inbox[1].thread_id, "<lone@example.com>");
        assert_eq!(inbox[1].member_ids, [lone_id]);
        assert_eq!((inbox[1].count, inbox[1].unread), (1, 0));

        let sent_view = list_conversations(&fx.store, "alice", "sent").unwrap();
        assert_eq!(sent_view.len(), 1);
        assert_eq!(sent_view[0].thread_id, thread.thread_id);
        assert_eq!(sent_view[0].count, 3);
        assert_eq!(
            sent_view[0].unread, 0,
            "unread counts the listed mailbox only"
        );
        assert!(!sent_view[0].flagged, "the flag is the inbox answer's");
        assert_eq!(sent_view[0].member_ids.len(), 1);
        assert_eq!(sent_view[0].latest.0.message_id, "<sent@example.com>");

        let archive = list_conversations(&fx.store, "alice", "archive").unwrap();
        assert_eq!(archive[0].member_ids, [root_archive]);
        assert!(
            list_conversations(&fx.store, "alice", DRAFTS_KEY)
                .unwrap()
                .is_empty(),
            "a drafts row is a member of nothing"
        );

        // The expansion is the same three messages, the drafts copy excluded,
        // and `prefer` swaps which copy of the root stands for it.
        let plain = thread_messages(&fx.store, "alice", "<root@example.com>").unwrap();
        assert_eq!(plain.len(), 3);
        assert_eq!(plain[0].id, root_inbox, "the first copy ingest saw");
        let preferred =
            thread_messages_preferring(&fx.store, "alice", "<root@example.com>", Some("archive"))
                .unwrap();
        assert_eq!(preferred.len(), 3);
        assert_eq!(preferred[0].0.id, root_archive);
        assert_eq!(
            preferred[1..].iter().map(|(r, _)| r.id).collect::<Vec<_>>(),
            plain[1..].iter().map(|r| r.id).collect::<Vec<_>>()
        );
    }

    /// A row whose only other member is in the drafts mailbox is a
    /// conversation of one, the server draft counted nowhere; once a reply
    /// lands outside drafts the two are one conversation.
    #[test]
    fn a_server_draft_does_not_make_a_conversation_shared() {
        let fx = fixture();
        let root = ingest(
            &fx,
            "inbox",
            1,
            &email("root", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        let draft = email("draft", "Mon, 01 Jan 2024 10:00:00 +0000");
        ingest_reply(&fx, DRAFTS_KEY, 1, &draft, "<root@example.com>");
        let listed = list_conversations(&fx.store, "alice", "inbox").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].member_ids, [root]);
        assert_eq!(listed[0].count, 1);
        assert_eq!(listed[0].mailboxes, ["inbox"]);
        assert_eq!(
            listed[0].date_display.as_deref(),
            Some("Mon, 01 Jan 2024 09:00:00 +0000")
        );

        let reply = email("reply", "Mon, 01 Jan 2024 11:00:00 +0000");
        ingest_reply(&fx, "sent", 1, &reply, "<root@example.com>");
        let listed = list_conversations(&fx.store, "alice", "inbox").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].member_ids, [root]);
        assert_eq!(listed[0].count, 2);
        assert_eq!(listed[0].mailboxes, ["inbox", "sent"]);
    }

    /// A row with no `thread_id`, which a store written before the column was
    /// filled holds, is a conversation of one keyed by its `Message-ID`, in
    /// the listing's order among the threaded ones.
    #[test]
    fn an_unthreaded_row_is_a_conversation_of_one() {
        let fx = fixture();
        let old = ingest(
            &fx,
            "inbox",
            1,
            &email("old", "Mon, 01 Jan 2024 12:00:00 +0000"),
        );
        ingest(
            &fx,
            "inbox",
            2,
            &email("new", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        fx.store
            .conn()
            .execute("UPDATE messages SET thread_id = NULL WHERE id = ?1", [old])
            .unwrap();
        let listed = list_conversations(&fx.store, "alice", "inbox").unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].thread_id, "<old@example.com>");
        assert_eq!(listed[0].member_ids, [old]);
        assert_eq!((listed[0].count, listed[0].unread), (1, 1));
        assert_eq!(listed[1].thread_id, "<new@example.com>");
    }

    /// Participants are one per address, case folded, and at most five.
    #[test]
    fn a_long_thread_names_five_participants() {
        let fx = fixture();
        ingest(
            &fx,
            "inbox",
            1,
            &email("root", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        for n in 0..8 {
            let mut reply = email(
                &format!("r{n}"),
                &format!("Mon, 01 Jan 2024 1{n}:00:00 +0000"),
            );
            reply.from = if n == 7 {
                "Again <P6@EXAMPLE.COM>".to_string()
            } else {
                format!("P{n} <p{n}@example.com>")
            };
            ingest_reply(&fx, "inbox", 10 + n, &reply, "<root@example.com>");
        }
        let listed = list_conversations(&fx.store, "alice", "inbox").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].count, 9);
        assert_eq!(
            listed[0].participants,
            [
                "Again <P6@EXAMPLE.COM>",
                "P5 <p5@example.com>",
                "P4 <p4@example.com>",
                "P3 <p3@example.com>",
                "P2 <p2@example.com>",
            ]
        );
        assert_eq!(address_key(" plain@Example.com "), "plain@Example.com");
        assert!(same_address("Ä@example.com", "ä@EXAMPLE.com"));
        assert!(!same_address("a@example.com", "b@example.com"));
    }

    /// A page is the prefix of the full listing and its total is the full
    /// listing's length, for every limit from none of it to more than all of it.
    #[test]
    fn a_page_is_the_prefix_of_the_listing_and_counts_all_of_it() {
        let fx = fixture();
        for uid in 1..=5 {
            // Two share a date, so the id tiebreak is part of the order.
            let day = if uid == 3 { 2 } else { uid };
            let date = format!("Mon, 0{day} Jan 2024 09:00:00 +0000");
            let mut e = email(&format!("m{uid}"), &date);
            if uid == 4 {
                e.calendar_ics = Some("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into());
            }
            ingest(&fx, "inbox", uid, &e);
        }
        ingest(
            &fx,
            "sent",
            9,
            &email("elsewhere", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );

        let all = list_mailbox(&fx.store, "alice", "inbox").unwrap();
        assert_eq!(all.len(), 5);
        let ids =
            |rows: &[MessageRow]| rows.iter().map(|r| (r.id, r.is_invite)).collect::<Vec<_>>();
        for limit in [0, 1, 3, 5, 6, usize::MAX] {
            let (page, total) = list_mailbox_page(&fx.store, "alice", "inbox", limit).unwrap();
            assert_eq!(total, all.len(), "limit {limit}");
            assert_eq!(
                ids(&page),
                ids(&all[..limit.min(all.len())]),
                "limit {limit}"
            );
        }
        let (page, total) = list_mailbox_page(&fx.store, "alice", "never", 10).unwrap();
        assert!(page.is_empty());
        assert_eq!(total, 0);
    }

    /// The invite flag rides on the listing itself, so the badge costs no
    /// blob read: the whole mailbox comes back with the predicate answered.
    #[test]
    fn the_listing_carries_the_invite_flag() {
        let fx = fixture();
        let mut e = email("invite", "Mon, 01 Jan 2024 10:00:00 +0000");
        e.calendar_ics = Some("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".into());
        ingest(&fx, "inbox", 1, &e);
        ingest(
            &fx,
            "inbox",
            2,
            &email("plain", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );

        let rows = list_mailbox(&fx.store, "alice", "inbox").unwrap();
        assert_eq!(rows[0].subject.as_deref(), Some("invite"));
        assert!(rows[0].is_invite);
        assert!(!rows[1].is_invite);
    }

    /// The agenda's source: every invite of the account, whatever mailbox it
    /// sits in, with the bytes that came off the wire.
    #[test]
    fn invites_come_back_across_mailboxes_with_their_ics() {
        let fx = fixture();
        let ics = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nEND:VCALENDAR\r\n";
        let mut e = email("invite", "Mon, 01 Jan 2024 09:00:00 +0000");
        e.calendar_ics = Some(ics.into());
        ingest(&fx, "inbox", 1, &e);
        ingest(&fx, "sent", 4, &e);
        ingest(
            &fx,
            "inbox",
            2,
            &email("plain", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );

        let invites = list_invites(&fx.store, "alice").unwrap();
        let boxes: Vec<&str> = invites.iter().map(|(r, _)| r.mailbox.as_str()).collect();
        assert_eq!(boxes, vec!["inbox", "sent"], "ordered by (mailbox, uid)");
        for (row, hash) in &invites {
            assert_eq!(
                read_blob(&fx.blobs, row.id, hash).unwrap(),
                ics.as_bytes(),
                "the ics bytes are the ones ingest stored"
            );
            assert_eq!(
                load_invite_ics(&fx.store, &fx.blobs, row.id).unwrap(),
                ics.as_bytes(),
                "the single read must agree with the batch"
            );
        }
        assert!(list_invites(&fx.store, "nobody").unwrap().is_empty());
    }

    /// A message with no iMIP payload has no ics to load, and an unreadable
    /// blob degrades to the same `None` rather than to a panic.
    #[test]
    fn a_message_without_an_ics_reads_back_as_none() {
        let fx = fixture();
        let plain = ingest(
            &fx,
            "inbox",
            1,
            &email("plain", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        assert_eq!(load_invite_ics(&fx.store, &fx.blobs, plain), None);
        assert_eq!(read_blob(&fx.blobs, plain, "not-a-hash"), None);
    }

    #[test]
    fn a_row_is_addressable_by_its_synthetic_id() {
        let fx = fixture();
        let id = ingest(
            &fx,
            "inbox",
            1,
            &email("x", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        let row = find_by_id(&fx.store, id).unwrap().unwrap();
        assert_eq!(row.subject.as_deref(), Some("x"));
        assert_eq!(find_by_id(&fx.store, id + 999).unwrap(), None);
    }

    #[test]
    fn the_seen_flag_reads_back_off_the_row() {
        let fx = fixture();
        let mut e = email("read", "Mon, 01 Jan 2024 09:00:00 +0000");
        e.flags = crate::types::MessageFlags::seen(true);
        ingest(&fx, "inbox", 1, &e);
        ingest(
            &fx,
            "inbox",
            2,
            &email("unread", "Mon, 01 Jan 2024 08:00:00 +0000"),
        );

        let rows = list_mailbox(&fx.store, "alice", "inbox").unwrap();
        assert!(rows[0].is_read(), "the \\Seen row must read back as read");
        assert!(!rows[1].is_read());
    }

    /// The rendition is frontmatter then body, with the whole second status
    /// axis in the header and the attachment names where the file era listed
    /// them (#0075).
    #[test]
    fn a_row_renders_back_to_markdown_with_frontmatter() {
        let fx = fixture();
        let mut e = email("Quarterly report", "Mon, 01 Jan 2024 09:00:00 +0000");
        e.cc = Some("carol@example.com".into());
        e.flags = crate::types::MessageFlags {
            seen: true,
            answered: true,
            forwarded: false,
            flagged: false,
        };
        e.has_attachments = true;
        e.attachments = vec![
            crate::parse::AttachmentData {
                filename: "report.pdf".into(),
                content: b"%PDF-1.4".to_vec(),
                content_id: None,
            },
            // The iMIP sidecar is stored as an attachment blob but was never a
            // user-facing attachment, so it must not appear in the list.
            crate::parse::AttachmentData {
                filename: CALENDAR_SIDECAR_NAME.to_string(),
                content: b"BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n".to_vec(),
                content_id: None,
            },
        ];
        let id = ingest(&fx, "archive", 7, &e);
        let row = find_by_id(&fx.store, id).unwrap().unwrap();

        let rendered = render_markdown(&fx.store, &fx.blobs, &row);

        assert_eq!(
            rendered,
            concat!(
                "---\n",
                "from: Ada Lovelace <ada@example.com>\n",
                "to: b@example.com\n",
                "cc: carol@example.com\n",
                "subject: Quarterly report\n",
                "date: Mon, 01 Jan 2024 09:00:00 +0000\n",
                "message_id: <Quarterly report@example.com>\n",
                "mailbox: archive\n",
                "read: true\n",
                "answered: true\n",
                "forwarded: false\n",
                "attachments:\n",
                "- report.pdf\n",
                "---\n",
                "\n",
                "body of Quarterly report\n",
            ),
            "{rendered}"
        );
    }

    /// The file era's received-message frontmatter, as a parse target.
    ///
    /// This used to be `types::InboxFrontmatter`, a production type with no
    /// production caller; #0069 deleted it and left the one assertion that
    /// wanted it here, where it is what it always was: a fixture (#0069).
    #[derive(Debug, serde::Deserialize)]
    struct FileEraFrontmatter {
        from: String,
        to: String,
        #[serde(default)]
        cc: Option<String>,
        subject: String,
        #[serde(default)]
        date: Option<String>,
        #[serde(default)]
        message_id: Option<String>,
        #[serde(default)]
        attachments: Option<Vec<String>>,
        #[serde(default)]
        read: Option<bool>,
    }

    /// Format parity with the file era: what is rendered is what the pre-store
    /// build wrote, so a reader of those files reads this (#0075). A message with no cc, no attachments and no flags omits the
    /// keys it has nothing to say about, exactly as `serde_yaml` did then.
    #[test]
    fn the_rendition_parses_as_the_file_era_frontmatter() {
        let fx = fixture();
        let id = ingest(
            &fx,
            "inbox",
            1,
            &email("Bare", "Mon, 01 Jan 2024 09:00:00 +0000"),
        );
        let row = find_by_id(&fx.store, id).unwrap().unwrap();

        let rendered = render_markdown(&fx.store, &fx.blobs, &row);
        let (front, body) = rendered
            .strip_prefix("---\n")
            .unwrap()
            .split_once("---\n")
            .unwrap();
        let parsed: FileEraFrontmatter = serde_yaml::from_str(front).unwrap();

        assert_eq!(parsed.from, "Ada Lovelace <ada@example.com>");
        assert_eq!(parsed.to, "b@example.com");
        assert_eq!(parsed.cc, None);
        assert_eq!(parsed.subject, "Bare");
        assert_eq!(
            parsed.date.as_deref(),
            Some("Mon, 01 Jan 2024 09:00:00 +0000")
        );
        assert_eq!(parsed.message_id.as_deref(), Some("<Bare@example.com>"));
        assert_eq!(parsed.attachments, None);
        assert_eq!(parsed.read, Some(false));
        assert_eq!(body, "\nbody of Bare\n");
    }

    /// PERSO-291: the read-only view, of a row and of a server-search hit,
    /// shows the body as a reader sees it, and the stored body keeps every
    /// blank line it was sent with.
    #[test]
    fn the_rendition_drops_the_blank_lines_above_and_below_the_text() {
        let fx = fixture();
        let mut e = email("Blank", "Mon, 01 Jan 2024 09:00:00 +0000");
        e.body_text = format!("{} \nDear Sir,\n\n\n\nthanks.\n\n\n", "\n".repeat(314));
        let id = ingest(&fx, "inbox", 1, &e);
        let row = find_by_id(&fx.store, id).unwrap().unwrap();

        for rendered in [
            render_markdown(&fx.store, &fx.blobs, &row),
            render_fetched_markdown(&e, "inbox"),
        ] {
            let (_, body) = rendered[4..].split_once("---\n").unwrap();
            assert_eq!(body, "\nDear Sir,\n\nthanks.\n", "{rendered}");
        }
        assert_eq!(load_body(&fx.store, &fx.blobs, id).unwrap(), e.body_text);
    }
}
