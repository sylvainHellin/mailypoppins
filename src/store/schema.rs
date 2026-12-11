//! Schema v4 for the per-account store.
//!
//! There is no migrator and there never will be one: the store is a cache in
//! front of IMAP, so a version mismatch is answered by dropping the file and
//! rebuilding it (see [`super::Store::open`]). That is why every statement
//! below is a plain `CREATE`, and why the only stateful thing in the file is
//! the `schema_version` row in `meta`. The tables that are not a cache,
//! `outbox`, the Graph cleanups its discard leaves ([`GRAPH_CLEANUPS_TABLE`])
//! and the deleted rows' addresses ([`DELETED_ADDRESSES_TABLE`]) among them,
//! are carried across that rebuild rather than recreated from a server that
//! never had them; [`super::rebuild`] owns that half.

use crate::parse::CALENDAR_SIDECAR_NAME;
use anyhow::{Context, Result};
use rusqlite::Connection;

/// Version stamped into `meta.schema_version`. Bump this whenever any
/// statement in [`SCHEMA_SQL`] changes; every existing store is then dropped
/// and rebuilt on the next open, keeping only what [`super::rebuild`] carries
/// across.
///
/// v2 added `message_blobs` for the ingest path (#0037 unit 4a), then
/// `outbox.submission_started_at` and the `html` blob kind in the #0037 review
/// pass. v3 turned `messages_fts` from an external-content index into a
/// contentless one with `contentless_delete=1` (#0038 unit B), which is a
/// change to the virtual table's declaration and therefore a real version
/// bump. v4 is the #0054 bundle: `sync_cursors` splits its UID out of
/// `highest_modseq` into `last_uid`, `sync_cursors` and `pending_ops` gain the
/// `account` column the rest of the schema carries, `pending_ops` gains
/// `updated`, and the two write-only columns (`messages.mtime`,
/// `mailboxes.unread_count`) come out. v5 adds `sync_cursors.arrival_mark`, the
/// one piece of sync state a pass has to hand to the next one (#0072). v6 adds
/// `ingest_failures`, the per-UID retry counter that bounds how long a message
/// the store cannot write may hold the prune gate shut (#0074). v7 adds
/// `messages_list`, the composite index that serves the mailbox listing's
/// `WHERE account = ? AND mailbox = ?  ORDER BY date_sort DESC, id DESC` from
/// an index scan rather than a temp-B-tree sort (#0094). v8 adds
/// `messages.reply_to` and `messages.bcc`, the two header fields the expanded
/// header pane surfaces when a message carries them (#0096); a version bump
/// rather than a nullable-column tolerance because the cache is refilled from
/// the server on the next sync, which is where the new columns get populated.
pub const SCHEMA_VERSION: i64 = 8;

/// `meta` key holding [`SCHEMA_VERSION`].
pub const META_SCHEMA_VERSION: &str = "schema_version";

/// `meta` key holding the crate version that last created the file. Purely
/// informational (it makes a stale store obvious in a bug report).
pub const META_APP_VERSION: &str = "app_version";

/// `meta` key recording that [`sweep_first_contact_arrival_marks`] has run
/// against this file. Present from creation on a store this build made, so the
/// sweep only ever touches a file an earlier build wrote.
pub const META_ARRIVAL_MARK_SWEPT: &str = "arrival_mark_zero_swept";

/// `meta` key recording that [`crate::ingest::mark_inline_only_rows`] has run
/// against this file (PERSO-165). Present from creation on a store this build
/// made: every Graph message it ingests fetches the inline parts its HTML
/// references, so only a file an earlier build wrote can hold a row that lost
/// them.
pub const META_INLINE_ONLY_SWEPT: &str = "inline_only_swept";

/// `meta` key holding the row id below which a row with its raw message may
/// still hold its address headers as an earlier build stored them, decoded
/// before they were parsed ([`crate::ingest::rewrite_stored_addresses`],
/// PERSO-261); `0` once every row is through. Absent from a file an earlier
/// build wrote, where the backfill starts above the highest row, and `0` from
/// creation on a store this build made.
pub const META_ADDRESSES_REWRITTEN_BELOW: &str = "addresses_rewritten_below";

/// Tables that must exist for a store to count as a valid v4 file. Checked on
/// open so that a file which is stamped v4 but structurally incomplete (a
/// half-written create, a hand-edited database) is rebuilt rather than used.
pub const REQUIRED_TABLES: &[&str] = &[
    "meta",
    "mailboxes",
    "messages",
    "message_blobs",
    "blobs",
    "drafts",
    "outbox",
    "sync_cursors",
    "pending_ops",
    "ingest_failures",
    "messages_fts",
];

/// `(table, column)` pairs that must exist too.
///
/// The table list alone cannot see a schema that gained a *column* without a
/// version bump, which is exactly what the #0037 review pass did to `outbox`.
/// The v4 bump makes every one of those stores unusable by version anyway, so
/// the list is empty again; it fills up the next time a column is added
/// without a bump.
pub const REQUIRED_COLUMNS: &[(&str, &str)] = &[];

/// The complete schema. Follows the sketch in `.agents/plans/data-access-layer.md`.
///
/// Identity notes that are load-bearing rather than cosmetic:
///
/// - Every per-account, row-scoped table carries `account`, although one store
///   file only ever holds one account. The redundancy is deliberate (#0054):
///   it keeps a future shared database a schema change rather than a rewrite
///   of every query, and it is cheaper to carry the column than to explain per
///   table why this one is exempt. `sync_cursors` and `pending_ops` were the
///   two exceptions among those tables and are no longer. The convention does
///   not reach `meta` (file-scoped), `blobs` (content-addressed and shared by
///   construction), `message_blobs` (scoped by its `messages` foreign key) or
///   `messages_fts` (an index keyed on the `messages` rowid).
/// - `messages` has a synthetic `id` so a move or a UIDVALIDITY reset does not
///   invalidate references held elsewhere; `UNIQUE (account, mailbox, uid)` is
///   the real identity and the target of the ingest UPSERT.
/// - `messages_message_id` is deliberately non-unique. It serves threading,
///   idempotent re-ingest after cursor loss, cross-mailbox copy detection and
///   stale selector resolution, and is never on the hot ingest path.
/// - `drafts` is keyed by `(account, id)`, where `id` is the frontmatter field
///   written by `mp draft new`; the file on disk stays truth and this table is a
///   derived index.
/// - `outbox` carries the durable send state machine; the four states are
///   enforced by a CHECK so a typo in later code fails loudly.
///   `submission_started_at` is the exactly-once marker: it is committed
///   immediately before the SMTP session opens, so a `pending_send` row found
///   on restart says whether the transport was ever entered (see
///   [`crate::outbox`]). `envelope` is who the message is actually going to,
///   which the message bytes cannot answer: lettre drops the `Bcc` header when
///   it builds, so a resumed submission rebuilt from headers would lose every
///   blind recipient.
/// - `blobs` is the refcount index for the content-addressed blob store in
///   [`super::blobs`]. It lives here rather than on disk so a reference can be
///   taken in the same transaction as the `messages` / `outbox` row that
///   carries the hash; the file itself is the disposable side of the pair.
/// - `message_blobs` is the per-message list of blob references: one row per
///   `(message, kind, ordinal)`, where `kind` is `body`, `html`, `raw` or
///   `attachment`. `html` only appears for a backend that returns no RFC822
///   (Graph), where losing the HTML part would mean losing the body the user
///   actually wrote; an IMAP message keeps its `raw` blob and needs no second
///   copy. It is the *source of truth* for refcounting, and
///   `messages.body_blob` / `messages.raw_blob` are a convenience
///   denormalisation of the two singleton kinds. It exists because retention
///   evicts attachment blobs and body blobs on separate horizons, so eviction
///   and refcount auditing must be able to enumerate one row's blob
///   references with a query rather than a parse loop over a JSON column; it
///   is also what lets re-ingest release exactly the references whose content
///   actually changed. `ON DELETE CASCADE` keeps the list from outliving its
///   message, but the *refcount* is only decremented by an explicit
///   [`super::blobs::BlobStore::release`], never by the cascade.
/// - `messages_fts` is *contentless* (`content=''`) with `contentless_delete=1`,
///   over `subject`, `from_` and `body_text`. It was external-content over
///   `messages` until #0038 unit B, which is where the amendment comes from:
///   `messages` has no `body_text` column (the body lives in a blob), so the
///   index was already written by hand and never readable back, and the
///   external-content `'delete'` command needs the *old* column values to undo
///   an entry. Re-ingest could not always produce them (an evicted body blob),
///   so it skipped the delete and left the row indexed twice (the #0037 known
///   issue). `contentless_delete=1` makes `DELETE FROM messages_fts WHERE
///   rowid = ?` legal without any column values, which is the whole fix.
///   What stays true either way: only `rowid`-returning `MATCH` queries are
///   usable (`snippet()`, `highlight()` and selecting a column value all fail),
///   and there is nothing to rebuild from, because a store that loses its index
///   is dropped and refilled by the next sync. The trigram index beside it
///   (`messages_fts_tri`, PERSO-276) is declared the same way and is additive,
///   so it lives in [`additive_tables`] rather than here ([`super::fts`]).
/// - `sync_cursors.arrival_mark` is what a *later* pass is held to: the UID
///   above which the mailbox still owes the store a message the
///   server lists (a bulk move whose destination copies did not fit the
///   download window). Recomputing it from the stored UIDs cannot work, since
///   ingesting the top of the window raises that high-water mark above the
///   stragglers and declares the pass complete, which is exactly the loss the
///   prune gate exists to prevent (#0072). NULL means nothing is owed. Written
///   by the IMAP pull only; the Graph pull downloads by id, not by position,
///   and leaves it NULL.
/// - `sync_cursors` keeps the two resume points apart, because they are not
///   the same number: `last_uid` is the highest UID the recording fetch saw,
///   while `highest_modseq` is a CONDSTORE modification sequence. The IMAP
///   pull resumes from `known_uids_with_cursor` (the stored UID set plus
///   uidvalidity), not from `last_uid`, which is what #0041 and #0059 will
///   resume from once the pull is a delta rather than a window. What reads
///   `last_uid` today is the arrival gate, and only to tell an untouched
///   mailbox from one whose rows are gone: the *absence* of a cursor row is
///   first contact, where everything the server lists is backlog and no mark
///   may be persisted, while a row recording a top of 100 means a message
///   above 100 is an arrival even when the store holds nothing (#0072).
///   `highest_modseq` is the CONDSTORE resume point the IMAP pull's
///   `CHANGEDSINCE` starts from (#0041), with the lowest UID it vouches for
///   beside it in the additive `modseq_from_uid` (PERSO-202), and `deltalink`
///   is Graph's `deltaLink` (#0042). They were one column until #0054, which stored a UID in
///   `highest_modseq`: a UID-sized number read as a modseq makes the server
///   return nothing and no error, which is the #0004 failure mode with no
///   symptom.
/// - `ingest_failures` counts, per `(account, mailbox, uid)`, how many passes
///   have downloaded a message and failed to write it (#0074), or asked the
///   server for it alone and been refused (PERSO-333). A message that
///   was fetched and not written is as absent as one never fetched, so the pass
///   lowers the arrival mark below its UID and the prune gate stays shut until
///   some pass writes it. That is a deadlock in the making for a message the
///   store rejects deterministically, which is what this counter bounds: after
///   [`crate::ingest::MAX_INGEST_ATTEMPTS`] failed passes the UID is given up
///   on, stops holding the mark down, and the gate reopens. A successful ingest
///   deletes the row, so transient failures never accumulate towards the bound,
///   and a detected UIDVALIDITY reset deletes the mailbox's rows, because the
///   UIDs they are keyed by then name different messages (#0074 review). The
///   Graph path shares the counter: it has no arrival mark (an id-based pull
///   has no positional window), so there the bound only releases the prune
///   gate. An IMAP pass leaves a UID given up on out of its body download
///   until [`crate::ingest::GIVEN_UP_RETRY_SECS`] after `updated`, the last
///   attempt. Losing the table in a rebuild only costs the message its retries again,
///   which is the conservative direction. The additive `was_arrival` beside
///   the count is whether the message was new mail at the pass that first
///   failed, which is what announces it once a later pass writes it
///   (PERSO-335).
/// - `pending_ops` is the durable mutation queue #0039 will drain; only its
///   shape lives here so far. `updated` is the last-attempt timestamp the
///   backoff is a function of (`updated + backoff_secs(attempts) > now`, the
///   formula `outbox` already uses), which `created` cannot answer.
pub const SCHEMA_SQL: &str = r#"
CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT
);

CREATE TABLE mailboxes (
    account      TEXT NOT NULL,
    name         TEXT NOT NULL,
    uidvalidity  INTEGER,
    -- uidnext and exists_count are what the server last reported: sync
    -- diagnostics, not inputs to any decision the client takes.
    uidnext      INTEGER,
    exists_count INTEGER,
    PRIMARY KEY (account, name)
);

CREATE TABLE messages (
    id               INTEGER PRIMARY KEY,
    account          TEXT NOT NULL,
    mailbox          TEXT NOT NULL,
    uid              INTEGER NOT NULL,
    message_id       TEXT NOT NULL,
    from_            TEXT,
    to_              TEXT,
    cc               TEXT,
    reply_to         TEXT,
    bcc              TEXT,
    subject          TEXT,
    date_sort        INTEGER,
    date_display     TEXT,
    flags            TEXT,
    in_reply_to      TEXT,
    references_      TEXT,
    thread_id        TEXT,
    snippet          TEXT,
    has_attachments  INTEGER NOT NULL DEFAULT 0,
    body_blob        TEXT,
    raw_blob         TEXT,
    -- size will be the retention input: eviction, when it lands (#0060), picks
    -- its victims by it. Nothing evicts anything today.
    size             INTEGER,
    UNIQUE (account, mailbox, uid)
);

CREATE INDEX messages_message_id ON messages (message_id);

-- Serves the mailbox listing (`read::list_mailbox`): the WHERE filters on
-- (account, mailbox) and the ORDER BY is date_sort DESC, id DESC, so this
-- column order plus the DESC sort direction lets SQLite walk the listing
-- straight off the index instead of filtering by the unique index and then
-- sorting into a temp B-tree (#0094). The trailing `id DESC` keeps the
-- row-id tiebreak covered so it needs no extra pass.
CREATE INDEX messages_list ON messages (account, mailbox, date_sort DESC, id DESC);

CREATE TABLE message_blobs (
    message_row INTEGER NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    kind        TEXT NOT NULL CHECK (kind IN ('body', 'html', 'raw', 'attachment')),
    ordinal     INTEGER NOT NULL DEFAULT 0,
    hash        TEXT NOT NULL,
    filename    TEXT,
    size        INTEGER,
    PRIMARY KEY (message_row, kind, ordinal)
);

CREATE INDEX message_blobs_hash ON message_blobs (hash);

CREATE TABLE blobs (
    hash     TEXT PRIMARY KEY,
    size     INTEGER NOT NULL,
    refcount INTEGER NOT NULL DEFAULT 0 CHECK (refcount >= 0)
);

CREATE TABLE drafts (
    account  TEXT NOT NULL,
    id       TEXT NOT NULL,
    slug     TEXT,
    path     TEXT,
    mtime    INTEGER,
    size     INTEGER,
    status   TEXT,
    to_      TEXT,
    cc       TEXT,
    subject  TEXT,
    date     TEXT,
    snippet  TEXT,
    PRIMARY KEY (account, id)
);

CREATE TABLE outbox (
    id             INTEGER PRIMARY KEY,
    account        TEXT NOT NULL,
    target_mailbox TEXT,
    message_id     TEXT NOT NULL,
    raw_blob       TEXT NOT NULL,
    state          TEXT NOT NULL
                   CHECK (state IN ('pending_send', 'sent_pending_append', 'done', 'failed')),
    attempts       INTEGER NOT NULL DEFAULT 0,
    last_error     TEXT,
    appended_uid   INTEGER,
    created        INTEGER,
    updated        INTEGER,
    submission_started_at INTEGER,
    envelope       TEXT
);

CREATE INDEX outbox_state ON outbox (state);

CREATE TABLE sync_cursors (
    account        TEXT NOT NULL,
    mailbox        TEXT NOT NULL,
    uidvalidity    INTEGER,
    last_uid       INTEGER,
    -- A CONDSTORE modification sequence and nothing else; NULL until #0041.
    highest_modseq INTEGER,
    -- Graph deltaLink; NULL until #0042.
    deltalink      TEXT,
    -- IMAP arrival mark (#0072): the UID above which this mailbox still owes
    -- the store an arrival, which keeps the prune gate shut. NULL when it does
    -- not, and on the Graph path.
    arrival_mark   INTEGER,
    PRIMARY KEY (account, mailbox)
);

CREATE TABLE ingest_failures (
    account        TEXT NOT NULL,
    mailbox        TEXT NOT NULL,
    uid            INTEGER NOT NULL,
    attempts       INTEGER NOT NULL DEFAULT 0,
    last_error     TEXT,
    updated        INTEGER,
    PRIMARY KEY (account, mailbox, uid)
);

CREATE TABLE pending_ops (
    id                INTEGER PRIMARY KEY,
    account           TEXT NOT NULL,
    kind              TEXT NOT NULL,
    target_message_id INTEGER,
    payload           TEXT,
    state             TEXT,
    attempts          INTEGER NOT NULL DEFAULT 0,
    last_error        TEXT,
    created           INTEGER,
    updated           INTEGER
);

CREATE VIRTUAL TABLE messages_fts USING fts5(
    subject,
    from_,
    body_text,
    content='',
    contentless_delete=1
);
"#;

/// Create every schema object and stamp the version. Runs in one transaction
/// so a crash mid-create leaves no half-built file behind.
pub fn create(conn: &Connection) -> Result<()> {
    conn.execute_batch(&format!("BEGIN;{SCHEMA_SQL}COMMIT;"))
        .with_context(|| format!("creating store schema v{SCHEMA_VERSION}"))?;
    // Columns before indexes: an additive index may cover an additive column.
    ensure_additive_columns(conn)?;
    ensure_additive_indexes(conn)?;
    ensure_additive_tables(conn)?;
    set_meta(conn, META_SCHEMA_VERSION, &SCHEMA_VERSION.to_string())?;
    set_meta(conn, META_APP_VERSION, env!("CARGO_PKG_VERSION"))?;
    // Nothing to sweep in a file that starts empty, and stamping it here is
    // what keeps the sweep to the one-shot it is meant to be.
    set_meta(conn, META_ARRIVAL_MARK_SWEPT, "1")?;
    set_meta(conn, META_INLINE_ONLY_SWEPT, "1")?;
    // The trigram index exists before the first row does, so every row is
    // indexed by the write that adds it and there is nothing to backfill.
    set_meta(conn, super::fts::META_TRIGRAM_COMPLETE, "1")?;
    set_meta(conn, META_ADDRESSES_REWRITTEN_BELOW, "0")?;
    super::calendar::stamp_model_version(conn)?;
    Ok(())
}

/// The partial index that answers "which messages carry an iMIP sidecar".
///
/// Every mailbox listing joins against that set ([`super::read::list_mailbox`]),
/// and without an index it is a full scan of `message_blobs` plus an automatic
/// index built per query. Partial on exactly the listing's predicate, so it
/// holds one entry per invite and costs ingest nothing for any other blob.
pub const INVITE_INDEX: &str = "message_blobs_invite";

/// Name of the index that serves a conversation read.
///
/// [`super::read::thread_messages`] filters on `(account, thread_id)` and
/// orders by `date_sort ASC, id ASC`; with `date_sort` as the third column and
/// the row id implicitly last, SQLite walks the conversation straight off the
/// index instead of scanning `messages` and sorting into a temp B-tree.
pub const THREAD_INDEX: &str = "messages_thread";

/// Name of the index that tells a conversation of one from a longer one.
///
/// [`super::read::list_conversations`] asks of every listed row whether its
/// `thread_id` has another member outside the `drafts` mailbox. With
/// `mailbox` in the index beside `(account, thread_id)` and the row id
/// implicitly last, that is an index-only probe, so a mailbox of
/// conversations of one is listed off its own rows without a second read of
/// them (#0142).
pub const THREAD_MAILBOX_INDEX: &str = "messages_thread_mailbox";

/// Name of the index that finds the rows of one server conversation.
///
/// Ingest asks it for the thread of a Graph or Gmail message whose
/// `In-Reply-To` and `References` resolve to no stored row (PERSO-147,
/// PERSO-211): the rows that share its `conversationId` or its Gmail thread
/// id already have one. It covers
/// `messages.conversation_id`, an additive column, so it is created after
/// [`ensure_additive_columns`] has run.
pub const CONVERSATION_INDEX: &str = "messages_conversation";

/// Name of the index of the rows the blocked-senders scan has not judged yet
/// (PERSO-261, [`crate::daemon::senders`]).
///
/// Partial on `sender_judged IS NULL`, so it holds only what arrived since the
/// last scan, and the scan after every tick reads and marks those rows off it
/// rather than walking the whole table. It covers `messages.sender_judged`,
/// an additive column, so it is created after [`ensure_additive_columns`].
pub const SENDER_UNJUDGED_INDEX: &str = "messages_sender_unjudged";

/// Name of the index that finds the stored replies to a message.
///
/// Every message ingest gives a thread asks it for the rows whose
/// `In-Reply-To` names that message and that sit in another thread, so a
/// parent stored after its reply gathers it (PERSO-363); without it each
/// ingest would scan the account's rows.
pub const IN_REPLY_TO_INDEX: &str = "messages_in_reply_to";

/// Every index created after [`SCHEMA_VERSION`] was last bumped, as
/// `(name, CREATE statement)`, each looked up and created on its own.
fn additive_indexes() -> [(&'static str, String); 6] {
    [
        (
            INVITE_INDEX,
            format!(
                "CREATE INDEX IF NOT EXISTS {INVITE_INDEX} ON message_blobs (message_row) \
                 WHERE kind = 'attachment' AND filename = '{CALENDAR_SIDECAR_NAME}'"
            ),
        ),
        (
            THREAD_INDEX,
            format!(
                "CREATE INDEX IF NOT EXISTS {THREAD_INDEX} \
                 ON messages (account, thread_id, date_sort)"
            ),
        ),
        (
            THREAD_MAILBOX_INDEX,
            format!(
                "CREATE INDEX IF NOT EXISTS {THREAD_MAILBOX_INDEX} \
                 ON messages (account, thread_id, mailbox)"
            ),
        ),
        (
            CONVERSATION_INDEX,
            format!(
                "CREATE INDEX IF NOT EXISTS {CONVERSATION_INDEX} \
                 ON messages (account, conversation_id)"
            ),
        ),
        (
            SENDER_UNJUDGED_INDEX,
            format!(
                "CREATE INDEX IF NOT EXISTS {SENDER_UNJUDGED_INDEX} \
                 ON messages (account, mailbox) WHERE sender_judged IS NULL"
            ),
        ),
        (
            IN_REPLY_TO_INDEX,
            format!(
                "CREATE INDEX IF NOT EXISTS {IN_REPLY_TO_INDEX} \
                 ON messages (account, in_reply_to)"
            ),
        ),
    ]
}

/// Create the indexes added after [`SCHEMA_VERSION`] was last bumped.
///
/// Additive and idempotent, so they need no version bump and no rebuild: a
/// fresh store gets them from [`create`], an existing one on its next open.
/// Each is looked up before it is created, so the open of a store that
/// already has them all writes nothing and takes no write lock, and a store
/// that has only the older ones still gains the newer.
pub fn ensure_additive_indexes(conn: &Connection) -> Result<()> {
    for (name, sql) in additive_indexes() {
        let present: bool = conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1)",
                [name],
                |row| row.get(0),
            )
            .with_context(|| format!("looking up the {name} index"))?;
        if !present {
            conn.execute_batch(&sql)
                .with_context(|| format!("creating the {name} index"))?;
        }
    }
    Ok(())
}

/// Every column added after [`SCHEMA_VERSION`] was last bumped, as
/// `(table, column, type)`.
///
/// The two `drafts` columns name the message a draft answers or forwards, the
/// frontmatter's `in_reply_to` and `forwarded_from`, which is what joins a
/// draft to its conversation (#0142). Nullable and in a derived table:
/// [`super::drafts::refresh_reporting`] deletes and rewrites an account's rows
/// on every refresh, so the columns fill at the next one with nothing to
/// migrate, and a version bump, which makes an existing store unusable until
/// it is rebuilt from the server, would buy nothing.
///
/// `messages.conversation_id` is the server's own id of the conversation a
/// message is in, the second threading signal after `In-Reply-To` and
/// `References`: Graph's `conversationId` as Graph spells it (PERSO-147), and
/// on an IMAP server that offers `X-GM-EXT-1` Gmail's `X-GM-THRID`, an
/// unsigned 64-bit number, in decimal (PERSO-211), the form Gmail's IMAP
/// answers it in and the one `X-GM-THRID` takes as a search key. It is
/// compared within one account only, so the two spellings never meet. `NULL`
/// means nobody asked the server: a row of an IMAP server that is not Gmail,
/// a row the outbox wrote, or a Graph or Gmail row an older build ingested.
/// The empty string means the server was asked and named no conversation. For
/// Gmail that is a defensive case, Google's documentation showing a thread
/// id on every message: a whole message answered without the attribute, and
/// a row the re-thread asked about whose UID no answer gave a thread id for.
/// That UID is one the server held no more, or one the mailbox's current
/// numbering never gave the row's message (a row left on its old UID by a
/// pass over a renumbered mailbox), so on a Gmail row the empty string is no
/// last word: a later download of the message that brings an id makes the
/// row `NULL` again ([`crate::ingest::rethread_candidates_by_uid`]). The
/// re-threads ([`crate::ingest::rethread_candidates`] for Graph,
/// [`crate::ingest::rethread_candidates_by_uid`] for Gmail) read that
/// distinction, so a row an older build wrote is asked about until it has
/// been re-threaded or settled and not on every pass; a bump would instead
/// have dropped every store and re-downloaded every body.
///
/// `message_blobs.content_id` and `message_blobs.is_inline` describe an
/// `attachment` reference (PERSO-165): the part's `Content-ID`, normalised
/// ([`crate::parse::normalize_cid`]), and whether it is an inline image of
/// the message ([`crate::parse::is_inline_image`]: an image whose id the HTML
/// body references by `cid:` URL). Two columns because they answer two
/// readers: the attachment listings, the paperclip and the forward ask the
/// flag, which no reader could afford to derive from the HTML per row, and the
/// renderer asks the id, to turn a `cid:` URL into the blob behind it on a
/// Graph row that has no raw message to re-parse. `is_inline` `NULL` means no
/// build has classified the reference yet: a row an older build wrote, which
/// the readers serve as they did before (listed, and the raw re-parsed for
/// the forward and the render) until the backfill
/// ([`crate::ingest::classify_inline_from_raw`] for a row with its raw
/// message, the Graph metadata pass for one without) writes it. Every other
/// blob kind leaves both `NULL`.
///
/// `messages.graph_id` is the Graph id of the folder item a Graph row stands
/// for (PERSO-245), the handle a move, delete or read toggle acts on
/// ([`crate::ops::GraphCopy`]). Graph's default id, which changes when the item
/// moves, so every listing of the folder writes it again
/// ([`crate::ingest::bind_graph_ids`]) and a local move clears it. `NULL` on an
/// IMAP row, on a row a local move has taken to a folder not listed since,
/// and on a Graph row until the first pass of a build that records it: the op
/// then names no item, and acts only on a folder that holds one copy.
///
/// `messages.sender_judged` is `1` once the blocked-senders scan has judged
/// the row (PERSO-261, [`crate::daemon::senders`]): `NULL` is a row that
/// arrived since the last scan. A local move and a UID rebind update the row
/// in place and keep the mark, so a message the user moved back to the Inbox
/// is not judged again; a row an older build wrote is marked when the scan
/// first arms on the store, without being judged.
///
/// `sync_cursors.modseq_from_uid` is the lowest UID the recorded
/// `highest_modseq` vouches for (PERSO-202, [`crate::ingest::ModseqMark`]),
/// which is what lets a pass whose window did not reach the oldest message
/// record one. `NULL` beside a modseq is what every earlier build wrote, and
/// those builds recorded a modseq only off a pass that saw the whole mailbox,
/// so it reads as UID 1; a bump would have dropped every store for a claim the
/// old rows already make.
///
/// `ingest_failures.was_arrival` is whether the message was new mail, by the
/// rule of the pass that first failed to bring it in
/// ([`crate::sync::NewMail`]): `1` when it was, `0` when it was backlog
/// (PERSO-335, [`crate::ingest::remember_failed_arrival`]). Written once,
/// with the row, and never again, since by a later pass the mailbox's top or
/// the account's newest date has moved past the message and the rule would
/// answer that it is old. `NULL` is a row a build before the column wrote,
/// or a message the rule could not judge, and is announced by nobody, which
/// is what every late-written message was before. No bump: the fact is lost
/// with its row in a rebuild, which also drops every cursor and every
/// message, and neither a mailbox without a cursor nor an account that holds
/// no mail announces anything.
const ADDITIVE_COLUMNS: [(&str, &str, &str); 9] = [
    ("drafts", "in_reply_to", "TEXT"),
    ("drafts", "forwarded_from", "TEXT"),
    ("messages", "conversation_id", "TEXT"),
    ("messages", "graph_id", "TEXT"),
    ("messages", "sender_judged", "INTEGER"),
    ("message_blobs", "content_id", "TEXT"),
    ("message_blobs", "is_inline", "INTEGER"),
    ("sync_cursors", "modseq_from_uid", "INTEGER"),
    ("ingest_failures", "was_arrival", "INTEGER"),
];

/// Add the columns created after [`SCHEMA_VERSION`] was last bumped, beside
/// [`ensure_additive_indexes`] and on its terms ([`add_columns`]).
pub fn ensure_additive_columns(conn: &Connection) -> Result<()> {
    add_columns(conn, &ADDITIVE_COLUMNS)
}

/// Add each `(table, column, type)` of `columns` that its table lacks:
/// additive, idempotent, looked up before it is written, so an open of a
/// store that has them writes nothing.
///
/// Two connections opening one old store at once can both find a column
/// missing; the one that loses the race fails its `ALTER TABLE` with a
/// duplicate column, which is the state it wanted, so a failure is checked
/// against the table before it is reported.
pub fn add_columns(conn: &Connection, columns: &[(&str, &str, &str)]) -> Result<()> {
    for &(table, column, kind) in columns {
        if column_present(conn, table, column)? {
            continue;
        }
        if let Err(e) =
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))
        {
            if !column_present(conn, table, column)? {
                return Err(e).with_context(|| format!("adding {table}.{column}"));
            }
        }
    }
    Ok(())
}

/// Name of the table that remembers, per message row, what the Graph
/// attachment repair has learnt about it.
///
/// A row here is either settled (`retry_at` NULL: the server answered and the
/// message has no attachment whose content can be stored, such as only an
/// attached Outlook item or a cloud link) or waiting out a backoff after a
/// failed fetch (`retry_at` the unix time of the next attempt). No row means
/// the repair has never looked at the message. Scoped by the `messages`
/// foreign key like `message_blobs`, so a pruned message takes its state
/// with it, and losing the table in a rebuild only costs one more look.
pub const ATTACHMENT_REPAIRS_TABLE: &str = "attachment_repairs";

/// Name of the table of server cleanups a discarded Graph outbox row left
/// (#0063 review).
///
/// `mp outbox discard` deletes a Graph row at once, with no network, and
/// commits one row here in the same transaction: the discarded message's
/// `Message-ID` and the draft id the outbox row had recorded. The next Graph
/// resume removes those drafts from the server and the row with them
/// ([`crate::send::graph_submit::clear_server_cleanups`]). Not a cache: like
/// the `outbox`, it is carried across a rebuild ([`super::rebuild`]), since
/// losing a row costs an orphan draft on the server that nothing names.
pub const GRAPH_CLEANUPS_TABLE: &str = "graph_cleanups";

/// Name of the table that keeps the address headers of every message row
/// deleted from the store (PERSO-237).
///
/// A contact's count is the mail ever seen: a delete does not make a sender
/// less of a correspondent, and the live count the send and sync hooks keep
/// never goes down. The contacts rebuild reads the rows still here and this
/// table together ([`super::read::list_sightings`]), so it counts a deleted
/// message as it counted it before the delete and agrees with the live count.
/// Filled by [`DELETED_ADDRESSES_TRIGGER`], so every way a row leaves the
/// table (a user's delete, a sync's prune, a queued delete, a folder rename's
/// duplicate) records it, and no writer has to remember to. Not a cache: like
/// the `outbox`, it is carried across a rebuild ([`super::rebuild`]), since
/// the server no longer holds what it records.
pub const DELETED_ADDRESSES_TABLE: &str = "deleted_addresses";

/// Name of the trigger that fills [`DELETED_ADDRESSES_TABLE`]: after each
/// delete from `messages`, it copies the row's account, mailbox, address
/// headers and `Date:`, the columns the contacts rebuild reads.
pub const DELETED_ADDRESSES_TRIGGER: &str = "messages_keep_deleted_addresses";

/// Every table created after [`SCHEMA_VERSION`] was last bumped, as
/// `(name, CREATE statement)`.
///
/// Kept out of [`REQUIRED_TABLES`] on purpose: a store opened by a build that
/// predates a table is still a valid store, it simply gains the table here.
///
/// `mailbox_listing` is the server's folder list as the last discovery saw it
/// (#0141, [`crate::catalogue::listing`]); losing it in a rebuild costs one
/// `LIST` at the next tick.
///
/// `draft_sync` is where each mirrored draft's server copy is (#0143,
/// [`super::draft_sync`]); losing it in a rebuild costs one reconcile, which
/// re-derives every row from the server copy and the file. A table an earlier
/// build created gains its `message_id` column here too. `draft_absence`
/// beside it holds what the last reconcile found missing; losing it delays a
/// retirement by one reconcile. `graph_draft_versions` is the key each version
/// of a Graph draft is known by in `draft_sync` ([`super::graph_draft_versions`],
/// PERSO-182) and goes with it, as does `graph_draft_builds`, the copies a push
/// has not finished (PERSO-326): losing it leaves such a copy to the reconcile,
/// which reads it as the file's own.
///
/// The calendar tables ([`super::calendar`], PERSO-200) are a disposable cache
/// of the server calendar; losing them costs one baseline sync, and a hidden
/// calendar shows again. Tables an earlier build created gain their later
/// columns here too ([`super::calendar::ensure_columns`]). The reminder record
/// beside them ([`super::reminders`], PERSO-255) is not part of that cache:
/// losing it fires once more each reminder already fired for an event that
/// has not ended.
///
/// The trigram index ([`super::fts::TRIGRAM_TABLE`], PERSO-276) is created
/// empty in a store an older build wrote, and the daemon's backfill
/// ([`super::fts::backfill_trigram`]) fills it from the rows and their body
/// blobs; the search keeps to the word index until it is complete.
///
/// [`DELETED_ADDRESSES_TABLE`] and its trigger come last, the table before
/// the trigger that writes into it. A store an older build wrote starts
/// recording its deletes from here; what it deleted before is gone.
fn additive_tables() -> Vec<(&'static str, String)> {
    let mut tables = vec![
        (
            ATTACHMENT_REPAIRS_TABLE,
            format!(
                "CREATE TABLE IF NOT EXISTS {ATTACHMENT_REPAIRS_TABLE} (
                    message_row INTEGER PRIMARY KEY REFERENCES messages (id) ON DELETE CASCADE,
                    attempts    INTEGER NOT NULL DEFAULT 0,
                    retry_at    INTEGER,
                    last_error  TEXT
                )"
            ),
        ),
        (
            GRAPH_CLEANUPS_TABLE,
            format!(
                "CREATE TABLE IF NOT EXISTS {GRAPH_CLEANUPS_TABLE} (
                    id          INTEGER PRIMARY KEY,
                    account     TEXT NOT NULL,
                    message_id  TEXT NOT NULL,
                    graph_draft TEXT,
                    created     INTEGER
                )"
            ),
        ),
        (
            crate::catalogue::listing::TABLE,
            crate::catalogue::listing::create_sql(),
        ),
        (super::draft_sync::TABLE, super::draft_sync::create_sql()),
        (
            super::draft_sync::ABSENCE_TABLE,
            super::draft_sync::absence_create_sql(),
        ),
        (
            super::graph_draft_versions::TABLE,
            super::graph_draft_versions::create_sql(),
        ),
        (
            super::graph_draft_versions::BUILDS_TABLE,
            super::graph_draft_versions::builds_create_sql(),
        ),
    ];
    tables.extend(super::calendar::create_sql());
    tables.push((super::reminders::TABLE, super::reminders::create_sql()));
    tables.push((super::fts::TRIGRAM_TABLE, super::fts::trigram_create_sql()));
    tables.push((
        DELETED_ADDRESSES_TABLE,
        format!(
            "CREATE TABLE IF NOT EXISTS {DELETED_ADDRESSES_TABLE} (
                id           INTEGER PRIMARY KEY,
                account      TEXT NOT NULL,
                mailbox      TEXT NOT NULL,
                from_        TEXT,
                to_          TEXT,
                cc           TEXT,
                bcc          TEXT,
                date_display TEXT
            )"
        ),
    ));
    tables.push((
        DELETED_ADDRESSES_TRIGGER,
        format!(
            "CREATE TRIGGER IF NOT EXISTS {DELETED_ADDRESSES_TRIGGER} AFTER DELETE ON messages
             BEGIN
                INSERT INTO {DELETED_ADDRESSES_TABLE}
                    (account, mailbox, from_, to_, cc, bcc, date_display)
                VALUES
                    (OLD.account, OLD.mailbox, OLD.from_, OLD.to_, OLD.cc, OLD.bcc,
                     OLD.date_display);
             END"
        ),
    ));
    tables
}

/// Create the tables (and the one trigger) added after [`SCHEMA_VERSION`] was
/// last bumped, on the terms of [`ensure_additive_indexes`]: additive,
/// idempotent, and looked up before it is written, so an open of a store that
/// has them writes nothing.
///
/// The names of every table and trigger are read in one statement, since an
/// open runs this on each write call and one lookup per name cost a query
/// each (D3b fix pass).
pub fn ensure_additive_tables(conn: &Connection) -> Result<()> {
    let present = table_and_trigger_names(conn)?;
    for (name, sql) in additive_tables() {
        if !present.contains(name) {
            conn.execute_batch(&sql)
                .with_context(|| format!("creating the {name} table"))?;
        }
    }
    super::mailbox_totals::ensure(conn, &present)?;
    crate::catalogue::listing::ensure_columns(conn)?;
    super::draft_sync::ensure_columns(conn)?;
    super::graph_draft_versions::ensure_columns(conn)?;
    super::calendar::ensure_columns(conn)
}

/// The names of the tables and triggers `conn` holds.
fn table_and_trigger_names(conn: &Connection) -> Result<std::collections::HashSet<String>> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type IN ('table', 'trigger')")
        .context("looking up the tables and triggers")?;
    let names = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()
        .context("reading the tables and triggers")?;
    Ok(names)
}

/// Clear the arrival marks of `0` a pre-fix build persisted, once per file.
///
/// The build that introduced `sync_cursors.arrival_mark` derived it from an
/// empty store on a first sync and wrote `Some(0)`, a mark no capped pass can
/// ever meet; because the carried mark is combined with `min` it could not rise
/// again, and `pass_may_prune` needs every target complete, so one such mailbox
/// suspended the prune for the whole account until a manual full sync (#0072
/// sweep review B1). Deriving the mark is fixed, but the rows already on disk
/// are not, and there is no migrator to rewrite them (the store is a cache, so
/// a version mismatch is answered by a rebuild instead).
///
/// A mark of `0` is still legitimately reachable after the fix, for a mailbox
/// that had never held a message when it was last synced and was then bulk-moved
/// into. That is why this is stamped in `meta` and runs once rather than on
/// every open: a permanent "a mark of 0 means nothing" rule would reopen the
/// bulk-move hole the mark exists to close.
///
/// The clear and its stamp commit together. Split across two transactions, a
/// failure between them would leave the marks cleared and the file unstamped,
/// so the next open would sweep again and clear a mark that is legitimate by
/// then, which is exactly what "once per file" is here to prevent.
pub fn sweep_first_contact_arrival_marks(conn: &Connection) -> Result<usize> {
    if get_meta(conn, META_ARRIVAL_MARK_SWEPT)?.is_some() {
        return Ok(0);
    }
    let tx = conn
        .unchecked_transaction()
        .context("beginning the arrival-mark sweep")?;
    let cleared = tx
        .execute(
            "UPDATE sync_cursors SET arrival_mark = NULL WHERE arrival_mark = 0",
            [],
        )
        .context("clearing pre-fix arrival marks")?;
    set_meta(&tx, META_ARRIVAL_MARK_SWEPT, "1")?;
    tx.commit().context("committing the arrival-mark sweep")?;
    Ok(cleared)
}

/// Write a `meta` row, replacing any existing value for the key.
pub fn set_meta(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        (key, value),
    )
    .with_context(|| format!("writing meta key {key}"))?;
    Ok(())
}

/// Delete a `meta` row. A no-op when the key is absent. Used by the retention
/// sweep to clear its over-cap marker once the store drops back under budget
/// (#0060).
pub fn clear_meta(conn: &Connection, key: &str) -> Result<()> {
    conn.execute("DELETE FROM meta WHERE key = ?1", [key])
        .with_context(|| format!("clearing meta key {key}"))?;
    Ok(())
}

/// Read a `meta` row. `Ok(None)` when the key is absent; an error when the
/// table itself is missing or unreadable.
pub fn get_meta(conn: &Connection, key: &str) -> Result<Option<String>> {
    let mut stmt = conn.prepare_cached("SELECT value FROM meta WHERE key = ?1")?;
    let mut rows = stmt.query([key])?;
    match rows.next()? {
        Some(row) => Ok(Some(row.get(0)?)),
        None => Ok(None),
    }
}

/// The stamped schema version, or `None` when unstamped or unparseable.
pub fn stamped_version(conn: &Connection) -> Result<Option<i64>> {
    Ok(get_meta(conn, META_SCHEMA_VERSION)?.and_then(|v| v.parse::<i64>().ok()))
}

/// True when every table in [`REQUIRED_TABLES`] and every column in
/// [`REQUIRED_COLUMNS`] exists.
pub fn all_tables_present(conn: &Connection) -> Result<bool> {
    let mut stmt = conn.prepare(
        "SELECT COUNT(*) FROM sqlite_master
         WHERE type IN ('table') AND name = ?1",
    )?;
    for table in REQUIRED_TABLES {
        let count: i64 = stmt.query_row([table], |row| row.get(0))?;
        if count == 0 {
            return Ok(false);
        }
    }
    for (table, column) in REQUIRED_COLUMNS {
        if !column_present(conn, table, column)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// True when `table` has a column named `column`.
fn column_present(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut stmt = conn.prepare("SELECT COUNT(*) FROM pragma_table_info(?1) WHERE name = ?2")?;
    let count: i64 = stmt.query_row((table, column), |row| row.get(0))?;
    Ok(count > 0)
}
